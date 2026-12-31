#![forbid(unsafe_code)]

//! Phase 1: repository ingestion, revision snapshots and artifact blobs.
//!
//! `SourceConnector`, `BlobStore` and `IngestionStore` are owned here.
//! Concrete storage lives in persistence crates/adapters; no crate imports an adapter.

pub mod blob;
pub mod connector;
pub mod error;
pub mod git;
pub mod ids;
pub mod local_fs;
pub mod revision;
pub mod rules;
pub mod store;

pub use blob::{BlobStore, BlobWrite, BlobWriter, hash_bytes, verify_hash};
pub use connector::{ChangeSet, SkippedFile, SourceConnector, SourceFile, SourceKind, SourceRef};
pub use error::{IngestionError, Result};
pub use git::GitConnector;
pub use ids::{RepositoryId, content_hash, manifest_hash, normalize_relative_path};
pub use local_fs::LocalFilesystemConnector;
pub use revision::{
    Acceptance, Accepted, FileEntry, ReferenceMove, RevisionFiles, RevisionStore, accept_state,
};
pub use rules::{IngestRules, PathDecision, SkipReason};
pub use store::{
    ChangeKind, CommitIngestion, IngestOutcome, IngestionContext, IngestionStore, Ingestor,
    ManifestChange, ManifestEntry, PreparedFile, build_delta,
};
