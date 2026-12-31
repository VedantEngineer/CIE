use cie_core::revision::RevisionRef;
use std::str::FromStr;

#[test]
fn revision_ref_parses_and_displays() {
    let w = RevisionRef::from_str("workspace:abc").unwrap();
    assert_eq!(w.to_string(), "workspace:abc");
    let g = RevisionRef::from_str("git:deadbeef").unwrap();
    assert_eq!(g.to_string(), "git:deadbeef");
    let d = RevisionRef::from_str("deployment:prod/api").unwrap();
    assert_eq!(d.to_string(), "deployment:prod/api");
    assert!(RevisionRef::from_str("latest").is_err());
    assert!(RevisionRef::from_str("git:").is_err());
    assert!(RevisionRef::from_str("deployment:prod").is_err());
}
