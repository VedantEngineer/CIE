#![forbid(unsafe_code)]

//! Answers queries by combining text search, names and the graph (ADR 0020).

mod query;
mod rank;
mod snapshot;

pub use query::{
    ContextRequest, Lookup, NeighborhoodRequest, Retriever, SearchSources, SubjectRequest,
};
pub use snapshot::{Needed, Snapshot, Snapshots};

use cie_core::{EntityKey, Stage, StageState};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RetrievalError {
    #[error(transparent)]
    Graph(#[from] cie_graph::GraphError),
    #[error(transparent)]
    Index(#[from] cie_indexing::IndexingError),
    #[error(transparent)]
    Content(#[from] cie_ingestion::IngestionError),
    #[error("unknown revision {0}")]
    UnknownRevision(String),
    #[error("nothing is known to run at {0}")]
    NotDeployed(String),
    #[error("commit {commit}, which runs at {reference}, is not indexed")]
    NotIndexed { reference: String, commit: String },
    #[error("{reference} is not ready yet: the {} stage {state}", stage.as_str())]
    NotReady {
        reference: String,
        stage: Stage,
        state: StageState,
    },
    /// Neither the revision that answered nor a newer one has it.
    #[error("unknown entity {0}")]
    UnknownEntity(EntityKey),
    #[error("storage error: {0}")]
    Storage(String),
}

pub type Result<T> = std::result::Result<T, RetrievalError>;
