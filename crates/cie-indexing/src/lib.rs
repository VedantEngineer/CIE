#![forbid(unsafe_code)]

//! Cuts files into chunks, turns chunks into vectors and stores both (ADR 0020).

mod chunk;
mod embedding;
mod memory;
mod sparse;
mod store;
mod vector;

pub use chunk::{CHUNKER_VERSION, Chunk, MAX_CHUNK_BYTES, SourceFile, chunk_file};
pub use embedding::{Embedding, EmbeddingProvider, HashingEmbedding, SpaceId, checked};
pub use memory::MemoryVectorStore;
pub use sparse::{SparseVector, sparse_document, sparse_query, terms};
pub use store::{
    EmbeddingOutcome, IndexReport, PostgresChunkStore, RevisionChunk, RevisionSpace, SpaceStatus,
    index_chunks,
};
pub use vector::{ChunkPoint, QueryVector, ScoredChunk, VectorQuery, VectorStore};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum IndexingError {
    #[error("chunk storage error: {0}")]
    Storage(String),
    #[error("vector store error: {0}")]
    Vectors(String),
    #[error("embedding error: {0}")]
    Embedding(String),
}

impl From<sqlx::Error> for IndexingError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, IndexingError>;
