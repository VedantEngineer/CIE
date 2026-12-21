use cie_core::revision::RevisionRange;
use proptest::prelude::*;

proptest! {
    #[test]
    fn valid_range_contains_start(start in 0u64..10000, len in 0u64..10000) {
        let end = start + len;
        let r = RevisionRange::new(start, Some(end)).unwrap();
        prop_assert!(r.contains(start));
        if len > 0 {
            prop_assert!(r.contains(end - 1));
            prop_assert!(!r.contains(end));
        }
    }

    #[test]
    fn invalid_range_rejected(start in 1u64..10000, delta in 1u64..10000) {
        let end = start - delta.min(start);
        if start > end {
            prop_assert!(RevisionRange::new(start, Some(end)).is_err());
        }
    }

    #[test]
    fn open_range_contains_all_from_start(start in 0u64..10000, probe in 0u64..20000) {
        let r = RevisionRange::open_from(start);
        prop_assert_eq!(r.contains(probe), probe >= start);
    }
}
