use crate::error::Result;
use crate::ids::RepositoryId;
use crate::rules::SkipReason;
use async_trait::async_trait;
use cie_core::{ArtifactKind, Language, ProducerRef, RevisionRef, TenantScope};
use std::path::PathBuf;

/// A source that can yield a deterministic, ordered set of raw artifacts.
#[async_trait]
pub trait SourceConnector: Send + Sync {
    fn id(&self) -> ProducerRef;

    async fn collect(&self, scope: &TenantScope, source: &SourceRef) -> Result<ChangeSet>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRef {
    Git {
        name: String,
        path: PathBuf,
        rev: String,
    },
    LocalFilesystem {
        name: String,
        root: PathBuf,
        workspace_id: String,
    },
}

impl SourceRef {
    pub fn name(&self) -> &str {
        match self {
            Self::Git { name, .. } | Self::LocalFilesystem { name, .. } => name,
        }
    }

    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Git { .. } => SourceKind::Git,
            Self::LocalFilesystem { .. } => SourceKind::LocalFilesystem,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Git,
    LocalFilesystem,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::LocalFilesystem => "local_filesystem",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: String,
    pub bytes: Vec<u8>,
    pub kind: ArtifactKind,
    pub language: Option<Language>,
    pub generated: bool,
    pub vendored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    pub repository_id: RepositoryId,
    pub repository_name: String,
    pub source_kind: SourceKind,
    pub reference: RevisionRef,
    pub files: Vec<SourceFile>,
    pub skipped: Vec<SkippedFile>,
}

impl ChangeSet {
    pub fn new(
        repository_id: RepositoryId,
        repository_name: impl Into<String>,
        source_kind: SourceKind,
        reference: RevisionRef,
        mut files: Vec<SourceFile>,
        mut skipped: Vec<SkippedFile>,
    ) -> Self {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        skipped.sort_by(|a, b| a.path.cmp(&b.path));
        Self {
            repository_id,
            repository_name: repository_name.into(),
            source_kind,
            reference,
            files,
            skipped,
        }
    }
}
