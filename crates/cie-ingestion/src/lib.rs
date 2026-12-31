#![forbid(unsafe_code)]

//! Phase 1: repository ingestion, revision snapshots and artifact blobs.
//!
//! `SourceConnector`, `BlobStore` and `RevisionStore` are owned here.
//! Concrete storage lives in persistence crates/adapters; no crate imports an adapter.

pub mod blob;
pub mod connector;
pub mod error;
pub mod git;
pub mod ids;
pub mod local_fs;
pub mod revision;
pub mod rules;

pub use blob::BlobStore;
pub use connector::{ChangeSet, SkippedFile, SourceConnector, SourceFile, SourceKind, SourceRef};
pub use error::{IngestionError, Result};
pub use git::GitConnector;
pub use ids::{RepositoryId, content_hash, manifest_hash, normalize_relative_path};
pub use local_fs::LocalFilesystemConnector;
pub use revision::{
    Acceptance, Accepted, FileEntry, Follows, ReferenceMove, RevisionFiles, RevisionStore,
    WorkspaceChange, accept_change, accept_state, read_folder,
};
pub use rules::{IngestRules, PathDecision, SkipReason};
