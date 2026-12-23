use crate::blob::BlobStore;
use crate::connector::{ChangeSet, SourceKind};
use crate::error::Result;
use crate::ids::{artifact_id, content_hash, manifest_hash, revision_id};
use crate::rules::{IngestRules, SkipReason};
use async_trait::async_trait;
use cie_core::revision::ResolvedRevision;
use cie_core::{RevisionId, TenantScope};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Removed,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Removed => "removed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestChange {
    pub path: String,
    pub content_hash: String,
    pub artifact_id: String,
    pub change_kind: ChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub content_hash: String,
    pub artifact_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFile {
    pub path: String,
    pub content_hash: String,
    pub artifact_id: String,
    pub kind: String,
    pub size_bytes: u64,
    pub generated: bool,
    pub vendored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitIngestion {
    pub scope: TenantScope,
    pub repository_id: crate::ids::RepositoryId,
    pub repository_name: String,
    pub source_kind: SourceKind,
    pub reference: cie_core::RevisionRef,
    pub revision_id: RevisionId,
    pub manifest_hash: String,
    pub base_revision_id: Option<RevisionId>,
    pub prepared_files: Vec<PreparedFile>,
    pub manifest_delta: Vec<ManifestChange>,
    pub skipped: Vec<(String, SkipReason)>,
}

/// Context needed by `Ingestor` to compute a deterministic revision delta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestionContext {
    pub base_revision_id: Option<RevisionId>,
    pub base_manifest: BTreeMap<String, ManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
    pub revision: ResolvedRevision,
    pub created_revision: bool,
    pub new_blob_rows: u64,
    pub new_artifact_rows: u64,
    pub new_manifest_rows: u64,
    pub new_skip_rows: u64,
    pub skipped: Vec<(String, SkipReason)>,
}

impl IngestOutcome {
    /// Phase 1 exit criterion: a repeated ingest of the same source writes no rows.
    pub fn is_noop(&self) -> bool {
        !self.created_revision
            && self.new_blob_rows == 0
            && self.new_artifact_rows == 0
            && self.new_manifest_rows == 0
            && self.new_skip_rows == 0
    }
}

/// Persistence contract owned by ingestion; implemented by `cie-graph` (or another adapter).
#[async_trait]
pub trait IngestionStore: Send + Sync {
    async fn load_context(
        &self,
        scope: &TenantScope,
        repository_id: &crate::ids::RepositoryId,
    ) -> Result<IngestionContext>;

    /// Atomically persists blobs/artifacts/revision/manifest/skips for a prepared ingestion.
    /// Implementations must be idempotent: if the revision already exists, no new rows are written.
    async fn commit(&self, request: CommitIngestion) -> Result<IngestOutcome>;
}

/// Orchestrates ingestion: collect -> hash/prepare -> store via trait.
/// No SQL, no migrations; those belong to the persistence adapter.
pub struct Ingestor<S: IngestionStore> {
    store: Arc<S>,
    blobs: Arc<dyn BlobStore>,
    rules: IngestRules,
}

impl<S: IngestionStore> Ingestor<S> {
    pub fn new(store: Arc<S>, blobs: Arc<dyn BlobStore>) -> Self {
        Self {
            store,
            blobs,
            rules: IngestRules::default(),
        }
    }

    pub fn with_rules(store: Arc<S>, blobs: Arc<dyn BlobStore>, rules: IngestRules) -> Self {
        Self {
            store,
            blobs,
            rules,
        }
    }

    pub async fn ingest(
        &self,
        scope: &TenantScope,
        change_set: &ChangeSet,
    ) -> Result<IngestOutcome> {
        let mut skipped = Vec::new();
        let mut prepared = Vec::new();
        for file in &change_set.files {
            let decision = self.rules.decide_path(&file.path);
            if let Some(reason) = decision.skip {
                skipped.push((file.path.clone(), reason));
                continue;
            }
            if file.bytes.len() as u64 > self.rules.max_file_bytes {
                skipped.push((file.path.clone(), SkipReason::TooLarge));
                continue;
            }
            let hash = content_hash(&file.bytes);
            prepared.push((
                PreparedFile {
                    artifact_id: artifact_id(&scope.project_id, &file.path, &hash)
                        .as_str()
                        .to_owned(),
                    path: file.path.clone(),
                    content_hash: hash.clone(),
                    kind: artifact_kind_str(file.kind.clone()).to_owned(),
                    size_bytes: file.bytes.len() as u64,
                    generated: file.generated || decision.generated,
                    vendored: file.vendored || decision.vendored,
                },
                file.bytes.clone(),
            ));
        }
        for s in &change_set.skipped {
            skipped.push((s.path.clone(), s.reason));
        }
        prepared.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        skipped.sort_by(|a, b| a.0.cmp(&b.0));
        skipped.dedup_by(|a, b| a.0 == b.0);

        // Write blobs before committing metadata.
        for (file, bytes) in &prepared {
            self.blobs.put(scope, &file.content_hash, bytes).await?;
        }

        let IngestionContext {
            base_revision_id,
            base_manifest,
        } = self
            .store
            .load_context(scope, &change_set.repository_id)
            .await?;

        let current: BTreeMap<String, ManifestEntry> = prepared
            .iter()
            .map(|(file, _)| {
                (
                    file.path.clone(),
                    ManifestEntry {
                        content_hash: file.content_hash.clone(),
                        artifact_id: file.artifact_id.clone(),
                    },
                )
            })
            .collect();
        let full_manifest_hash = manifest_hash(
            &current
                .iter()
                .map(|(path, entry)| (path.as_str(), entry.content_hash.as_str()))
                .collect::<Vec<_>>(),
        );
        let rev_id = revision_id(
            &change_set.repository_id,
            &change_set.reference,
            full_manifest_hash,
        );
        let manifest_delta = build_delta(&base_manifest, &current);

        let commit = CommitIngestion {
            scope: scope.clone(),
            repository_id: change_set.repository_id.clone(),
            repository_name: change_set.repository_id.as_str().to_owned(),
            source_kind: change_set.source_kind,
            reference: change_set.reference.clone(),
            revision_id: rev_id,
            manifest_hash: full_manifest_hash.to_hex().to_string(),
            base_revision_id,
            prepared_files: prepared.into_iter().map(|(f, _)| f).collect(),
            manifest_delta,
            skipped,
        };
        self.store.commit(commit).await
    }
}

pub fn build_delta(
    base: &BTreeMap<String, ManifestEntry>,
    current: &BTreeMap<String, ManifestEntry>,
) -> Vec<ManifestChange> {
    let mut delta = Vec::new();
    for (path, entry) in current {
        let change_kind = match base.get(path) {
            None => ChangeKind::Added,
            Some(previous) if previous.content_hash == entry.content_hash => continue,
            Some(_) => ChangeKind::Modified,
        };
        delta.push(ManifestChange {
            path: path.clone(),
            content_hash: entry.content_hash.clone(),
            artifact_id: entry.artifact_id.clone(),
            change_kind,
        });
    }
    for (path, entry) in base {
        if !current.contains_key(path) {
            delta.push(ManifestChange {
                path: path.clone(),
                content_hash: entry.content_hash.clone(),
                artifact_id: entry.artifact_id.clone(),
                change_kind: ChangeKind::Removed,
            });
        }
    }
    delta
}

fn artifact_kind_str(kind: cie_core::ArtifactKind) -> &'static str {
    use cie_core::ArtifactKind as K;
    match kind {
        K::SourceFile => "source_file",
        K::Document => "document",
        K::Configuration => "configuration",
        K::ExternalRecord => "external_record",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::SkipReason;
    use cie_core::revision::ResolvedRevision;
    use cie_core::{ReadinessLevel, RevisionId, RevisionRef};

    fn entry(hash: &str) -> ManifestEntry {
        ManifestEntry {
            content_hash: hash.to_owned(),
            artifact_id: format!("artifact-{hash}"),
        }
    }

    #[test]
    fn delta_excludes_unchanged_entries() {
        let mut base = BTreeMap::new();
        base.insert("same.rs".to_owned(), entry("a"));
        base.insert("changed.rs".to_owned(), entry("b"));
        base.insert("gone.rs".to_owned(), entry("c"));
        let mut current = BTreeMap::new();
        current.insert("same.rs".to_owned(), entry("a"));
        current.insert("changed.rs".to_owned(), entry("d"));
        current.insert("new.rs".to_owned(), entry("e"));

        let delta = build_delta(&base, &current);
        assert_eq!(delta.len(), 3);
        assert!(
            delta
                .iter()
                .any(|d| d.path == "changed.rs" && d.change_kind == ChangeKind::Modified)
        );
        assert!(
            delta
                .iter()
                .any(|d| d.path == "new.rs" && d.change_kind == ChangeKind::Added)
        );
        assert!(
            delta
                .iter()
                .any(|d| d.path == "gone.rs" && d.change_kind == ChangeKind::Removed)
        );
    }

    #[test]
    fn noop_requires_every_created_counter_to_be_zero() {
        let mut outcome = IngestOutcome {
            revision: ResolvedRevision {
                reference: RevisionRef::Workspace { id: "w".into() },
                revision_id: RevisionId::from_hash(blake3::hash(b"r")),
                readiness: ReadinessLevel::Pending,
            },
            created_revision: false,
            new_blob_rows: 0,
            new_artifact_rows: 0,
            new_manifest_rows: 0,
            new_skip_rows: 0,
            skipped: vec![("secret".into(), SkipReason::SecretPath)],
        };
        assert!(outcome.is_noop());
        outcome.new_skip_rows = 1;
        assert!(!outcome.is_noop());
    }
}
