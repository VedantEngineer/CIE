//! What questions need from a storage.

use crate::Result;
use async_trait::async_trait;
use cie_core::{ReadinessLevel, RevisionId, RevisionRef, TenantScope};
use cie_graph::{GraphLevels, GraphNames};
use cie_indexing::{ChunkStore, SpaceId, VectorSearch};
use cie_ingestion::BlobStore;

/// One revision as it was when the question began. Everything in an answer comes from it.
pub trait Snapshot: GraphLevels + GraphNames + ChunkStore + VectorSearch + BlobStore {
    fn revision(&self) -> &RevisionId;

    /// The last stage up to which all are finished. Without an active model the vector stage
    /// has nothing to do.
    fn readiness(&self) -> ReadinessLevel;
}

/// The stages a question needs besides the syntax stage, which every question needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needed {
    pub semantic: bool,
    /// The vectors of this model.
    pub vectors: Option<SpaceId>,
}

#[async_trait]
pub trait Snapshots: Send + Sync {
    /// The model that answers questions of the project.
    async fn active_model(&self, scope: &TenantScope) -> Result<Option<SpaceId>>;

    /// The newest revision of the reference that has all needed stages.
    async fn open(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
        needed: &Needed,
    ) -> Result<Box<dyn Snapshot>>;
}
