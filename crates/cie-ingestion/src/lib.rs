#![forbid(unsafe_code)]

//! Phase 1: repository ingestion, revision snapshots and artifact blobs.
//!
//! `SourceConnector` and the `BlobStore` trait are owned here. Concrete blob
//! stores live under `adapters/`; no crate in the workspace imports an adapter.

pub mod blob;
pub mod connector;
pub mod error;
pub mod git;
pub mod ids;
pub mod local_fs;
pub mod rules;
pub mod store;

pub use blob::{BlobStore, BlobWrite, hash_bytes, verify_hash};
pub use connector::{ChangeSet, SkippedFile, SourceConnector, SourceFile, SourceKind, SourceRef};
pub use error::{IngestionError, Result};
pub use git::GitConnector;
pub use ids::{RepositoryId, content_hash, manifest_hash, normalize_relative_path};
pub use local_fs::LocalFilesystemConnector;
pub use rules::{IngestRules, PathDecision, SkipReason};
pub use store::{IngestOutcome, Ingestor, ManifestChange, migrate};
