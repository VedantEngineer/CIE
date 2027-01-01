//! What the stages need from a storage.

use crate::facts::CheckedFacts;
use crate::index::numbers;
use async_trait::async_trait;
use cie_core::{
    ChunkId, Deployment, DeploymentReport, EventHistory, EventPosition, Evidence, Fingerprint, Gap,
    IndexCoverage, Relationship, RevisionId, RevisionRef, Stage, StageState, TenantScope,
};
use cie_evidence::Permissions;
use cie_indexing::{EmbeddingProvider, SpaceId, SpaceStatus, VectorStore};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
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
    /// Something on the computer has changed since, so another run would find other facts.
    pub outdated: bool,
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

/// Tells what has changed for whoever keeps something that came from CIE (ADR 0023, section 3).
/// The transaction that makes a change also stores its events. The reader keeps its position.
#[async_trait]
pub trait Events: Send + Sync {
    /// Where a new reader begins: what answers now, and the newest event.
    async fn event_position(&self, scope: &TenantScope) -> StoreResult<EventPosition>;

    /// The next events after this position, at most `limit`.
    async fn events_after(
        &self,
        scope: &TenantScope,
        generation: &str,
        number: u64,
        limit: u32,
    ) -> StoreResult<EventHistory>;
}

/// What became of a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub deployment: Deployment,
    /// False if everything in it was known.
    pub changed: bool,
}

/// Keeps which commit ran where (ADR 0023, section 4). CIE cannot compute this again.
#[async_trait]
pub trait Deployments: Send + Sync {
    /// Adds a record, or the end or the package to a known one. Refused if CIE was not started
    /// with this reporter as a trusted one. The same transaction stores an event.
    async fn record_deployment(
        &self,
        scope: &TenantScope,
        report: &DeploymentReport,
    ) -> StoreResult<Recorded>;

    /// The newest start first.
    async fn deployments(
        &self,
        scope: &TenantScope,
        environment: &str,
        service: &str,
    ) -> StoreResult<Vec<Deployment>>;
}

/// What cleaning up keeps besides everything that a question or a stage can need (ADR 0022,
/// section 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keep {
    /// Milliseconds since 1970.
    pub now: i64,
    /// Saved states of a workspace, for this long after the workspace left them.
    pub saved: Duration,
    pub events: Duration,
}

impl Keep {
    pub const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
}

/// What has gone, or what would go. All but events and revisions is what these leave unused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Else it was stopped, and there is more.
    pub is_finished: bool,
    pub events: u64,
    pub revisions: Vec<RevisionId>,
    pub runs: u64,
    pub sets: u64,
    pub texts: u64,
    pub words: u64,
    pub entities: u64,
    pub files: u64,
    pub contents: u64,
    pub content_bytes: u64,
}

impl Cleaned {
    pub fn is_nothing(&self) -> bool {
        *self
            == Self {
                is_finished: self.is_finished,
                ..Self::default()
            }
    }
}

/// Takes away what is not needed any more. Deployment records always stay.
#[async_trait]
pub trait Cleaner: Send + Sync {
    /// What `clean` would do now. Changes nothing.
    async fn preview_cleaning(&self, scope: &TenantScope, keep: &Keep) -> StoreResult<Cleaned>;

    /// Works in short steps, so that others can write in between. No stage may run meanwhile,
    /// because it stores facts before anything names them. Ends soon after `stop` is set.
    async fn clean(
        &self,
        scope: &TenantScope,
        keep: &Keep,
        lead: &Lead,
        stop: &AtomicBool,
    ) -> StoreResult<Cleaned>;

    /// Forgets a commit; the next cleaning takes its files and facts. Refused if it was ever
    /// deployed or a workspace is based on it. False if it was not known.
    async fn remove_commit(&self, scope: &TenantScope, commit: &RevisionRef) -> StoreResult<bool>;

    /// Deletes a model with its vectors. Refused for the one that answers questions. If it is
    /// interrupted, calling it again goes on.
    async fn remove_model(&self, scope: &TenantScope, space: &SpaceId) -> StoreResult<()>;
}

/// What the last attempt of a stage without an up-to-date result came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub state: StageState,
    /// Names everything that the attempt depended on, if that was known.
    pub input: Option<String>,
    /// How often it was started with this input without coming to an end.
    pub starts: u32,
}

/// A workspace, as far as it matters for what runs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDue {
    pub reference: String,
    /// Of its newest move.
    pub number: u64,
    pub newest: RevisionId,
    /// The newest saved one. Only for this one are all stages due.
    pub saved: Option<RevisionId>,
    /// The newest saved one that has a syntax result.
    pub ready_saved: Option<RevisionId>,
    /// The one that answers questions about calls.
    pub answers_calls: Option<RevisionId>,
    /// Milliseconds since 1970, of the first saved state after the last one with calls.
    pub waiting_since: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requested {
    pub revision: RevisionId,
    pub stage: Stage,
    /// Else it belongs to workspaces only, and its stages run only as long as it is current.
    pub of_a_commit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Due {
    /// The number of the settings.
    pub settings: i64,
    /// The one that has waited longest comes first.
    pub workspaces: Vec<WorkspaceDue>,
    pub requested: Vec<Requested>,
    /// Which of all these revisions have a syntax result that may answer.
    pub ready: BTreeSet<RevisionId>,
}

/// While it exists, no other program runs the stages of the project.
pub struct Lead(#[allow(dead_code, reason = "only its end matters")] Box<dyn Any + Send + Sync>);

impl Lead {
    pub fn new(lock: impl Any + Send + Sync) -> Self {
        Self(Box::new(lock))
    }
}

#[async_trait]
pub trait Watch: Send {
    /// Whether anybody has stored something since the last call.
    async fn changed(&mut self) -> StoreResult<bool>;
}

/// The part of the project file with the newest writes, see ADR 0022, section 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Log {
    pub is_empty: bool,
    pub bytes: u64,
}

#[async_trait]
pub trait SyncStore: VectorStore {
    /// `None` if another program runs the stages, or if the project does not exist yet.
    async fn lead(&self, scope: &TenantScope) -> StoreResult<Option<Lead>>;

    /// Settles what a program left that was killed. Only for whoever has the `Lead`. A stage
    /// that was running is requested again, but has failed if this happened twice.
    async fn recover(&self, scope: &TenantScope) -> StoreResult<()>;

    /// Takes back what is still running, before the program ends.
    async fn release(&self, scope: &TenantScope) -> StoreResult<()>;

    async fn watch(&self, scope: &TenantScope) -> StoreResult<Box<dyn Watch>>;

    async fn due(&self, scope: &TenantScope) -> StoreResult<Due>;

    /// Asks for all stages of the present state of a reference, also for those that have failed
    /// or whose result is not final. For a workspace this counts as saving.
    async fn request(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> StoreResult<RevisionId>;

    async fn attempt(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<Option<Attempt>>;

    /// Notes that a stage begins, before its first step.
    async fn begin(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: &str,
    ) -> StoreResult<()>;

    /// Touches no result.
    async fn fail(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: Option<&str>,
        reason: &str,
    ) -> StoreResult<()>;

    /// Forgets the attempt, because the stage has what it needs.
    async fn finish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<()>;

    /// Marks the semantic result of a revision, or removes the mark. The mark stays on a result
    /// that is not final.
    async fn mark_outdated(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        outdated: bool,
    ) -> StoreResult<()>;

    /// Moves the newest writes to their place, and waits at most this long for questions that
    /// still read. Nobody can write meanwhile. Without any wait it only looks.
    async fn empty_log(&self, scope: &TenantScope, wait: Duration) -> StoreResult<Log>;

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
