#![forbid(unsafe_code)]

//! Local-filesystem implementation of the `cie-ingestion` `BlobWriter` trait.
//! Content-addressed files are isolated by tenant and project.

use async_trait::async_trait;
use cie_core::TenantScope;
use cie_ingestion::{BlobWrite, BlobWriter, IngestionError, Result, verify_hash};
use std::path::PathBuf;

pub struct LocalBlobStore {
    root: PathBuf,
}

impl LocalBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path_for(&self, scope: &TenantScope, hash: &str) -> Result<PathBuf> {
        if !cie_ingestion::ids::is_valid_content_hash(hash) {
            return Err(IngestionError::blob(format!(
                "invalid content hash: {hash}"
            )));
        }
        Ok(self
            .root
            .join(scope.tenant_id.as_str())
            .join(scope.project_id.as_str())
            .join(hash))
    }

    pub async fn get(&self, scope: &TenantScope, content_hash: &str) -> Result<Option<Vec<u8>>> {
        let path = self.path_for(scope, content_hash)?;
        match tokio::fs::read(&path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}

#[async_trait]
impl BlobWriter for LocalBlobStore {
    async fn put(
        &self,
        scope: &TenantScope,
        content_hash: &str,
        bytes: &[u8],
    ) -> Result<BlobWrite> {
        verify_hash(content_hash, bytes)?;
        let path = self.path_for(scope, content_hash)?;
        if tokio::fs::metadata(&path).await.is_ok() {
            return Ok(BlobWrite { created: false });
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, bytes).await?;
        Ok(BlobWrite { created: true })
    }
}
