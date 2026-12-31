//! Dense vectors of text.

use crate::store::VectorStore;
use crate::words::terms;
use crate::{IndexingError, Result};
use async_trait::async_trait;
use cie_core::TenantScope;
use std::collections::BTreeMap;

/// Texts sent to the model at once.
const TEXTS_PER_CALL: usize = 64;

/// Raise it when the same answer of a model would be stored as another vector, by `checked` or
/// by a store. All vectors are then made again, in another space.
pub const VECTOR_NUMBER: &str = "1";

/// Identifies a model and its settings; vectors of different spaces are never compared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpaceId(pub String);

impl SpaceId {
    /// `number` is the `VECTOR_NUMBER`. The first vectors were stored without one.
    fn of(model: &str, dimension: usize, number: &str) -> Self {
        match number {
            "1" => Self(format!("{model}:{dimension}")),
            number => Self(format!("{model}:{dimension}:vectors={number}")),
        }
    }
}

/// One text as a model sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedding {
    /// `dimension()` finite values, not all zero. The length does not matter, because
    /// `checked` brings every vector to length 1.
    pub vector: Vec<f32>,
    /// The model did not read the text to its end.
    pub truncated: bool,
}

/// Nothing from a model is used before it went through this. Gives the vectors length 1,
/// and refuses all of them if one has the wrong size, a value that is not a finite
/// number, or no direction.
pub fn checked(
    mut embeddings: Vec<Embedding>,
    count: usize,
    dimension: usize,
) -> Result<Vec<Embedding>> {
    let failed = |message: String| Err(IndexingError::Embedding(message));
    if embeddings.len() != count {
        let got = embeddings.len();
        return failed(format!(
            "the model returned {got} vectors for {count} texts"
        ));
    }
    for (at, Embedding { vector, .. }) in embeddings.iter_mut().enumerate() {
        if vector.len() != dimension {
            let size = vector.len();
            return failed(format!("vector {at} has {size} values, not {dimension}"));
        }
        if !vector.iter().all(|value| value.is_finite()) {
            return failed(format!(
                "vector {at} has a value that is not a finite number"
            ));
        }
        let squares = vector.iter().map(|value| f64::from(*value).powi(2));
        let length = squares.sum::<f64>().sqrt();
        if length == 0.0 {
            return failed(format!("vector {at} is zero and has no direction"));
        }
        for value in vector {
            *value = (f64::from(*value) / length) as f32;
        }
    }
    Ok(embeddings)
}

/// An implementation that sends text to a hosted service must be enabled for each
/// tenant; none is by default.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Names the model and everything that changes its vectors: weights, tokenizer, how a
    /// text becomes one vector, prefixes, where a text is cut off, normalisation and
    /// numerical precision. Two providers with the same name must give the same vectors.
    fn model(&self) -> &str;

    fn dimension(&self) -> usize;

    fn space(&self) -> SpaceId {
        SpaceId::of(self.model(), self.dimension(), VECTOR_NUMBER)
    }

    /// Exactly one embedding for each text, in the same order. The memory for computing
    /// must be bounded for the whole process, however many texts and callers there are.
    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Embedding>>;

    /// Some models encode a question differently from a text.
    async fn embed_query(&self, text: &str) -> Result<Embedding>;
}

/// Gives every text a vector that has none yet. Texts are given by their hash. Counts in
/// `embedded` what is stored, also when it fails later; the next run goes on from there.
pub async fn embed_missing(
    vectors: &dyn VectorStore,
    embedder: &dyn EmbeddingProvider,
    scope: &TenantScope,
    texts: &BTreeMap<String, String>,
    embedded: &mut usize,
) -> Result<()> {
    let space = embedder.space();
    let hashes: Vec<&str> = texts.keys().map(String::as_str).collect();
    let missing = vectors.missing(scope, &space, &hashes).await?;
    for part in missing.chunks(TEXTS_PER_CALL) {
        let part = part
            .iter()
            .map(|hash| (hash.as_str(), texts[hash].as_str()));
        let (hashes, texts): (Vec<&str>, Vec<&str>) = part.unzip();
        let found = embedder.embed_documents(&texts).await?;
        let found = checked(found, texts.len(), embedder.dimension())?;
        let new: Vec<_> = hashes.into_iter().zip(found).collect();
        vectors.store(scope, &space, &new).await?;
        *embedded += new.len();
    }
    Ok(())
}

/// Deterministic stand-in for tests. It only counts words, so it knows nothing about
/// meaning and says nothing about how well dense retrieval works.
pub struct HashingEmbedding;

const DIMENSION: usize = 256;

fn embed(text: &str) -> Embedding {
    let mut vector = vec![0.0f32; DIMENSION];
    for term in terms(text) {
        let hash = blake3::hash(term.as_bytes());
        let bytes = hash.as_bytes();
        let sign = if bytes[1] & 1 == 0 { 1.0 } else { -1.0 };
        vector[bytes[0] as usize] += sign;
    }
    if vector.iter().all(|value| *value == 0.0) {
        vector[0] = 1.0;
    }
    Embedding {
        vector,
        truncated: false,
    }
}

#[async_trait]
impl EmbeddingProvider for HashingEmbedding {
    fn model(&self) -> &str {
        "test-hashing-1"
    }

    fn dimension(&self) -> usize {
        DIMENSION
    }

    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Embedding>> {
        Ok(texts.iter().map(|text| embed(text)).collect())
    }

    async fn embed_query(&self, text: &str) -> Result<Embedding> {
        Ok(embed(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(vectors: &[&[f32]], count: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
        let embeddings = vectors.iter().map(|vector| Embedding {
            vector: vector.to_vec(),
            truncated: false,
        });
        let checked = checked(embeddings.collect(), count, 2);
        let vectors = checked.map(|all| all.into_iter().map(|e| e.vector).collect());
        vectors.map_err(|error| error.to_string())
    }

    #[test]
    fn vectors_prepared_differently_are_another_space() {
        assert_eq!(SpaceId::of("m", 2, "1").0, "m:2");
        assert_eq!(SpaceId::of("m", 2, "2").0, "m:2:vectors=2");
    }

    #[test]
    fn only_vectors_with_a_direction_are_used() {
        assert_eq!(check(&[&[3.0, 4.0]], 1), Ok(vec![vec![0.6, 0.8]]));
        let huge = check(&[&[f32::MAX, 0.0]], 1);
        assert_eq!(huge, Ok(vec![vec![1.0, 0.0]]));
        let tiny = check(&[&[0.0, f32::MIN_POSITIVE / 4.0]], 1);
        assert_eq!(tiny, Ok(vec![vec![0.0, 1.0]]));
        for (vectors, count, expected) in [
            (vec![&[1.0, 0.0][..]], 2, "1 vectors for 2 texts"),
            (vec![&[1.0][..]], 1, "has 1 values, not 2"),
            (vec![&[1.0, f32::NAN][..]], 1, "not a finite number"),
            (
                vec![&[f32::NEG_INFINITY, 1.0][..]],
                1,
                "not a finite number",
            ),
            (
                vec![&[1.0, 0.0][..], &[0.0, -0.0][..]],
                2,
                "vector 1 is zero",
            ),
        ] {
            let error = check(&vectors, count).expect_err(expected);
            assert!(error.contains(expected), "{error}");
        }
    }
}
