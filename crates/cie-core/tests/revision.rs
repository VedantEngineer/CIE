use cie_core::revision::{RevisionRange, RevisionRef};
use std::str::FromStr;

#[test]
fn revision_range_validates_bounds() {
    assert!(RevisionRange::new(0, Some(0)).is_ok());
    assert!(RevisionRange::new(0, Some(1)).is_ok());
    assert!(RevisionRange::new(2, Some(1)).is_err());
    assert!(RevisionRange::new(5, None).is_ok());
}

#[test]
fn revision_range_contains() {
    let r = RevisionRange::new(2, Some(5)).unwrap();
    assert!(!r.contains(1));
    assert!(r.contains(2));
    assert!(r.contains(4));
    assert!(!r.contains(5));

    let open = RevisionRange::open_from(3);
    assert!(!open.contains(2));
    assert!(open.contains(3));
    assert!(open.contains(999));
}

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
