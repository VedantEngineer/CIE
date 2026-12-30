#![forbid(unsafe_code)]

//! Answers queries by combining text search, names and the graph (ADR 0020).

mod query;
mod rank;

pub use query::{
    ContextRequest, NeighborhoodRequest, Retriever, RevisionFilter, SearchSources, SubjectRequest,
};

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
    /// The revision has no chunks yet, or the vectors come from another model.
    #[error("revision {0} is not ready for search")]
    NotIndexed(String),
}

pub type Result<T> = std::result::Result<T, RetrievalError>;
