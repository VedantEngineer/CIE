//! How much of a revision a semantic index covers (ADR 0019). Without it, "nothing
//! was found" cannot be told apart from "it was never looked at".

use serde::{Deserialize, Serialize};

/// Source files of one package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageCoverage {
    /// Package directory, empty for the project root.
    pub directory: String,
    pub files: u32,
    /// None at all usually means that the package is a separate project.
    pub indexed_files: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexCoverage {
    /// Sorted by directory.
    pub packages: Vec<PackageCoverage>,
    /// Paths of source files that no index covers, sorted. They have no `Verified`
    /// facts.
    pub unindexed_files: Vec<String>,
    /// Calls in indexed files that the index did not resolve.
    pub unresolved_calls: u32,
}

impl IndexCoverage {
    pub fn is_complete(&self) -> bool {
        self.unindexed_files.is_empty() && self.unresolved_calls == 0
    }
}

/// How much of the revision the semantic index behind an answer covered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticCoverage {
    /// Nothing was recorded.
    #[default]
    Unknown,
    /// Something may be missing: relationships of files that were not indexed, or of
    /// calls that were not resolved. The stored coverage lists the files.
    Partial {
        unindexed_files: usize,
        unresolved_calls: u32,
    },
    Complete,
    /// The requested relationships do not come from the semantic index.
    NotNeeded,
}

impl SemanticCoverage {
    /// A summary of what a semantic stage has recorded.
    pub fn of(recorded: Option<&IndexCoverage>) -> Self {
        match recorded {
            None => Self::Unknown,
            Some(found) if found.is_complete() => Self::Complete,
            Some(found) => Self::Partial {
                unindexed_files: found.unindexed_files.len(),
                unresolved_calls: found.unresolved_calls,
            },
        }
    }
}

/// Why a file, or a part of it, was not understood (ADR 0024, section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    /// The file is no valid text.
    InvalidEncoding,
    /// A `Cargo.toml` that is no valid TOML.
    ManifestParseFailed,
    /// A `Cargo.toml` of which a part cannot be understood.
    ManifestIncomplete,
    /// A `Cargo.lock` that is no valid TOML.
    LockfileParseFailed,
    /// The parser gave up, or understood only a part.
    ParserFailed,
    SizeLimit,
    NestingLimit,
    NodeLimit,
    /// The clock stopped the reading.
    TimeLimit,
}

impl GapReason {
    /// Whether the same file always gives the same gap. Only the clock depends on how busy the
    /// computer is.
    pub fn is_final(self) -> bool {
        self != Self::TimeLimit
    }
}

/// Something in a file that CIE has not seen.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Gap {
    pub path: String,
    pub reason: GapReason,
    pub message: Option<String>,
}

impl Gap {
    pub fn new(path: &str, reason: GapReason, message: impl ToString) -> Self {
        Self {
            path: path.to_owned(),
            reason,
            message: Some(message.to_string()),
        }
    }

    /// Whether code or dependencies may be missing, and not only documents.
    pub fn is_in_code(&self) -> bool {
        let name = self.path.rsplit('/').next().unwrap_or_default();
        name.ends_with(".rs") || name == "Cargo.toml" || name == "Cargo.lock"
    }
}

/// How the files behind an answer were read. If nothing was found and there are gaps, it may
/// stand in one of these files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    /// Of all stages the answer used, sorted.
    pub gaps: Vec<Gap>,
    /// Whether another run would find the same. If not, one is due.
    pub is_final: bool,
}

impl Default for Reading {
    fn default() -> Self {
        Self {
            gaps: Vec::new(),
            is_final: true,
        }
    }
}
