use cie_core::ids::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn entity_key_is_deterministic(tenant in "[a-z]{1,8}", project in "[a-z]{1,8}", kind in "[a-z_]{1,12}", name in "[a-z::]{1,32}") {
        let p = derive_project_id(&derive_tenant_id(&tenant), &project);
        let a = derive_entity_key(&p, &kind, &name);
        let b = derive_entity_key(&p, &kind, &name);
        prop_assert_eq!(a, b);
    }

    #[test]
    fn different_names_produce_different_keys(tenant in "[a-z]{1,8}", project in "[a-z]{1,8}", kind in "[a-z_]{1,12}", a in "[a-z]{1,16}", b in "[a-z]{1,16}") {
        prop_assume!(a != b);
        let p = derive_project_id(&derive_tenant_id(&tenant), &project);
        let ka = derive_entity_key(&p, &kind, &a);
        let kb = derive_entity_key(&p, &kind, &b);
        prop_assert_ne!(ka, kb);
    }
}
