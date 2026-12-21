use cie_core::ids::*;
use cie_core::model::*;
use cie_core::revision::RevisionRange;

#[test]
fn extraction_batch_default_is_empty() {
    let b = ExtractionBatch::new();
    assert!(b.is_empty());
}

#[test]
fn evidence_grade_ordering_static_only() {
    assert!(EvidenceGrade::Inferred < EvidenceGrade::Structural);
    assert!(EvidenceGrade::Structural < EvidenceGrade::Declared);
    assert!(EvidenceGrade::Declared < EvidenceGrade::Verified);
}

#[test]
fn runtime_relationship_kind_flag() {
    assert!(RelationshipKind::ObservedIn.is_runtime());
    assert!(RelationshipKind::ExecutedAs.is_runtime());
    assert!(RelationshipKind::DeployedIn.is_runtime());
    assert!(!RelationshipKind::Calls.is_runtime());
}

#[test]
fn relationship_requires_evidence_by_convention() {
    // The type allows constructing an empty evidence vec, but validation (cie-relationships, later phases)
    // must reject it. Here we assert the invariant is representable and visible.
    let project = derive_project_id(&derive_tenant_id("t"), "p");
    let src = derive_entity_key(&project, "function", "a");
    let tgt = derive_entity_key(&project, "function", "b");
    let rel = Relationship {
        id: derive_relationship_id("CALLS", &src, &tgt, None),
        kind: RelationshipKind::Calls,
        source: src,
        target: tgt,
        attrs: Default::default(),
        valid: RevisionRange::open_from(0),
        evidence: vec![],
    };
    assert!(
        rel.evidence.is_empty(),
        "empty evidence is representable; validator must reject"
    );
}
