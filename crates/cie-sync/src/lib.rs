#![forbid(unsafe_code)]

//! Turns the files of a revision into facts and keeps them up to date (ADR 0021).

mod compare;
mod desk;
mod facts;
mod index;
mod input;
mod memory;
mod project;
mod renames;
mod runner;
mod store;

pub use compare::{
    ChangesError, ChangesRequest, Comparison, Comparisons, FoundEntity, Named, Unfit,
    changed_entities, changes_between, entity_changes,
};
pub use facts::{
    CheckInput, CheckedFacts, FactSet, NORMALISER_NUMBER, SET_FORMAT, SetChunk, SetEvidence,
    SetRelationship, check, signers,
};
pub use index::{EmbeddingOutcome, IndexReport, Indexer, Outcome, SyncError, numbers};
pub use input::{BuiltOnTexts, SyntaxInput, VectorInput};
pub use project::Project;
pub use renames::Container;
pub use runner::{Runner, RunnerOptions};
pub use store::{
    Attempt, Cleaned, Cleaner, Deployments, Due, Events, FactRecord, Keep, Lead, Log,
    ProjectSettings, Recorded, Requested, Run, Settings, StageCoverage, StageInput, StageResult,
    StoreError, StoreResult, SyncStore, Watch, WorkspaceDue,
};
