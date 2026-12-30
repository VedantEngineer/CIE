#![forbid(unsafe_code)]

//! Entity normalisation and stable key computation.
//! Derivation layer: deterministic canonicalisation of adapter batches before
//! validation and persistence; performs no I/O.

use cie_core::ids::{
    canonical_evidence_ref, derive_entity_key, derive_evidence_id, derive_relationship_id,
};
use cie_core::{
    CieError, Entity, EntityKey, Evidence, EvidenceGrade, ExtractionBatch, Relationship,
    RelationshipId, RevisionRange, TenantScope,
};
use cie_evidence::{default_static_ceiling_for_method, enforce_static_grade_ceiling};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NormalizationStats {
    pub entities_in: usize,
    pub entities_out: usize,
    pub relationships_in: usize,
    pub relationships_out: usize,
    pub evidence_in: usize,
    pub evidence_out: usize,
    pub merged_entities: usize,
    pub merged_relationships: usize,
    pub merged_evidence: usize,
}

/// Validate and canonicalise a qualified name (Rust-style `::` path).
pub fn normalize_qualified_name(name: &str) -> Result<String, CieError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with("::") || trimmed.ends_with("::") {
        return Err(CieError::InvalidRelationship(format!(
            "invalid qualified name: {name:?}"
        )));
    }
    if trimmed.split("::").any(|segment| segment.trim().is_empty()) {
        return Err(CieError::InvalidRelationship(format!(
            "empty segment in qualified name: {name:?}"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Compute the canonical `EntityKey` for an entity under `scope`. The symbol is
/// an attribute and does not take part in identity (RFC 0002).
pub fn stable_entity_key(scope: &TenantScope, entity: &Entity) -> EntityKey {
    derive_entity_key(
        &scope.project_id,
        entity.kind.as_str(),
        &entity.qualified_name,
    )
}

fn validate_range(range: &RevisionRange) -> Result<(), CieError> {
    if let Some(end) = range.end {
        if range.start > end {
            return Err(CieError::InvalidRevisionRange {
                start: range.start,
                end,
            });
        }
    }
    Ok(())
}

fn span_sort_key(entity: &Entity) -> (u32, u32, u32, u32, String, String) {
    match &entity.location {
        Some(span) => (
            span.start_byte,
            span.end_byte,
            span.start_line,
            span.start_col,
            entity.signature.clone().unwrap_or_default(),
            entity.qualified_name.clone(),
        ),
        None => (
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            entity.signature.clone().unwrap_or_default(),
            entity.qualified_name.clone(),
        ),
    }
}

fn merge_entity(first: Entity, second: Entity) -> Entity {
    // Inputs are pre-sorted by span_sort_key, so `first` is the preferred
    // location/signature. All other fields are merged monotonically.
    Entity {
        key: first.key,
        kind: first.kind,
        name: first.name,
        qualified_name: first.qualified_name,
        symbol: first.symbol.or(second.symbol),
        location: first.location.or(second.location),
        signature: first.signature.or(second.signature),
        content_hash: first.content_hash.or(second.content_hash),
        valid: merge_range(&first.valid, &second.valid),
    }
}

fn merge_range(a: &RevisionRange, b: &RevisionRange) -> RevisionRange {
    let start = a.start.min(b.start);
    let end = match (a.end, b.end) {
        (Some(x), Some(y)) => Some(x.max(y)),
        _ => None,
    };
    RevisionRange { start, end }
}

fn canonical_evidence(evidence: &Evidence) -> Result<Evidence, CieError> {
    let locator = canonical_evidence_ref(&evidence.reference);
    let id = derive_evidence_id(
        &evidence.producer.name,
        &evidence.producer.version,
        &evidence.revision,
        &locator,
    );
    if let Some(ceiling) = default_static_ceiling_for_method(&evidence.method) {
        enforce_static_grade_ceiling(evidence, ceiling)?;
    }
    let mut normalized = evidence.clone();
    normalized.id = id;
    Ok(normalized)
}

/// Deterministically normalise an extraction batch: recompute stable keys,
/// validate ranges and evidence ceilings, and merge duplicate entities,
/// relationships and evidence. Repeated calls on the same input are identical.
pub fn normalize_batch(
    scope: &TenantScope,
    batch: &ExtractionBatch,
) -> Result<(ExtractionBatch, NormalizationStats), CieError> {
    let mut stats = NormalizationStats {
        entities_in: batch.entities.len(),
        relationships_in: batch.relationships.len(),
        evidence_in: batch.evidence.len(),
        ..NormalizationStats::default()
    };

    // Evidence first: deduplicate by canonical ID and keep the strongest grade
    // for conflicting IDs without performing an implicit upgrade (only identical
    // evidence from the same producer/revision/reference can share an ID).
    let mut evidence_map: BTreeMap<String, Evidence> = BTreeMap::new();
    for raw in &batch.evidence {
        let e = canonical_evidence(raw)?;
        if let Some(existing) = evidence_map.get(e.id.as_str()) {
            stats.merged_evidence += 1;
            if e.static_grade > existing.static_grade {
                // Same producer/version/revision/locator conflicting grade is
                // invalid; do not silently upgrade.
                return Err(CieError::GradeCeilingExceeded {
                    producer: e.producer.name.clone(),
                    ceiling: existing.static_grade.unwrap_or(EvidenceGrade::Inferred),
                    actual: e.static_grade.unwrap_or(EvidenceGrade::Inferred),
                });
            }
        } else {
            evidence_map.insert(e.id.as_str().to_owned(), e);
        }
    }

    // Entities: validate, normalise names, recompute keys, merge duplicates.
    let mut entities: Vec<Entity> = Vec::new();
    for raw in &batch.entities {
        let mut e = raw.clone();
        e.qualified_name = normalize_qualified_name(&e.qualified_name)?;
        validate_range(&e.valid)?;
        e.key = stable_entity_key(scope, &e);
        entities.push(e);
    }
    entities.sort_by(|a, b| {
        span_sort_key(a)
            .cmp(&span_sort_key(b))
            .then_with(|| a.key.as_str().cmp(b.key.as_str()))
    });
    let mut entity_map: BTreeMap<String, Entity> = BTreeMap::new();
    for e in entities {
        let key = e.key.as_str().to_owned();
        match entity_map.remove(&key) {
            Some(prev) => {
                stats.merged_entities += 1;
                entity_map.insert(key, merge_entity(prev, e));
            }
            None => {
                entity_map.insert(key, e);
            }
        }
    }

    // Relationships: recompute IDs, merge evidence and attributes.
    let mut rel_map: BTreeMap<String, Relationship> = BTreeMap::new();
    for raw in &batch.relationships {
        validate_range(&raw.valid)?;
        let id = derive_relationship_id(
            raw.kind.as_str(),
            &raw.source,
            &raw.target,
            raw.attrs.get("qualifier").and_then(|v| v.as_str()),
        );
        let mut rel = raw.clone();
        rel.id = id;
        rel.evidence.sort();
        rel.evidence.dedup();
        if rel.evidence.is_empty() {
            return Err(CieError::MissingEvidence(rel.id.to_string()));
        }
        let key = rel.id.as_str().to_owned();
        match rel_map.remove(&key) {
            Some(mut prev) => {
                stats.merged_relationships += 1;
                prev.attrs.extend(rel.attrs);
                prev.evidence.extend(rel.evidence);
                prev.evidence.sort();
                prev.evidence.dedup();
                prev.valid = merge_range(&prev.valid, &rel.valid);
                rel_map.insert(key, prev);
            }
            None => {
                rel_map.insert(key, rel);
            }
        }
    }

    let result = ExtractionBatch {
        entities: entity_map.into_values().collect(),
        relationships: rel_map.into_values().collect(),
        evidence: evidence_map.into_values().collect(),
    };
    stats.entities_out = result.entities.len();
    stats.relationships_out = result.relationships.len();
    stats.evidence_out = result.evidence.len();
    Ok((result, stats))
}

/// Set of entity keys present in a batch, useful for endpoint checks.
pub fn entity_keys(batch: &ExtractionBatch) -> BTreeSet<EntityKey> {
    batch.entities.iter().map(|e| e.key.clone()).collect()
}

/// Set of relationship IDs present in a batch.
pub fn relationship_ids(batch: &ExtractionBatch) -> BTreeSet<RelationshipId> {
    batch.relationships.iter().map(|r| r.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::ids::{derive_project_id, derive_tenant_id};
    use cie_core::{EvidenceMethod, EvidenceRef, ProducerRef, RevisionId, SourceSpan};

    fn scope() -> TenantScope {
        let tenant = derive_tenant_id("tenant-entities");
        let project = derive_project_id(&tenant, "proj-entities");
        TenantScope::new(tenant, project)
    }

    fn evidence(method: EvidenceMethod, grade: Option<EvidenceGrade>, name: &str) -> Evidence {
        let producer = ProducerRef::new("test-producer", "1.0.0");
        let revision = RevisionId::from_raw("rev-1");
        let reference = EvidenceRef::SourceSpan {
            span: SourceSpan {
                artifact_id: cie_core::ArtifactId::from_raw(name),
                start_byte: 0,
                end_byte: 10,
                start_line: 1,
                start_col: 1,
                end_line: 1,
                end_col: 11,
            },
        };
        let id = derive_evidence_id(
            &producer.name,
            &producer.version,
            &revision,
            &canonical_evidence_ref(&reference),
        );
        Evidence {
            id,
            method,
            static_grade: grade,
            confidence: None,
            producer,
            revision,
            reference,
        }
    }

    fn entity(s: &TenantScope, qualified_name: &str) -> Entity {
        let mut e = Entity {
            key: cie_core::EntityKey::from_raw("placeholder"),
            kind: cie_core::EntityKind::Function,
            name: qualified_name.rsplit("::").next().unwrap().to_owned(),
            qualified_name: qualified_name.to_owned(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
            valid: RevisionRange::open_from(0),
        };
        e.key = stable_entity_key(s, &e);
        e
    }

    #[test]
    fn normalization_is_deterministic_and_merges_duplicates() {
        let s = scope();
        let e = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Structural),
            "a.rs",
        );
        let a = entity(&s, "crate::alpha");
        let dup = Entity {
            signature: Some("fn alpha()".into()),
            ..a.clone()
        };
        let root = Entity {
            kind: cie_core::EntityKind::Module,
            ..entity(&s, "crate")
        };
        let root = Entity {
            key: stable_entity_key(&s, &root),
            ..root
        };
        let rel = Relationship {
            id: cie_core::RelationshipId::from_raw("placeholder"),
            kind: cie_core::RelationshipKind::Contains,
            source: root.key.clone(),
            target: a.key.clone(),
            attrs: cie_core::Attributes::new(),
            valid: RevisionRange::open_from(0),
            evidence: vec![e.id.clone(), e.id.clone()],
        };
        let batch = ExtractionBatch {
            entities: vec![root, a.clone(), dup.clone()],
            relationships: vec![rel.clone(), rel.clone()],
            evidence: vec![e.clone()],
        };
        let (first, stats) = normalize_batch(&s, &batch).unwrap();
        let (second, stats2) = normalize_batch(&s, &batch).unwrap();
        assert_eq!(first, second);
        assert_eq!(stats, stats2);
        assert_eq!(stats.merged_entities, 1);
        assert_eq!(stats.merged_relationships, 1);
        assert_eq!(first.entities.len(), 2);
        assert_eq!(first.relationships.len(), 1);
        assert_eq!(first.relationships[0].evidence, vec![e.id.clone()]);
        assert!(first.entities.iter().any(|x| x.signature.is_some()));
    }

    #[test]
    fn syntax_and_semantic_records_of_one_entity_merge() {
        let s = scope();
        let syntax = entity(&s, "walkdir::f");
        let semantic = |version: &str| Entity {
            symbol: Some(cie_core::SymbolId::new(format!(
                "rust-analyzer cargo walkdir {version} f()."
            ))),
            ..syntax.clone()
        };
        // A package version bump changes the symbol, not the entity.
        assert_eq!(
            stable_entity_key(&s, &semantic("2.5.0")),
            stable_entity_key(&s, &semantic("2.5.1"))
        );
        let (out, _) = normalize_batch(
            &s,
            &ExtractionBatch {
                entities: vec![syntax.clone(), semantic("2.5.0")],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.entities, vec![semantic("2.5.0")]);
    }

    #[test]
    fn recomputes_keys_and_rejects_bad_names_and_ranges() {
        let s = scope();
        let mut e = entity(&s, "crate::alpha");
        e.key = cie_core::EntityKey::from_raw("spoofed");
        let (out, _) = normalize_batch(
            &s,
            &ExtractionBatch {
                entities: vec![e.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.entities[0].key, stable_entity_key(&s, &e));

        let mut bad = e.clone();
        bad.qualified_name = "crate::::broken".into();
        assert!(
            normalize_batch(
                &s,
                &ExtractionBatch {
                    entities: vec![bad],
                    ..Default::default()
                }
            )
            .is_err()
        );

        let mut bad_range = e;
        bad_range.valid = RevisionRange {
            start: 5,
            end: Some(2),
        };
        assert!(
            normalize_batch(
                &s,
                &ExtractionBatch {
                    entities: vec![bad_range],
                    ..Default::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_evidence_above_method_ceiling() {
        let s = scope();
        let e = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Verified),
            "a.rs",
        );
        let err = normalize_batch(
            &s,
            &ExtractionBatch {
                evidence: vec![e],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, CieError::GradeCeilingExceeded { .. }));
    }
}
