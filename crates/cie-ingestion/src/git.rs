use crate::connector::{ChangeSet, SkippedFile, SourceConnector, SourceFile, SourceRef};
use crate::error::{IngestionError, Result};
use crate::ids::{RepositoryId, normalize_relative_path};
use crate::rules::IngestRules;
use async_trait::async_trait;
use cie_core::{ProducerRef, RevisionRef, TenantScope};

/// Reads an immutable tree from a local Git repository using `gix`.
pub struct GitConnector {
    rules: IngestRules,
}

impl Default for GitConnector {
    fn default() -> Self {
        Self::new(IngestRules::default())
    }
}

impl GitConnector {
    pub fn new(rules: IngestRules) -> Self {
        Self { rules }
    }
}

#[async_trait]
impl SourceConnector for GitConnector {
    fn id(&self) -> ProducerRef {
        ProducerRef::new("cie-ingestion-git", env!("CARGO_PKG_VERSION"))
    }

    async fn collect(&self, scope: &TenantScope, source: &SourceRef) -> Result<ChangeSet> {
        let SourceRef::Git { name, path, rev } = source else {
            return Err(IngestionError::invalid_source(
                "GitConnector requires SourceRef::Git",
            ));
        };
        let repository_id = RepositoryId::new(scope, name)?;
        let repo = gix::open(path).map_err(IngestionError::git)?;
        let object_id = repo
            .rev_parse_single(rev.as_str())
            .map_err(IngestionError::git)?;
        let sha = object_id.detach().to_hex().to_string();
        let commit = object_id
            .object()
            .map_err(IngestionError::git)?
            .peel_to_commit()
            .map_err(IngestionError::git)?;
        let tree = commit.tree().map_err(IngestionError::git)?;
        let entries = tree
            .traverse()
            .breadthfirst
            .files()
            .map_err(IngestionError::git)?;

        let mut files = Vec::new();
        let mut skipped = Vec::new();
        for entry in entries {
            if !entry.mode.is_blob() {
                continue;
            }
            let raw_path = String::from_utf8(entry.filepath.to_vec())
                .map_err(|_| IngestionError::invalid_source("git path is not valid UTF-8"))?;
            let path = normalize_relative_path(std::path::Path::new(&raw_path))?;
            let decision = self.rules.decide_path(&path);
            if let Some(reason) = decision.skip {
                skipped.push(SkippedFile { path, reason });
                continue;
            }
            let blob = repo.find_blob(entry.oid).map_err(IngestionError::git)?;
            if blob.data.len() as u64 > self.rules.max_file_bytes {
                skipped.push(SkippedFile {
                    path,
                    reason: crate::rules::SkipReason::TooLarge,
                });
                continue;
            }
            files.push(SourceFile {
                path,
                bytes: blob.data.clone(),
                kind: decision.kind,
                language: decision.language,
                generated: decision.generated,
                vendored: decision.vendored,
            });
        }

        Ok(ChangeSet::new(
            repository_id,
            name,
            crate::connector::SourceKind::Git,
            RevisionRef::Git { sha },
            files,
            skipped,
        ))
    }
}
