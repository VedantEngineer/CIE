//! One value stands for everything that a stage may use, or that a result is built on. Equal
//! fingerprints mean equal values (ADR 0024, section 1).

use crate::ids::derive_id;
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;

/// Raise it when fields, their order or the way they are written change.
const SCHEME: &str = "1";

/// A type whose value is compared by its hash. Its JSON holds every field, in the order of the
/// declaration. No field may be left out with `serde(skip)`.
pub trait Fingerprint: Serialize {
    /// Keeps equal content of two types apart.
    const DOMAIN: &'static str;

    fn fingerprint(&self) -> String {
        let json = serde_json::to_string(self).expect("plain data can be written as JSON");
        derive_id(Self::DOMAIN, &[SCHEME, &json])
            .to_hex()
            .to_string()
    }
}

/// A value that was looked up on the computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Known<T> {
    /// An empty text is a value too.
    Value(T),
    Absent,
    /// It could not be read, so nobody can say whether it is the same as before.
    Unknown,
}

impl<T> Known<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Absent | Self::Unknown => None,
        }
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Known<U> {
        match self {
            Self::Value(value) => Known::Value(f(value)),
            Self::Absent => Known::Absent,
            Self::Unknown => Known::Unknown,
        }
    }
}

/// Two entries of a list have the same key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateKey(pub String);

impl fmt::Display for DuplicateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is listed twice", self.0)
    }
}

impl std::error::Error for DuplicateKey {}

/// A list in the order of its keys, whatever order it was given in. Written as pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sorted<K, V>(BTreeMap<K, V>);

impl<K: Ord + fmt::Debug, V> Sorted<K, V> {
    pub fn new(entries: impl IntoIterator<Item = (K, V)>) -> Result<Self, DuplicateKey> {
        let mut out = BTreeMap::new();
        for (key, value) in entries {
            if out.contains_key(&key) {
                return Err(DuplicateKey(format!("{key:?}")));
            }
            out.insert(key, value);
        }
        Ok(Self(out))
    }
}

impl<K, V> Default for Sorted<K, V> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<K, V> Deref for Sorted<K, V> {
    type Target = BTreeMap<K, V>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<K: Serialize, V: Serialize> Serialize for Sorted<K, V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(&self.0)
    }
}

/// The content of a file, written as its hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content(pub Vec<u8>);

impl Serialize for Content {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&blake3::hash(&self.0).to_hex())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct One(Vec<&'static str>);
    impl Fingerprint for One {
        const DOMAIN: &'static str = "test:one";
    }

    #[derive(Serialize)]
    struct Two(Vec<&'static str>);
    impl Fingerprint for Two {
        const DOMAIN: &'static str = "test:two";
    }

    #[test]
    fn different_values_never_look_equal() {
        let one = |parts: &[&'static str]| One(parts.to_vec()).fingerprint();
        // Values that were joined by a zero byte would be the same here.
        assert_ne!(one(&["a\0b"]), one(&["a", "b"]));
        assert_ne!(one(&["a", ""]), one(&["a"]));
        assert_ne!(one(&["a"]), Two(vec!["a"]).fingerprint());
    }

    #[test]
    fn empty_absent_and_unknown_are_three_things() {
        let text = |known: Known<&str>| serde_json::to_string(&known).unwrap();
        assert_eq!(text(Known::Value("")), r#"{"value":""}"#);
        assert_eq!(text(Known::Absent), r#""absent""#);
        assert_eq!(text(Known::Unknown), r#""unknown""#);
        assert_eq!(text(Known::Value("absent")), r#"{"value":"absent"}"#);
    }

    #[test]
    fn a_list_has_one_order_and_no_key_twice() {
        let sorted = |entries: &[(&'static str, u8)]| Sorted::new(entries.iter().copied());
        let (a, b) = (sorted(&[("a", 1), ("b", 2)]), sorted(&[("b", 2), ("a", 1)]));
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_string(&a.unwrap()).unwrap(),
            r#"[["a",1],["b",2]]"#
        );
        assert!(sorted(&[("a", 1), ("a", 1)]).is_err());
    }
}
