#![forbid(unsafe_code)]

//! Language adapters: parse artifacts into deterministic `ExtractionBatch` values.
//! Tree-sitter and the Rust grammar stay inside this crate; no adapter writes storage.

use cie_core::syntax::SyntaxFacts;
use cie_core::{
    ArtifactId, EvidenceGrade, ExtractionBatch, Gap, GapReason, Language, ProducerRef, RevisionId,
    TenantScope,
};
use std::collections::BTreeMap;
use thiserror::Error;

pub mod cargo_manifest;
pub mod conformance;
pub mod imports;
pub mod rust;
mod syntax_facts;

pub use rust::RustAdapter;

/// Raise it when the same file would give other facts. Results made with another number are
/// computed again (ADR 0021).
pub const PARSER_NUMBER: &str = "4";
/// The same for `Cargo.toml` and `Cargo.lock`.
pub const MANIFEST_NUMBER: &str = "2";

pub const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_TIME_MS: u64 = 2_000;
pub const DEFAULT_MAX_NODES: usize = 200_000;
pub const DEFAULT_MAX_DEPTH: usize = 256;

/// Bounds applied to every adapter invocation (untrusted input, AGENTS.md §2).
/// Byte + node + depth caps bound tree-sitter's allocated memory indirectly;
/// tree-sitter does not expose an allocator hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseLimits {
    pub max_bytes: usize,
    pub max_time_ms: u64,
    pub max_nodes: usize,
    pub max_depth: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            max_time_ms: DEFAULT_MAX_TIME_MS,
            max_nodes: DEFAULT_MAX_NODES,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

/// Raw artifact handed to an adapter. Paths are project-relative, `/`-separated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceArtifact {
    pub id: ArtifactId,
    pub project_relative_path: String,
    pub content_hash: String,
    pub bytes: Vec<u8>,
    pub language: Language,
}

/// Deterministic context for one extraction pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionContext {
    pub scope: TenantScope,
    pub revision_id: RevisionId,
    /// Crate name of the package at the project root; also the fallback for files
    /// that belong to no entry in `packages`.
    pub crate_name: String,
    /// Workspace member directory (project-relative, `/`-separated) to crate name.
    pub packages: BTreeMap<String, String>,
    pub limits: ParseLimits,
}

impl ExtractionContext {
    pub fn new(scope: TenantScope, revision_id: RevisionId, crate_name: impl Into<String>) -> Self {
        Self {
            scope,
            revision_id,
            crate_name: crate_name.into(),
            packages: BTreeMap::new(),
            limits: ParseLimits::default(),
        }
    }

    /// Registers a workspace member so its files are qualified by its own crate.
    pub fn with_package(
        mut self,
        directory: impl Into<String>,
        crate_name: impl Into<String>,
    ) -> Self {
        self.packages.insert(directory.into(), crate_name.into());
        self
    }

    /// Package-relative path and crate name for `path`; the innermost package wins.
    pub fn package_for<'a>(&'a self, path: &'a str) -> (&'a str, &'a str) {
        self.packages
            .iter()
            .filter_map(|(directory, name)| {
                let relative = path.strip_prefix(directory.as_str())?.strip_prefix('/')?;
                Some((relative, name.as_str()))
            })
            .min_by_key(|(relative, _)| relative.len())
            .unwrap_or((path, &self.crate_name))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterStats {
    pub nodes_visited: usize,
    pub elapsed_ms: u64,
}

/// Result of parsing one artifact. `degraded` is true when the source contained
/// syntax errors, hit a limit, or lost individual items; `errors` records why.
/// A degraded result may still carry a valid partial batch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AdapterOutput {
    pub batch: ExtractionBatch,
    pub degraded: bool,
    pub errors: Vec<Gap>,
    /// For `imports::connect`, which needs all files. The evidence is in `batch`.
    pub imports: Vec<imports::Import>,
    /// Input for a semantic provider; not part of the persisted batch.
    pub syntax: SyntaxFacts,
    pub stats: AdapterStats,
}

impl AdapterOutput {
    pub fn add_error(&mut self, error: Gap) {
        self.degraded = true;
        self.errors.push(error);
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AdapterError {
    #[error("artifact exceeds size limit: {actual} > {limit} bytes")]
    SizeLimit { actual: usize, limit: usize },
    #[error("extraction exceeded time limit: {limit_ms} ms")]
    TimeLimit { limit_ms: u64 },
    #[error("more than {limit} parts")]
    NodeLimit { limit: usize },
    #[error("nested deeper than {limit}")]
    NestingLimit { limit: usize },
    #[error("invalid UTF-8 source: {0}")]
    InvalidUtf8(#[from] std::str::Utf8Error),
    #[error("parser failure: {0}")]
    Parser(String),
}

impl AdapterError {
    pub fn reason(&self) -> GapReason {
        match self {
            Self::SizeLimit { .. } => GapReason::SizeLimit,
            Self::TimeLimit { .. } => GapReason::TimeLimit,
            Self::NodeLimit { .. } => GapReason::NodeLimit,
            Self::NestingLimit { .. } => GapReason::NestingLimit,
            Self::InvalidUtf8(_) => GapReason::InvalidEncoding,
            Self::Parser(_) => GapReason::ParserFailed,
        }
    }

    pub fn in_file(&self, path: &str) -> Gap {
        Gap::new(path, self.reason(), self)
    }
}

/// Producer-owned contract finalized from RFC 0001 §9.2. Returns `AdapterOutput`
/// inside `Result` so conformance callers can distinguish fatal adapter errors
/// (limits, encoding) from error-tolerant degraded parses.
pub trait LanguageAdapter: Send + Sync {
    fn id(&self) -> ProducerRef;

    fn supported_languages(&self) -> Vec<Language>;

    fn extract(
        &self,
        source: &SourceArtifact,
        ctx: &ExtractionContext,
    ) -> Result<AdapterOutput, AdapterError>;

    /// Maximum static evidence grade this adapter may emit.
    fn max_grade(&self) -> EvidenceGrade;
}
