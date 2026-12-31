//! What the stages need from a storage.

use crate::facts::CheckedFacts;
use async_trait::async_trait;
use cie_core::{IndexCoverage, RevisionId, Stage, TenantScope};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
#[error("{0}")]
pub struct StoreError(pub String);

pub type StoreResult<T> = std::result::Result<T, StoreError>;

/// Everything a result depends on. Only equal inputs may share a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageInput {
    /// Numbers in CIE's code, and limits. A result with others answers nothing.
    pub numbers: String,
    /// Hash of all else.
    pub hash: String,
}

/// What a stage could not look at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCoverage {
    /// Paths of files that were not read to their end, sorted.
    pub partial_files: Vec<String>,
    /// Of the semantic stage only.
    pub index: Option<IndexCoverage>,
}

/// A finished stage of one revision, without its facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageResult {
    pub input: StageInput,
    /// Hash of the code entities: of the syntax stage those it found, of the semantic stage
    /// those it was built on. Only results with the same value may be used together.
    pub code: String,
    /// Whether another revision with the same input may use it.
    pub reusable: bool,
    pub coverage: StageCoverage,
}

#[async_trait]
pub trait SyncStore: Send + Sync {
    async fn result(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<Option<StageResult>>;

    /// Stores the sets that are new, then the result in one step. It replaces an earlier one
    /// of the same revision and stage.
    async fn publish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        result: &StageResult,
        facts: &CheckedFacts,
    ) -> StoreResult<()>;

    /// Gives the revision the sets of a reusable result with the same input, if there is one.
    async fn take_over(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: &StageInput,
        code: &str,
    ) -> StoreResult<bool>;
}
