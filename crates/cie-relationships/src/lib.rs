#![forbid(unsafe_code)]

//! Canonical relationship allowlist, validation and duplicate merging (RFC 0001 §4, §10).
//! Derivation layer; no I/O. A relationship without evidence is always rejected.

use cie_core::ids::derive_relationship_id;
use cie_core::{
    CieError, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceId, ExtractionBatch,
    Relationship, RelationshipId, RelationshipKind, RevisionId, RuntimeMode,
};
use cie_evidence::{
    ProducerRegistration, default_static_ceiling_for_method, effective_static_grade,
    enforce_static_grade_ceiling,
};
use std::collections::BTreeMap;

use EntityKind as K;

const CORE_CONTAINER_SOURCES: &[K] = &[
    K::Repository,
    K::Package,
    K::Module,
    K::Type,
    K::Function,
    K::Test,
    K::Service,
];
const CORE_CONTAINER_TARGETS: &[K] = &[
    K::Package,
    K::Module,
    K::Type,
    K::Function,
    K::Test,
    K::ConfigKey,
    K::DocSection,
    K::Service,
    K::PackageVersion,
];

/// Canonical allowlist from RFC 0001 §4. Returns `(allowed_sources, allowed_targets)`.
/// `None` means the kind is unknown or requires a domain extension validator.
pub fn allowed_endpoints(
    kind: &RelationshipKind,
) -> Option<(&'static [EntityKind], &'static [EntityKind])> {
    use EntityKind as K;
    use RelationshipKind as R;
    const MODULE_TYPES: &[K] = &[K::Module, K::Type, K::Function, K::Test, K::Service];
    const SYMBOL_TARGETS: &[K] = &[
        K::Type,
        K::Function,
        K::Test,
        K::ConfigKey,
        K::Service,
        K::Module,
    ];
    const SEMANTIC_SOURCES: &[K] = &[K::Function, K::Type, K::Module, K::Test, K::Service];
    const SEMANTIC_TARGETS: &[K] = &[
        K::Function,
        K::Type,
        K::Module,
        K::ConfigKey,
        K::Service,
        K::ExternalDependency,
    ];
    const DOC_TARGETS: &[K] = &[
        K::Module,
        K::Type,
        K::Function,
        K::Service,
        K::ConfigKey,
        K::Package,
        K::Repository,
        K::Test,
    ];
    match kind {
        R::Contains => Some((CORE_CONTAINER_SOURCES, CORE_CONTAINER_TARGETS)),
        R::Defines => Some((MODULE_TYPES, SYMBOL_TARGETS)),
        R::References => Some((SEMANTIC_SOURCES, SEMANTIC_TARGETS)),
        R::Calls => Some((&[K::Function, K::Test], &[K::Function])),
        R::Implements => Some((&[K::Type], &[K::Type])),
        R::Overrides => Some((&[K::Function], &[K::Function])),
        R::Extends => Some((&[K::Type, K::Module], &[K::Type, K::Module])),
        R::Imports => Some((
            &[K::Module, K::Package, K::Repository],
            &[K::Module, K::Package, K::ExternalDependency],
        )),
        R::DependsOn => Some((
            &[
                K::Repository,
                K::Package,
                K::Module,
                K::Service,
                K::ExternalDependency,
            ],
            &[
                K::Package,
                K::ExternalDependency,
                K::PackageVersion,
                K::Service,
                K::Module,
            ],
        )),
        R::Tests => Some((
            &[K::Test, K::Function],
            &[K::Function, K::Type, K::Module, K::Service],
        )),
        R::Documents => Some((&[K::DocSection], DOC_TARGETS)),
        R::Configures => Some((
            &[K::ConfigKey],
            &[
                K::Function,
                K::Type,
                K::Module,
                K::Service,
                K::Package,
                K::Repository,
            ],
        )),
        R::Supersedes | R::ObservedIn | R::ExecutedAs | R::DeployedIn | R::Extension(_) => None,
    }
}

fn core_kind(kind: &EntityKind) -> Option<EntityKind> {
    match kind {
        K::Extension(_) => None,
        other => Some(other.clone()),
    }
}

/// Check RFC 0001 §4 endpoint rules, including dynamic rules for `SUPERSEDES`
/// (same kind as source) and operational kinds (extension-defined targets).
pub fn is_endpoint_allowed(
    kind: &RelationshipKind,
    source: &EntityKind,
    target: &EntityKind,
) -> bool {
    if matches!(source, K::Extension(_)) {
        return false;
    }
    // ADR 0018: only a package has versions, and a declaration leads to a package.
    match (kind, source, target) {
        (RelationshipKind::Contains, source, K::PackageVersion) => return *source == K::Package,
        (RelationshipKind::DependsOn, K::ExternalDependency, target) => {
            return matches!(target, K::Package | K::PackageVersion);
        }
        _ => {}
    }
    match kind {
        RelationshipKind::Supersedes => source == target && core_kind(source).is_some(),
        RelationshipKind::ObservedIn => {
            matches!(
                source,
                K::Function | K::Service | K::Module | K::ExternalDependency
            ) && matches!(target, K::Extension(_))
        }
        RelationshipKind::ExecutedAs => {
            matches!(source, K::Function | K::Service) && matches!(target, K::Extension(_))
        }
        RelationshipKind::DeployedIn => {
            matches!(source, K::Repository | K::Service | K::Package)
                && matches!(target, K::Extension(_))
        }
        RelationshipKind::Extension(_) => false, // requires a registered domain extension
        other => allowed_endpoints(other).is_some_and(|(sources, targets)| {
            let src_core = core_kind(source);
            let tgt_core = core_kind(target);
            sources.iter().any(|s| Some(s) == src_core.as_ref())
                && targets.iter().any(|t| Some(t) == tgt_core.as_ref())
        }),
    }
}

#[derive(Debug, Clone)]
pub struct ValidationOptions<'a> {
    pub revision: &'a RevisionId,
    /// Entity kinds already existing at the target revision (cross-batch validation).
    pub known_entities: &'a BTreeMap<EntityKey, EntityKind>,
    /// Registered producers; producers with `is_verifier = true` may emit Verified.
    pub registrations: &'a [ProducerRegistration],
}

impl<'a> ValidationOptions<'a> {
    pub fn new(
        revision: &'a RevisionId,
        known_entities: &'a BTreeMap<EntityKey, EntityKind>,
        registrations: &'a [ProducerRegistration],
    ) -> Self {
        Self {
            revision,
            known_entities,
            registrations,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationStats {
    pub entities: usize,
    pub relationships_in: usize,
    pub relationships_out: usize,
    pub evidence: usize,
    pub merged_relationships: usize,
}

fn effective_ceiling(
    evidence: &Evidence,
    registrations: &[ProducerRegistration],
) -> Option<EvidenceGrade> {
    registrations
        .iter()
        .find(|r| r.producer == evidence.producer)
        .map(|r| {
            if !r.is_verifier && r.ceiling >= EvidenceGrade::Verified {
                EvidenceGrade::Declared
            } else {
                r.ceiling
            }
        })
        .or_else(|| default_static_ceiling_for_method(&evidence.method))
}

/// Validate and deterministically merge a batch. Rejects:
/// - relationships without evidence or with dangling evidence references;
/// - evidence whose ID, revision or producer ceiling is invalid;
/// - endpoints missing at the target revision or outside the RFC allowlist;
/// - invalid revision ranges.
pub fn validate_batch(
    batch: &ExtractionBatch,
    opts: &ValidationOptions<'_>,
) -> Result<(ExtractionBatch, ValidationStats), CieError> {
    let mut stats = ValidationStats {
        entities: batch.entities.len(),
        relationships_in: batch.relationships.len(),
        evidence: batch.evidence.len(),
        ..Default::default()
    };

    let mut evidence_map: BTreeMap<EvidenceId, Evidence> = BTreeMap::new();
    for e in &batch.evidence {
        let expected = e.derived_id();
        if e.id != expected {
            return Err(CieError::InvalidRelationship(format!(
                "evidence ID mismatch: {} != {expected}",
                e.id
            )));
        }
        if !e.has_fitting_verifier() {
            return Err(CieError::InvalidRelationship(format!(
                "evidence {} must name a verifier if it is Verified, and only then",
                e.id
            )));
        }
        if &e.revision != opts.revision {
            return Err(CieError::InvalidRelationship(format!(
                "evidence {} belongs to another revision",
                e.id
            )));
        }
        if let Some(ceiling) = effective_ceiling(e, opts.registrations) {
            enforce_static_grade_ceiling(e, ceiling)?;
        }
        if e.static_grade == Some(EvidenceGrade::Verified)
            && !opts
                .registrations
                .iter()
                .any(|r| r.producer == e.producer && r.is_verifier)
        {
            return Err(CieError::GradeCeilingExceeded {
                producer: e.producer.name.clone(),
                ceiling: EvidenceGrade::Declared,
                actual: EvidenceGrade::Verified,
            });
        }
        evidence_map.insert(e.id.clone(), e.clone());
    }

    let mut entity_kinds: BTreeMap<EntityKey, EntityKind> = opts.known_entities.clone();
    for e in &batch.entities {
        if let Some(prev) = entity_kinds.insert(e.key.clone(), e.kind.clone())
            && prev != e.kind
        {
            return Err(CieError::InvalidRelationship(format!(
                "conflicting kinds for entity {}",
                e.key
            )));
        }
    }

    let mut merged: BTreeMap<RelationshipId, Relationship> = BTreeMap::new();
    for r in &batch.relationships {
        if r.evidence.is_empty() {
            return Err(CieError::MissingEvidence(r.id.to_string()));
        }
        for evidence_id in &r.evidence {
            if !evidence_map.contains_key(evidence_id) {
                return Err(CieError::MissingEvidence(format!(
                    "relationship {} references unknown evidence {evidence_id}",
                    r.id
                )));
            }
        }
        let source_kind = entity_kinds.get(&r.source).ok_or_else(|| {
            CieError::InvalidRelationship(format!(
                "relationship {} source {} does not exist at revision {}",
                r.id, r.source, opts.revision
            ))
        })?;
        let target_kind = entity_kinds.get(&r.target).ok_or_else(|| {
            CieError::InvalidRelationship(format!(
                "relationship {} target {} does not exist at revision {}",
                r.id, r.target, opts.revision
            ))
        })?;
        if !is_endpoint_allowed(&r.kind, source_kind, target_kind) {
            return Err(CieError::InvalidRelationship(format!(
                "endpoints {source_kind} -> {target_kind} not allowed for {}",
                r.kind
            )));
        }
        let expected = derive_relationship_id(
            r.kind.as_str(),
            &r.source,
            &r.target,
            r.attrs.get("qualifier").and_then(|v| v.as_str()),
        );
        if r.id != expected {
            return Err(CieError::InvalidRelationship(format!(
                "relationship ID mismatch: {} != {expected}",
                r.id
            )));
        }
        match merged.remove(&r.id) {
            Some(mut prev) => {
                stats.merged_relationships += 1;
                prev.attrs.extend(r.attrs.clone());
                prev.evidence.extend(r.evidence.iter().cloned());
                prev.evidence.sort();
                prev.evidence.dedup();
                merged.insert(r.id.clone(), prev);
            }
            None => {
                let mut rel = r.clone();
                rel.evidence.sort();
                rel.evidence.dedup();
                merged.insert(r.id.clone(), rel);
            }
        }
    }

    let result = ExtractionBatch {
        entities: batch.entities.clone(),
        relationships: merged.into_values().collect(),
        evidence: evidence_map.into_values().collect(),
    };
    stats.relationships_out = result.relationships.len();
    Ok((result, stats))
}

/// Query-time selection: `min_grade` filters **static** grades only;
/// runtime relationships are governed solely by `runtime_mode`.
pub fn select_by_grade(
    relationships: &[Relationship],
    evidence: &BTreeMap<EvidenceId, Evidence>,
    min_grade: EvidenceGrade,
    runtime_mode: RuntimeMode,
) -> Vec<Relationship> {
    relationships
        .iter()
        .filter(|r| {
            if r.kind.is_runtime() {
                match runtime_mode {
                    RuntimeMode::Exclude => false,
                    RuntimeMode::Include | RuntimeMode::Only => true,
                }
            } else {
                match runtime_mode {
                    RuntimeMode::Only => false,
                    RuntimeMode::Exclude | RuntimeMode::Include => {
                        let records: Vec<&Evidence> = r
                            .evidence
                            .iter()
                            .filter_map(|id| evidence.get(id))
                            .collect();
                        effective_static_grade(records).is_some_and(|g| g >= min_grade)
                    }
                }
            }
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::ids::{canonical_evidence_ref, derive_entity_key, derive_evidence_id};
    use cie_core::ids::{derive_project_id, derive_tenant_id};
    use cie_core::{
        ArtifactId, Attributes, EvidenceMethod, EvidenceRef, ProducerRef, SourceSpan, TenantScope,
    };

    fn scope() -> TenantScope {
        let tenant = derive_tenant_id("tenant-rels");
        let project = derive_project_id(&tenant, "proj-rels");
        TenantScope::new(tenant, project)
    }

    fn entity(s: &TenantScope, kind: EntityKind, qn: &str) -> cie_core::Entity {
        cie_core::Entity {
            key: derive_entity_key(&s.project_id, kind.as_str(), qn),
            kind,
            name: qn.rsplit("::").next().unwrap().to_owned(),
            qualified_name: qn.to_owned(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
        }
    }

    fn evidence(
        method: EvidenceMethod,
        grade: Option<EvidenceGrade>,
        producer: &str,
        rev: &RevisionId,
        locator: &str,
    ) -> Evidence {
        let producer = ProducerRef::new(producer, "1.0.0");
        let start_byte = locator.len() as u32;
        let reference = EvidenceRef::SourceSpan {
            span: SourceSpan {
                artifact_id: ArtifactId::from_raw("a1"),
                start_byte,
                end_byte: start_byte + 10,
                start_line: 1,
                start_col: 1,
                end_line: 1,
                end_col: 11,
            },
        };
        let id = derive_evidence_id(
            &producer.name,
            &producer.version,
            rev,
            &canonical_evidence_ref(&reference),
        );
        Evidence {
            id,
            method,
            static_grade: grade,
            confidence: None,
            producer,
            verifier: None,
            revision: rev.clone(),
            reference,
        }
    }

    fn contains_rel(
        source: &cie_core::Entity,
        target: &cie_core::Entity,
        evidence_ids: Vec<EvidenceId>,
    ) -> Relationship {
        let id = derive_relationship_id("CONTAINS", &source.key, &target.key, None);
        Relationship {
            id,
            kind: RelationshipKind::Contains,
            source: source.key.clone(),
            target: target.key.clone(),
            attrs: Attributes::new(),
            evidence: evidence_ids,
        }
    }

    #[test]
    fn canonical_allowlist_matches_rfc() {
        use RelationshipKind as R;
        assert!(is_endpoint_allowed(
            &RelationshipKind::Contains,
            &EntityKind::Module,
            &EntityKind::Function
        ));
        assert!(!is_endpoint_allowed(
            &RelationshipKind::Contains,
            &EntityKind::ConfigKey,
            &EntityKind::Module
        ));
        assert!(is_endpoint_allowed(
            &RelationshipKind::Imports,
            &EntityKind::Module,
            &EntityKind::ExternalDependency
        ));
        for (kind, source, target, allowed) in [
            (R::Contains, K::Package, K::PackageVersion, true),
            (R::Contains, K::Module, K::PackageVersion, false),
            (R::DependsOn, K::Package, K::ExternalDependency, true),
            (R::DependsOn, K::ExternalDependency, K::PackageVersion, true),
            (R::DependsOn, K::ExternalDependency, K::Package, true),
            (R::DependsOn, K::ExternalDependency, K::Module, false),
        ] {
            assert_eq!(is_endpoint_allowed(&kind, &source, &target), allowed);
        }
        assert!(!is_endpoint_allowed(
            &RelationshipKind::Calls,
            &EntityKind::Type,
            &EntityKind::Function
        ));
        assert!(is_endpoint_allowed(
            &RelationshipKind::Overrides,
            &EntityKind::Function,
            &EntityKind::Function
        ));
        assert!(!is_endpoint_allowed(
            &RelationshipKind::Overrides,
            &EntityKind::Type,
            &EntityKind::Type
        ));
        assert!(is_endpoint_allowed(
            &RelationshipKind::Supersedes,
            &EntityKind::Module,
            &EntityKind::Module
        ));
        assert!(!is_endpoint_allowed(
            &RelationshipKind::Supersedes,
            &EntityKind::Module,
            &EntityKind::Type
        ));
        assert!(!is_endpoint_allowed(
            &RelationshipKind::Extension("monitoring.OBSERVES".into()),
            &EntityKind::Function,
            &EntityKind::Extension("monitoring.Op".into())
        ));
    }

    #[test]
    fn rejects_missing_evidence_and_bad_endpoints() {
        let s = scope();
        let rev = RevisionId::from_raw("rev-1");
        let m = entity(&s, EntityKind::Module, "crate");
        let f = entity(&s, EntityKind::Function, "crate::f");
        let known = BTreeMap::new();
        let opts = ValidationOptions::new(&rev, &known, &[]);

        let no_evidence = contains_rel(&m, &f, vec![]);
        let err = validate_batch(
            &ExtractionBatch {
                entities: vec![m.clone(), f.clone()],
                relationships: vec![no_evidence],
                ..Default::default()
            },
            &opts,
        )
        .unwrap_err();
        assert!(matches!(err, CieError::MissingEvidence(_)));

        let e = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Structural),
            "cie-rust-tree-sitter",
            &rev,
            "1",
        );
        let config = entity(&s, EntityKind::ConfigKey, "crate::cfg");
        let invalid = contains_rel(&config, &m, vec![e.id.clone()]);
        let err = validate_batch(
            &ExtractionBatch {
                entities: vec![m, f, config],
                relationships: vec![invalid],
                evidence: vec![e],
            },
            &opts,
        )
        .unwrap_err();
        assert!(matches!(err, CieError::InvalidRelationship(_)));
    }

    #[test]
    fn merges_duplicate_relationships_and_enforces_ceiling() {
        let s = scope();
        let rev = RevisionId::from_raw("rev-1");
        let m = entity(&s, EntityKind::Module, "crate");
        let f = entity(&s, EntityKind::Function, "crate::f");
        let e = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Structural),
            "cie-rust-tree-sitter",
            &rev,
            "1",
        );
        let r = contains_rel(&m, &f, vec![e.id.clone()]);
        let known = BTreeMap::new();
        let opts = ValidationOptions::new(&rev, &known, &[]);
        let (out, stats) = validate_batch(
            &ExtractionBatch {
                entities: vec![m, f],
                relationships: vec![r.clone(), r],
                evidence: vec![e],
            },
            &opts,
        )
        .unwrap();
        assert_eq!(stats.merged_relationships, 1);
        assert_eq!(out.relationships.len(), 1);

        let bad = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Verified),
            "cie-rust-tree-sitter",
            &rev,
            "2",
        );
        let err = validate_batch(
            &ExtractionBatch {
                evidence: vec![bad],
                ..Default::default()
            },
            &opts,
        )
        .unwrap_err();
        assert!(matches!(err, CieError::InvalidRelationship(_)));
    }

    #[test]
    fn verified_needs_a_verifier_and_nothing_else_has_one() {
        let rev = RevisionId::from_raw("rev-1");
        let known = BTreeMap::new();
        let index = ProducerRef::new("index", "1.0.0");
        let trusted = [ProducerRegistration::new(
            index,
            EvidenceGrade::Verified,
            true,
        )];
        let opts = ValidationOptions::new(&rev, &known, &trusted);
        let accepted = |grade, verifier: Option<&str>| {
            let method = EvidenceMethod::SemanticIndex;
            let mut e = evidence(method, Some(grade), "index", &rev, "1");
            e.verifier = verifier.map(|version| ProducerRef::new("resolver", version));
            e.id = e.derived_id();
            let id = e.id.clone();
            let batch = ExtractionBatch {
                evidence: vec![e],
                ..Default::default()
            };
            validate_batch(&batch, &opts).map(|_| id)
        };
        assert!(accepted(EvidenceGrade::Verified, None).is_err());
        assert!(accepted(EvidenceGrade::Structural, Some("1")).is_err());
        let one = accepted(EvidenceGrade::Verified, Some("1")).unwrap();
        let two = accepted(EvidenceGrade::Verified, Some("2")).unwrap();
        assert_ne!(one, two, "another verifier is another piece of evidence");
    }

    #[test]
    fn min_grade_filters_static_only_and_runtime_uses_explicit_mode() {
        let s = scope();
        let rev = RevisionId::from_raw("rev-1");
        let m = entity(&s, EntityKind::Module, "crate");
        let f = entity(&s, EntityKind::Function, "crate::f");
        let ext = entity(&s, EntityKind::Extension("runtime.Op".into()), "op:1");
        let e_struct = evidence(
            EvidenceMethod::SyntaxTree,
            Some(EvidenceGrade::Structural),
            "p1",
            &rev,
            "1",
        );
        let e_runtime = evidence(EvidenceMethod::RuntimeObservation, None, "p2", &rev, "2");
        let static_rel = contains_rel(&m, &f, vec![e_struct.id.clone()]);
        let runtime_id = derive_relationship_id("OBSERVED_IN", &f.key, &ext.key, None);
        let runtime_rel = Relationship {
            id: runtime_id,
            kind: RelationshipKind::ObservedIn,
            source: f.key,
            target: ext.key,
            attrs: Attributes::new(),
            evidence: vec![e_runtime.id.clone()],
        };
        let evidence_map: BTreeMap<_, _> = [e_struct, e_runtime]
            .into_iter()
            .map(|e| (e.id.clone(), e))
            .collect();
        let rels = vec![static_rel.clone(), runtime_rel.clone()];

        assert_eq!(
            select_by_grade(
                &rels,
                &evidence_map,
                EvidenceGrade::Inferred,
                RuntimeMode::Exclude
            ),
            vec![static_rel.clone()]
        );
        assert_eq!(
            select_by_grade(
                &rels,
                &evidence_map,
                EvidenceGrade::Verified,
                RuntimeMode::Exclude
            ),
            vec![]
        );
        assert_eq!(
            select_by_grade(
                &rels,
                &evidence_map,
                EvidenceGrade::Inferred,
                RuntimeMode::Only
            ),
            vec![runtime_rel.clone()]
        );
        assert_eq!(
            select_by_grade(
                &rels,
                &evidence_map,
                EvidenceGrade::Inferred,
                RuntimeMode::Include
            ),
            rels
        );
    }
}
