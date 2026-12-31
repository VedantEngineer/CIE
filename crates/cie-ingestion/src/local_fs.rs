use crate::connector::{ChangeSet, SkippedFile, SourceConnector, SourceFile, SourceRef};
use crate::error::{IngestionError, Result};
use crate::ids::{RepositoryId, normalize_relative_path};
use crate::rules::{IngestRules, SkipReason};
use async_trait::async_trait;
use cie_core::{ProducerRef, RevisionRef, TenantScope};

/// Reads a mutable local tree as a workspace overlay revision.
pub struct LocalFilesystemConnector {
    rules: IngestRules,
}

impl Default for LocalFilesystemConnector {
    fn default() -> Self {
        Self::new(IngestRules::default())
    }
}

impl LocalFilesystemConnector {
    pub fn new(rules: IngestRules) -> Self {
        Self { rules }
    }
}

#[async_trait]
impl SourceConnector for LocalFilesystemConnector {
    fn id(&self) -> ProducerRef {
        ProducerRef::new("cie-ingestion-local-fs", env!("CARGO_PKG_VERSION"))
    }

    async fn collect(&self, scope: &TenantScope, source: &SourceRef) -> Result<ChangeSet> {
        let SourceRef::LocalFilesystem {
            name,
            root,
            workspace_id,
        } = source
        else {
            return Err(IngestionError::invalid_source(
                "LocalFilesystemConnector requires SourceRef::LocalFilesystem",
            ));
        };
        if workspace_id.trim().is_empty() {
            return Err(IngestionError::invalid_source("workspace id is empty"));
        }
        let repository_id = RepositoryId::new(scope, name)?;
        let mut files = Vec::new();
        let mut skipped = Vec::new();

        for entry in walkdir::WalkDir::new(root).follow_links(false) {
            let entry = entry.map_err(IngestionError::invalid_source)?;
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(root)
                .map_err(IngestionError::invalid_source)?;
            let path = normalize_relative_path(relative)?;
            let decision = self.rules.decide_path(&path);
            if let Some(reason) = decision.skip {
                skipped.push(SkippedFile { path, reason });
                continue;
            }
            let metadata = tokio::fs::metadata(entry.path()).await?;
            if metadata.len() > self.rules.max_file_bytes {
                skipped.push(SkippedFile {
                    path,
                    reason: SkipReason::TooLarge,
                });
                continue;
            }
            let bytes = tokio::fs::read(entry.path()).await?;
            files.push(SourceFile {
                path,
                bytes,
                kind: decision.kind,
                language: decision.language,
                generated: decision.generated,
                vendored: decision.vendored,
            });
        }

        Ok(ChangeSet::new(
            repository_id,
            name,
            crate::connector::SourceKind::LocalFilesystem,
            RevisionRef::Workspace {
                id: workspace_id.clone(),
            },
            files,
            skipped,
        ))
    }
}
