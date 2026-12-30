//! Keyword vectors. An identifier counts as a whole and by its words, so `max_open`
//! is found by "max open" and the reverse.

use std::collections::BTreeMap;

/// Sorted by term.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SparseVector(pub Vec<(u32, f32)>);

/// Lower-case words of `text`, repeated as often as they occur.
pub fn terms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    for word in text.split(|c: char| !is_word(c)) {
        let word = word.trim_matches('_');
        if word.is_empty() {
            continue;
        }
        let before = out.len();
        for part in word.split('_').filter(|part| !part.is_empty()) {
            // `HTTPServer2` is `http` and `server2`.
            let chars: Vec<(usize, char)> = part.char_indices().collect();
            let mut start = 0;
            for i in 1..chars.len() {
                let (previous, current) = (chars[i - 1].1, chars[i].1);
                let next_is_lower = chars.get(i + 1).is_some_and(|(_, c)| c.is_lowercase());
                if current.is_uppercase() && (!previous.is_uppercase() || next_is_lower) {
                    out.push(part[start..chars[i].0].to_lowercase());
                    start = chars[i].0;
                }
            }
            out.push(part[start..].to_lowercase());
        }
        if out.len() - before > 1 {
            out.push(word.to_lowercase());
        }
    }
    out
}

fn counts(text: &str) -> BTreeMap<u32, f32> {
    let mut counts = BTreeMap::new();
    for term in terms(text) {
        let hash = blake3::hash(term.as_bytes());
        let bytes = hash.as_bytes();
        let id = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        *counts.entry(id).or_insert(0.0) += 1.0;
    }
    counts
}

/// BM25 term weights without the rarity of a term, which the vector store applies
/// because it changes as chunks are added.
pub fn sparse_document(text: &str) -> SparseVector {
    const K1: f32 = 1.2;
    const B: f32 = 0.75;
    /// Typical number of terms in a chunk. A measured mean would change all vectors.
    const LENGTH: f32 = 150.0;
    let counts = counts(text);
    let length: f32 = counts.values().sum();
    let norm = K1 * (1.0 - B + B * length / LENGTH);
    let weight = |count: f32| count * (K1 + 1.0) / (count + norm);
    SparseVector(counts.into_iter().map(|(id, n)| (id, weight(n))).collect())
}

pub fn sparse_query(text: &str) -> SparseVector {
    SparseVector(counts(text).into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_give_their_words_and_themselves() {
        for (text, expected) in [
            ("max_open", "max open max_open"),
            ("WalkDir::new()", "walk dir walkdir new"),
            ("HTTPServer2 x", "http server2 httpserver2 x"),
            ("__a__ É_éB", "a é é b é_éb"),
            ("- +", ""),
        ] {
            assert_eq!(terms(text).join(" "), expected, "{text}");
        }
    }

    #[test]
    fn repeating_a_word_helps_less_each_time() {
        let weight = |text: &str| sparse_document(text).0[0].1;
        assert!(weight("a a") > weight("a"));
        assert!(weight("a a") < 2.0 * weight("a"));
    }
}
