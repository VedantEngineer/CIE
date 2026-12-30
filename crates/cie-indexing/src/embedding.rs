//! Dense vectors of text.

use crate::Result;
use crate::sparse::terms;
use async_trait::async_trait;

/// Identifies a model and its settings; vectors of different spaces are never compared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpaceId(pub String);

impl SpaceId {
    /// The space of an index with this model, or with none.
    pub fn of(embedder: Option<&dyn EmbeddingProvider>) -> Self {
        embedder.map_or_else(|| Self("no-model".into()), EmbeddingProvider::space)
    }
}

/// An implementation that sends text to a hosted service must be enabled for each
/// tenant; none is by default.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Name and version of the model.
    fn model(&self) -> &str;

    fn dimension(&self) -> usize;

    fn space(&self) -> SpaceId {
        SpaceId(format!("{}:{}", self.model(), self.dimension()))
    }

    /// One vector of length 1 for each text, in order.
    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;

    /// Some models encode a question differently from a text.
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>>;
}

/// Deterministic stand-in for tests. It only counts words, so it knows nothing about
/// meaning and says nothing about how well dense retrieval works.
pub struct HashingEmbedding;

const DIMENSION: usize = 256;

fn embed(text: &str) -> Vec<f32> {
    let mut vector = vec![0.0f32; DIMENSION];
    for term in terms(text) {
        let hash = blake3::hash(term.as_bytes());
        let bytes = hash.as_bytes();
        let sign = if bytes[1] & 1 == 0 { 1.0 } else { -1.0 };
        vector[bytes[0] as usize] += sign;
    }
    let length = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if length > 0.0 {
        vector.iter_mut().for_each(|v| *v /= length);
    }
    vector
}

#[async_trait]
impl EmbeddingProvider for HashingEmbedding {
    fn model(&self) -> &str {
        "test-hashing-1"
    }

    fn dimension(&self) -> usize {
        DIMENSION
    }

    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|text| embed(text)).collect())
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        Ok(embed(text))
    }
}
