//! What the stages need from a storage.

use crate::facts::CheckedFacts;
use crate::index::numbers;
use async_trait::async_trait;
use cie_core::{
    ChunkId, Evidence, Fingerprint, Gap, IndexCoverage, Relationship, RevisionId, Stage,
    TenantScope,
};
use cie_evidence::Permissions;
use cie_indexing::{EmbeddingProvider, SpaceId, SpaceStatus, VectorStore};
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
    /// Fingerprint of the one value that the stage was given.
    pub hash: String,
}

impl StageInput {
    pub fn of(stage: Stage, input: &impl Fingerprint) -> Self {
        Self {
            numbers: numbers(stage),
            hash: input.fingerprint(),
        }
    }
}

/// What a stage could not look at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCoverage {
    /// Sorted. Those of the semantic stage are only in files that it reads, because another
    /// revision with the same ones may take its result over.
    pub gaps: Vec<Gap>,
    /// Of the semantic stage only.
    pub index: Option<IndexCoverage>,
}

/// A finished stage of one revision, without its facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageResult {
    pub input: StageInput,
    /// Fingerprint of the `BuiltOnSyntax`: of the syntax stage the one it found, of the semantic
    /// stage the one it was built on. Only results with the same value may be used together.
    pub code: Option<String>,
    /// The same for `BuiltOnTexts`: of the syntax stage those it found, of the
    /// vector stage those that have vectors.
    pub texts: Option<String>,
    /// Whether the same input would give the same again (ADR 0024, section 4). If not, the
    /// result answers, but its stage is still to be run, and no other revision may use it.
    pub is_final: bool,
    /// Fingerprint of the permissions of its stage. `None` for vectors, which hold no evidence.
    /// A result with others than the project has now answers nothing.
    pub permissions: Option<String>,
    pub coverage: StageCoverage,
}

impl StageResult {
    /// Whether this result of a later stage was built on what `syntax` holds.
    pub fn fits(&self, syntax: &StageResult) -> bool {
        let same = |own: &Option<String>, other| own.is_none() || own == other;
        same(&self.code, &syntax.code) && same(&self.texts, &syntax.texts)
    }
}

/// When and for which revision a stage ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub number: i64,
    /// Another one than the revision that is asked about if its result was taken over.
    pub revision: RevisionId,
    /// Milliseconds since 1970.
    pub time: i64,
}

/// Everything that is known about where a relationship comes from (ADR 0024, section 5).
#[derive(Debug, Clone, PartialEq)]
pub struct FactRecord {
    pub relationship: Relationship,
    pub evidence: Vec<Evidence>,
    /// The run that found it, and what it was given.
    pub run: Run,
    pub input: StageInput,
    pub permissions: Option<String>,
    pub is_final: bool,
}

/// What the owner of a project has set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Raised by each change.
    pub number: i64,
    /// An input of the semantic stage.
    pub forced_runs: u64,
    /// Who may state what. Only the project file says this, not the program that runs stages.
    pub permissions: Permissions,
}

/// Changes the settings of a project. Kept apart from `SyncStore`, because a program that only
/// runs stages must not do this (ADR 0024, section 6). Each change names the number of the
/// settings that the caller has read, and is refused if they have changed since.
#[async_trait]
pub trait ProjectSettings: Send + Sync {
    /// Lets the semantic stage run again for every revision that is indexed from now on, for
    /// changes on the computer that CIE cannot see (ADR 0024, section 2).
    async fn force_run(&self, scope: &TenantScope, expected: i64) -> StoreResult<Settings>;

    /// Works at once: results made with other permissions answer nothing from now on. Unless
    /// they are the standard ones, a later version of CIE leaves them as they are.
    async fn set_permissions(
        &self,
        scope: &TenantScope,
        expected: i64,
        permissions: Permissions,
    ) -> StoreResult<Settings>;
}

#[async_trait]
pub trait SyncStore: VectorStore {
    async fn settings(&self, scope: &TenantScope) -> StoreResult<Settings>;

    /// The result of the syntax or the semantic stage.
    async fn result(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<Option<StageResult>>;

    /// Stores the sets that are new, then the result in one step. It replaces an earlier one
    /// of the same revision and stage, but a result that is not final never replaces a final one
    /// with the same input, built on the same. `settings` are those from before the run.
    /// If something else was set since, the result is stored as not final. If the permissions
    /// have changed, nothing is stored.
    async fn publish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        result: &StageResult,
        facts: &CheckedFacts,
        settings: &Settings,
    ) -> StoreResult<()>;

    /// Gives the revision the sets of a final result with the same input, if there is one.
    async fn take_over(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: &StageInput,
        code: &str,
    ) -> StoreResult<bool>;

    async fn vector_result(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> StoreResult<Option<StageResult>>;

    /// Refused if a text of the revision has no vector of this model.
    async fn publish_vectors(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
        result: &StageResult,
    ) -> StoreResult<()>;

    /// Allows this model for the project. Indexing then makes its vectors, but questions use
    /// them only after `activate_model`. The first model of a project needs neither call.
    async fn enable_model(
        &self,
        scope: &TenantScope,
        embedder: &dyn EmbeddingProvider,
    ) -> StoreResult<()>;

    /// Makes an enabled model the one that answers questions, in place of the one before,
    /// whose vectors stay. See `models` for how many revisions have vectors of it.
    async fn activate_model(&self, scope: &TenantScope, space: &SpaceId) -> StoreResult<()>;

    /// Every model of the project, sorted, with how far its index has come.
    async fn models(&self, scope: &TenantScope) -> StoreResult<Vec<SpaceStatus>>;

    /// Chunks of the revision that the model did not read to their end.
    async fn truncated_chunks(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> StoreResult<Vec<ChunkId>>;
}
