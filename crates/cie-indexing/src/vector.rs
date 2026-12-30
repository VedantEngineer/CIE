//! What CIE needs from a vector database.

use crate::Result;
use crate::embedding::SpaceId;
use crate::sparse::SparseVector;
use async_trait::async_trait;
use cie_core::{ChunkId, TenantScope};

#[derive(Debug, Clone, PartialEq)]
pub struct ChunkPoint {
    pub id: ChunkId,
    /// Empty in the space of the words.
    pub dense: Vec<f32>,
    /// Empty in the space of a model.
    pub sparse: SparseVector,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueryVector {
    /// Scored by cosine similarity.
    Dense(Vec<f32>),
    /// Scored by the sum of weights times the rarity of each term in the project.
    Sparse(SparseVector),
}

#[derive(Debug, Clone, PartialEq)]
pub struct VectorQuery {
    pub vector: QueryVector,
    /// Only chunks of the revision that this head points to.
    pub head: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScoredChunk {
    pub id: ChunkId,
    pub score: f32,
}

/// Points belong to one tenant, project and embedding space, and no call crosses these.
/// Points are shared by all revisions that contain the chunk.
#[async_trait]
pub trait VectorStore: Send + Sync {
    /// Those of `ids` that are not stored yet.
    async fn missing(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        ids: &[ChunkId],
    ) -> Result<Vec<ChunkId>>;

    async fn upsert(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        points: Vec<ChunkPoint>,
    ) -> Result<()>;

    /// Points `head`, such as a branch, to exactly these chunks.
    async fn set_head(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        head: &str,
        ids: &[ChunkId],
    ) -> Result<()>;

    async fn delete(&self, scope: &TenantScope, space: &SpaceId, ids: &[ChunkId]) -> Result<()>;

    /// Best first; equal scores are ordered by identifier. Leaves out chunks that have
    /// nothing in common with the query.
    async fn search(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        query: &VectorQuery,
    ) -> Result<Vec<ScoredChunk>>;
}
