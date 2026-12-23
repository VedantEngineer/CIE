#![forbid(unsafe_code)]

//! Language adapters: parse artifacts into deterministic `ExtractionBatch` values.
//! Tree-sitter and the Rust grammar stay inside this crate; no adapter writes storage.

use cie_core::{
    ArtifactId, EvidenceGrade, ExtractionBatch, Language, ProducerRef, RevisionId, TenantScope,
};
use thiserror::Error;

pub mod conformance;
pub mod rust;

pub use rust::RustAdapter;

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
    /// Sequence number from which extracted facts are valid (0 until revisions are sequenced).
    pub valid_from: u64,
    /// Package/crate name used to qualify root-level modules.
    pub crate_name: String,
    pub limits: ParseLimits,
}

impl ExtractionContext {
    pub fn new(scope: TenantScope, revision_id: RevisionId, crate_name: impl Into<String>) -> Self {
        Self {
            scope,
            revision_id,
            valid_from: 0,
            crate_name: crate_name.into(),
            limits: ParseLimits::default(),
        }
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
    pub errors: Vec<String>,
    pub stats: AdapterStats,
}

impl AdapterOutput {
    pub fn with_error(mut self, message: impl Into<String>) -> Self {
        self.degraded = true;
        self.errors.push(message.into());
        self
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AdapterError {
    #[error("artifact exceeds size limit: {actual} > {limit} bytes")]
    SizeLimit { actual: usize, limit: usize },
    #[error("extraction exceeded time limit: {limit_ms} ms")]
    TimeLimit { limit_ms: u64 },
    #[error("extraction exceeded node/depth memory budget")]
    MemoryBudget,
    #[error("invalid UTF-8 source: {0}")]
    InvalidUtf8(#[from] std::str::Utf8Error),
    #[error("parser failure: {0}")]
    Parser(String),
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
