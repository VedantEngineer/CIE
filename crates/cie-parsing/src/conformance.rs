//! Shared conformance suite that every `LanguageAdapter` must pass.
//! Checks determinism, ID derivation, evidence grading, producer identity,
//! revision scoping and error tolerance.

use crate::{AdapterError, ExtractionContext, LanguageAdapter, SourceArtifact};
use cie_core::ids::{derive_entity_key, derive_evidence_id};
use cie_core::{EvidenceRef, RelationshipKind};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceReport {
    pub entities: usize,
    pub relationships: usize,
    pub evidence: usize,
    pub degraded: bool,
}

pub fn assert_adapter_conformance(
    adapter: &dyn LanguageAdapter,
    source: &SourceArtifact,
    ctx: &ExtractionContext,
) -> ConformanceReport {
    assert!(
        !adapter.supported_languages().is_empty(),
        "adapter must declare languages"
    );
    assert!(
        source.language.name == "rust"
            || adapter
                .supported_languages()
                .iter()
                .any(|l| l.name == source.language.name),
        "adapter does not support source language"
    );

    let first = adapter.extract(source, ctx);
    let second = adapter.extract(source, ctx);
    match (first, second) {
        (Ok(a), Ok(b)) => {
            // Elapsed time is intentionally excluded from determinism.
            assert_eq!(a.batch, b.batch, "adapter output must be deterministic");
            assert_eq!(
                a.degraded, b.degraded,
                "degraded flag must be deterministic"
            );
            assert_eq!(a.errors, b.errors, "errors must be deterministic");

            let producer = adapter.id();
            let evidence_ids: BTreeSet<_> = a.batch.evidence.iter().map(|e| e.id.clone()).collect();
            for e in &a.batch.evidence {
                assert_eq!(e.producer, producer, "producer identity mismatch");
                assert_eq!(e.revision, ctx.revision_id, "evidence revision mismatch");
                if let EvidenceRef::SourceSpan { span } = &e.reference {
                    assert_eq!(span.artifact_id, source.id, "span artifact mismatch");
                    assert!(span.start_byte <= span.end_byte, "span byte order");
                }
                let expected = derive_evidence_id(
                    &producer.name,
                    &producer.version,
                    &ctx.revision_id,
                    &cie_evidence::canonical_evidence_ref(&e.reference),
                );
                assert_eq!(e.id, expected, "evidence ID derivation mismatch");
                if let Some(grade) = e.static_grade {
                    assert!(
                        grade <= adapter.max_grade(),
                        "evidence grade {grade} exceeds adapter ceiling {}",
                        adapter.max_grade()
                    );
                }
            }
            for entity in &a.batch.entities {
                let key_input = entity
                    .symbol
                    .as_ref()
                    .map(|s| s.0.as_str())
                    .unwrap_or(entity.qualified_name.as_str());
                let expected =
                    derive_entity_key(&ctx.scope.project_id, entity.kind.as_str(), key_input);
                assert_eq!(entity.key, expected, "entity key derivation mismatch");
                assert_eq!(
                    entity.valid.start, ctx.valid_from,
                    "entity validity mismatch"
                );
                assert!(
                    entity.valid.end.is_none(),
                    "syntax entity must have open range"
                );
            }
            for rel in &a.batch.relationships {
                assert!(!rel.evidence.is_empty(), "relationship without evidence");
                for id in &rel.evidence {
                    assert!(evidence_ids.contains(id), "dangling evidence reference");
                }
                if rel.kind.is_runtime() {
                    assert_eq!(
                        a.batch
                            .evidence
                            .iter()
                            .find(|e| e.id == rel.evidence[0])
                            .and_then(|e| e.static_grade),
                        None,
                        "runtime evidence must not carry a static grade"
                    );
                } else if !matches!(rel.kind, RelationshipKind::Extension(_)) {
                    assert!(
                        a.batch
                            .evidence
                            .iter()
                            .find(|e| e.id == rel.evidence[0])
                            .and_then(|e| e.static_grade)
                            .is_some_and(|g| g <= adapter.max_grade()),
                        "static relationship grade exceeds ceiling"
                    );
                }
                assert_eq!(
                    rel.valid.start, ctx.valid_from,
                    "relationship validity mismatch"
                );
            }
            if a.degraded {
                assert!(!a.errors.is_empty(), "degraded output must explain why");
            }
            ConformanceReport {
                entities: a.batch.entities.len(),
                relationships: a.batch.relationships.len(),
                evidence: a.batch.evidence.len(),
                degraded: a.degraded,
            }
        }
        (Err(x), Err(y)) => {
            assert_eq!(x, y, "fatal adapter errors must be deterministic");
            ConformanceReport {
                entities: 0,
                relationships: 0,
                evidence: 0,
                degraded: true,
            }
        }
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => {
            panic!("non-deterministic fatal error: {e}")
        }
    }
}

/// Error-tolerant conformance: malformed bytes must never panic and must either
/// return a fatal `AdapterError` or a degraded result.
pub fn assert_error_tolerance(adapter: &dyn LanguageAdapter, ctx: &ExtractionContext) {
    let cases: Vec<Vec<u8>> = vec![
        b"pub struct Broken { fn ??? }".to_vec(),
        vec![0xff, 0xfe, 0x00, 0x01, b'{'],
        b"fn ".repeat(200),
        Vec::new(),
    ];
    for bytes in cases {
        let source = SourceArtifact {
            id: cie_core::ArtifactId::from_raw("fuzz-artifact"),
            project_relative_path: "src/lib.rs".into(),
            content_hash: blake3::hash(&bytes).to_hex().to_string(),
            bytes,
            language: cie_core::Language::rust(),
        };
        match adapter.extract(&source, ctx) {
            Ok(out) => {
                if out.degraded {
                    assert!(!out.errors.is_empty());
                }
            }
            Err(AdapterError::SizeLimit { .. })
            | Err(AdapterError::TimeLimit { .. })
            | Err(AdapterError::MemoryBudget)
            | Err(AdapterError::InvalidUtf8(_))
            | Err(AdapterError::Parser(_)) => {}
        }
    }
}
