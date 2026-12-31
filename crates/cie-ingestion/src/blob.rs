use crate::error::Result;
use async_trait::async_trait;

/// The contents of files, by their hash.
#[async_trait]
pub trait BlobStore: Send {
    /// A content that is missing or has another hash is an error.
    async fn content(&mut self, content_hash: &str) -> Result<Vec<u8>>;
}
