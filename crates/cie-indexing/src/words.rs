//! Words of a text and their weights. An identifier counts as a whole and by its words, so
//! `max_open` is found by "max open" and the reverse.

use std::collections::BTreeMap;

/// Raise it when a text would give other words or weights.
pub const SPLITTER_NUMBER: &str = "1";

/// Each different word with its weight, sorted by word.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Words(pub Vec<(String, f32)>);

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

fn counts(text: &str) -> BTreeMap<String, f32> {
    let mut counts = BTreeMap::new();
    for term in terms(text) {
        *counts.entry(term).or_insert(0.0) += 1.0;
    }
    counts
}

/// BM25 weights without the rarity of a word, which depends on the revision (see `rank`).
pub fn words_of_text(text: &str) -> Words {
    const K1: f32 = 1.2;
    const B: f32 = 0.75;
    /// Typical number of words in a chunk. A measured mean would change all weights.
    const LENGTH: f32 = 150.0;
    let counts = counts(text);
    let length: f32 = counts.values().sum();
    let norm = K1 * (1.0 - B + B * length / LENGTH);
    let weight = |count: f32| count * (K1 + 1.0) / (count + norm);
    Words(counts.into_iter().map(|(w, n)| (w, weight(n))).collect())
}

pub fn words_of_question(text: &str) -> Words {
    Words(counts(text).into_iter().collect())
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
        let weight = |text: &str| words_of_text(text).0[0].1;
        assert!(weight("a a") > weight("a"));
        assert!(weight("a a") < 2.0 * weight("a"));
    }
}
