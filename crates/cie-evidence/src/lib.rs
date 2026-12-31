#![forbid(unsafe_code)]

//! Evidence grading, producer identity, and trust/promotion rules.
//! This crate owns provenance policy; it does not perform I/O.

use cie_core::{CieError, Evidence, EvidenceGrade, ProducerRef, Result};
use serde::{Deserialize, Serialize};

pub use cie_core::ids::canonical_evidence_ref;

/// A registered producer with an explicit static grade ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProducerRegistration {
    pub producer: ProducerRef,
    pub ceiling: EvidenceGrade,
    /// If true, this producer is a registered verifier and may emit Verified.
    pub is_verifier: bool,
}

impl ProducerRegistration {
    pub fn new(producer: ProducerRef, ceiling: EvidenceGrade, is_verifier: bool) -> Self {
        Self {
            producer,
            ceiling,
            is_verifier,
        }
    }
}

/// Returns the effective static grade among the provided evidence records.
/// Runtime/operational evidence (static_grade=None) is ignored for static grading.
pub fn effective_static_grade<'a>(
    evidence: impl IntoIterator<Item = &'a Evidence>,
) -> Option<EvidenceGrade> {
    evidence.into_iter().filter_map(|e| e.static_grade).max()
}

/// Whether any runtime/operational evidence is present.
pub fn has_runtime_evidence<'a>(evidence: impl IntoIterator<Item = &'a Evidence>) -> bool {
    evidence.into_iter().any(|e| e.is_runtime())
}

/// Validate that a static evidence record's grade does not exceed the producer's ceiling.
/// Runtime evidence has no static grade and is not filtered by min static grade.
pub fn enforce_static_grade_ceiling(evidence: &Evidence, ceiling: EvidenceGrade) -> Result<()> {
    let Some(actual) = evidence.static_grade else {
        return Ok(());
    };
    if actual > ceiling {
        return Err(CieError::GradeCeilingExceeded {
            producer: evidence.producer.name.clone(),
            ceiling,
            actual,
        });
    }
    if actual == EvidenceGrade::Verified && ceiling < EvidenceGrade::Verified {
        return Err(CieError::GradeCeilingExceeded {
            producer: evidence.producer.name.clone(),
            ceiling,
            actual,
        });
    }
    Ok(())
}

/// Promotion rule: a static grade can only move upward by attaching a new evidence record
/// from a stronger method. Runtime evidence never promotes static grade.
pub fn can_promote_static(
    current: Option<EvidenceGrade>,
    new_record: Option<EvidenceGrade>,
) -> bool {
    match (current, new_record) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(cur), Some(new_grade)) => new_grade > cur,
    }
}

/// Default static ceilings by producer class.
pub fn default_static_ceiling_for_method(
    method: &cie_core::EvidenceMethod,
) -> Option<EvidenceGrade> {
    use cie_core::EvidenceMethod::*;
    match method {
        SemanticIndex => Some(EvidenceGrade::Verified),
        SyntaxTree => Some(EvidenceGrade::Structural),
        Manifest | DocumentReference => Some(EvidenceGrade::Declared),
        Heuristic | LlmInference | ManualAssertion => Some(EvidenceGrade::Inferred),
        RuntimeObservation => None, // runtime evidence, tracked separately
        Extension(_) => Some(EvidenceGrade::Inferred),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{
        EvidenceMethod, EvidenceRef,
        ids::{RevisionId, derive_evidence_id},
    };

    fn mk_static(grade: EvidenceGrade, method: EvidenceMethod) -> Evidence {
        let rev = RevisionId::from_raw("rev1");
        let prod = ProducerRef::new("test-producer", "0.0.1");
        Evidence {
            id: derive_evidence_id(
                &prod.name,
                &prod.version,
                &rev,
                &format!("ref:{grade:?}:{method:?}"),
            ),
            method,
            static_grade: Some(grade),
            confidence: None,
            producer: prod,
            verifier: None,
            revision: rev,
            reference: EvidenceRef::IndexRecord {
                locator: "x".into(),
            },
        }
    }

    fn mk_runtime() -> Evidence {
        let rev = RevisionId::from_raw("rev1");
        let prod = ProducerRef::new("runtime-producer", "0.0.1");
        Evidence {
            id: derive_evidence_id(&prod.name, &prod.version, &rev, "runtime:1"),
            method: EvidenceMethod::RuntimeObservation,
            static_grade: None,
            confidence: None,
            producer: prod,
            verifier: None,
            revision: rev,
            reference: EvidenceRef::ExternalRecord {
                system: "otel".into(),
                record_id: "span-1".into(),
            },
        }
    }

    #[test]
    fn canonical_evidence_ref_is_stable() {
        use cie_core::{ArtifactId, SourceSpan};
        let artifact = ArtifactId::from_raw("art1");
        let span = EvidenceRef::SourceSpan {
            span: SourceSpan {
                artifact_id: artifact,
                start_byte: 10,
                end_byte: 42,
                start_line: 2,
                start_col: 1,
                end_line: 3,
                end_col: 5,
            },
        };
        assert_eq!(canonical_evidence_ref(&span), "span:art1:10:42");
        assert_eq!(
            canonical_evidence_ref(&EvidenceRef::Manifest {
                artifact_id: ArtifactId::from_raw("art1"),
                locator: "deps:serde".into(),
            }),
            "manifest:art1:deps:serde"
        );
        assert_eq!(
            canonical_evidence_ref(&EvidenceRef::IndexRecord {
                locator: "scip:sym".into()
            }),
            "index:scip:sym"
        );
    }

    #[test]
    fn effective_static_grade_ignores_runtime() {
        let a = mk_static(EvidenceGrade::Structural, EvidenceMethod::SyntaxTree);
        let b = mk_static(EvidenceGrade::Declared, EvidenceMethod::Manifest);
        let r = mk_runtime();
        assert_eq!(
            effective_static_grade([&a, &r, &b]),
            Some(EvidenceGrade::Declared)
        );
        assert_eq!(effective_static_grade([&r]), None);
        assert!(has_runtime_evidence([&a, &r]));
    }

    #[test]
    fn ceiling_rejects_upgrade() {
        let e = mk_static(EvidenceGrade::Verified, EvidenceMethod::ManualAssertion);
        let err = enforce_static_grade_ceiling(&e, EvidenceGrade::Inferred).unwrap_err();
        match err {
            CieError::GradeCeilingExceeded {
                actual, ceiling, ..
            } => {
                assert_eq!(actual, EvidenceGrade::Verified);
                assert_eq!(ceiling, EvidenceGrade::Inferred);
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn runtime_evidence_not_subject_to_static_ceiling() {
        let r = mk_runtime();
        enforce_static_grade_ceiling(&r, EvidenceGrade::Inferred).unwrap();
    }

    #[test]
    fn no_implicit_static_promotion() {
        assert!(can_promote_static(None, Some(EvidenceGrade::Inferred)));
        assert!(can_promote_static(
            Some(EvidenceGrade::Inferred),
            Some(EvidenceGrade::Structural)
        ));
        assert!(!can_promote_static(
            Some(EvidenceGrade::Verified),
            Some(EvidenceGrade::Structural)
        ));
        assert!(!can_promote_static(
            Some(EvidenceGrade::Structural),
            Some(EvidenceGrade::Structural)
        ));
        assert!(!can_promote_static(Some(EvidenceGrade::Structural), None)); // runtime never promotes
    }
}
