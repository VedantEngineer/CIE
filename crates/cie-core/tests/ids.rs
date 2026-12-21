use cie_core::ids::*;

#[test]
fn deterministic_artifact_id() {
    let project = derive_project_id(&derive_tenant_id("t1"), "p1");
    let a = derive_artifact_id(&project, "src/lib.rs", "abc123");
    let b = derive_artifact_id(&project, "src/lib.rs", "abc123");
    assert_eq!(a, b);
    let c = derive_artifact_id(&project, "src/lib.rs", "abc124");
    assert_ne!(a, c);
}

#[test]
fn deterministic_entity_key() {
    let project = derive_project_id(&derive_tenant_id("t1"), "p1");
    let k1 = derive_entity_key(&project, "function", "mycrate::foo");
    let k2 = derive_entity_key(&project, "function", "mycrate::foo");
    assert_eq!(k1, k2);
    let k3 = derive_entity_key(&project, "function", "mycrate::bar");
    assert_ne!(k1, k3);
}

#[test]
fn different_domains_do_not_collide() {
    let project = derive_project_id(&derive_tenant_id("t1"), "p1");
    // same trailing fields but different domains via different constructors
    let artifact = derive_artifact_id(&project, "x", "y").as_str().to_owned();
    let entity = derive_entity_key(&project, "x", "y").as_str().to_owned();
    assert_ne!(artifact, entity);
}

#[test]
fn relationship_id_includes_qualifier() {
    let project = derive_project_id(&derive_tenant_id("t1"), "p1");
    let src = derive_entity_key(&project, "function", "a");
    let tgt = derive_entity_key(&project, "function", "b");
    let r1 = derive_relationship_id("CALLS", &src, &tgt, None);
    let r2 = derive_relationship_id("CALLS", &src, &tgt, None);
    let r3 = derive_relationship_id("CALLS", &src, &tgt, Some("callsite:10:5"));
    assert_eq!(r1, r2);
    assert_ne!(r1, r3);
}
