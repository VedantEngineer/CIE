//! Scores of chunks, computed the same way whatever storage holds them.

use crate::words::Words;
use std::collections::BTreeMap;

/// Scores by words: for each word of the question its weight in the chunk times its rarity.
/// `uses` says which word of the question, by its position, stands in which chunk with which
/// weight. `total` counts the chunks of the revision; a chunk counts once, even if its file
/// stands at two paths.
pub fn score_words<C: Ord + Copy>(
    question: &Words,
    total: usize,
    uses: &[(usize, C, f32)],
) -> BTreeMap<C, f32> {
    let mut by_word: Vec<BTreeMap<C, f32>> = vec![BTreeMap::new(); question.0.len()];
    for (word, chunk, weight) in uses {
        by_word[*word].insert(*chunk, *weight);
    }
    let mut scores = BTreeMap::new();
    for ((_, count), uses) in question.0.iter().zip(&by_word) {
        let (total, with) = (total as f32, uses.len() as f32);
        let rarity = count * (1.0 + (total - with + 0.5) / (with + 0.5)).ln();
        for (chunk, weight) in uses {
            *scores.entry(*chunk).or_insert(0.0) += weight * rarity;
        }
    }
    scores
}

/// Cosine similarity of two vectors of length 1.
pub fn similarity(question: &[f32], text: impl Iterator<Item = f32>) -> f32 {
    question.iter().zip(text).map(|(a, b)| a * b).sum()
}

/// Best first; equal scores are ordered by chunk. Leaves out chunks that have nothing in
/// common with the question.
pub fn best_first<C: Ord>(scores: impl IntoIterator<Item = (C, f32)>) -> Vec<C> {
    let mut out: Vec<_> = scores.into_iter().filter(|(_, s)| *s > 0.0).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.into_iter().map(|(chunk, _)| chunk).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::words_of_question;

    #[test]
    fn rare_words_count_more_and_a_chunk_counts_once() {
        let question = words_of_question("open the gate");
        // gate, open, the
        let uses = [
            (0, 'a', 1.0),
            (0, 'a', 1.0),
            (2, 'b', 1.0),
            (2, 'c', 1.0),
            (2, 'd', 1.0),
        ];
        let scores = score_words(&question, 4, &uses);
        assert!((scores[&'a'] - (1.0f32 + 3.5 / 1.5).ln()).abs() < 1e-6);
        assert_eq!(scores[&'b'], scores[&'c']);
        assert_eq!(best_first(scores), ['a', 'b', 'c', 'd']);
        assert_eq!(best_first([(1, 0.0), (2, -1.0)]), [0; 0]);
    }
}
