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
