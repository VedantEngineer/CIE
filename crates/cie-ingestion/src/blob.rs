use crate::error::{IngestionError, Result};
use crate::ids::{content_hash, is_valid_content_hash};
use async_trait::async_trait;
use cie_core::TenantScope;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobWrite {
    /// False when the same bytes were already stored for this scope.
    pub created: bool,
}

/// The contents of files, by their hash.
#[async_trait]
pub trait BlobStore: Send {
    /// A content that is missing or has another hash is an error.
    async fn content(&mut self, content_hash: &str) -> Result<Vec<u8>>;
}

/// Content-addressed byte storage. Implementations live under `adapters/`.
#[async_trait]
pub trait BlobWriter: Send + Sync {
    async fn put(&self, scope: &TenantScope, content_hash: &str, bytes: &[u8])
    -> Result<BlobWrite>;
}

/// Shared validation so every implementation stores bytes under their hash.
pub fn verify_hash(content_hash: &str, bytes: &[u8]) -> Result<()> {
    if !is_valid_content_hash(content_hash) {
        return Err(IngestionError::blob(format!(
            "invalid content hash: {content_hash}"
        )));
    }
    let actual = crate::ids::content_hash(bytes);
    if actual != content_hash {
        return Err(IngestionError::blob(format!(
            "content hash mismatch: expected {content_hash}, got {actual}"
        )));
    }
    Ok(())
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    content_hash(bytes)
}
