#![forbid(unsafe_code)]

//! Cuts files into chunks, and scores them by words and by vectors (ADR 0020).

mod chunk;
mod embedding;
mod memory;
mod rank;
mod store;
mod words;

pub use chunk::{CHUNKER_VERSION, Chunk, MAX_CHUNK_BYTES, SourceFile, chunk_file};
pub use embedding::{
    Embedding, EmbeddingProvider, HashingEmbedding, SpaceId, VECTOR_NUMBER, checked, embed_missing,
};
pub use memory::{MemorySearch, MemoryVectorStore};
pub use rank::{best_first, score_words, similarity};
pub use store::{
    ChunkStore, RevisionChunk, SpaceStatus, VectorSearch, VectorStore, vectors_missing,
};
pub use words::{SPLITTER_NUMBER, Words, terms, words_of_question, words_of_text};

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

pub type Result<T> = std::result::Result<T, IndexingError>;
