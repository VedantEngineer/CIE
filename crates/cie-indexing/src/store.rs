//! What search needs from a storage. Reading is about one revision, which the storage fixed
//! before the question began.

use crate::embedding::{Embedding, SpaceId};
use crate::words::Words;
use crate::{IndexingError, Result};
use async_trait::async_trait;
use cie_core::{ArtifactId, ChunkId, EntityKey, TenantScope};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionChunk {
    pub id: ChunkId,
    pub artifact_id: ArtifactId,
    pub entity: EntityKey,
    /// Hash of its text.
    pub text: String,
    pub start_byte: u32,
    pub end_byte: u32,
}

/// A model of a project. The change to it is complete when both counts are equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceStatus {
    pub space: SpaceId,
    pub model: String,
    pub dimension: usize,
    /// Answers questions.
    pub active: bool,
    pub embedded_revisions: u64,
    pub searchable_revisions: u64,
    /// Chunks that the model did not read to their end.
    pub truncated_chunks: u64,
}

/// Chunks of generated and vendored files are never found. A chunk whose file stands at two
/// paths is found at both.
#[async_trait]
pub trait ChunkStore: Send {
    /// At most `limit` chunks with words of the question, best first.
    async fn with_words(&mut self, question: &Words, limit: usize) -> Result<Vec<RevisionChunk>>;
}

#[async_trait]
pub trait VectorSearch: Send {
    /// At most `limit` chunks whose texts are nearest to the question in this space, best
    /// first. An error if a text of the revision has no vector there.
    async fn nearest(
        &mut self,
        space: &SpaceId,
        question: &[f32],
        limit: usize,
    ) -> Result<Vec<RevisionChunk>>;
}

/// Vectors belong to texts, so all revisions with the same text share them.
#[async_trait]
pub trait VectorStore: Send + Sync {
    /// Those of the texts, given by their hashes, that have no vector in this space.
    async fn missing(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        texts: &[&str],
    ) -> Result<Vec<String>>;

    /// Stores all of them or none.
    async fn store(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        vectors: &[(&str, Embedding)],
    ) -> Result<()>;
}

/// The error of `VectorSearch` for texts without a vector.
pub fn vectors_missing(space: &SpaceId, count: usize) -> IndexingError {
    let space = &space.0;
    IndexingError::Vectors(format!("{count} texts have no vector of model {space}"))
}
