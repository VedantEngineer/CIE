#![forbid(unsafe_code)]

//! Turns the files of a revision into facts and keeps them up to date (ADR 0021).

mod desk;
mod facts;
mod index;
mod input;
mod memory;
mod project;
mod runner;
mod store;

pub use facts::{
    CheckInput, CheckedFacts, FactSet, NORMALISER_NUMBER, SET_FORMAT, SetChunk, SetEvidence,
    SetRelationship, check, signers,
};
pub use index::{EmbeddingOutcome, IndexReport, Indexer, Outcome, SyncError, numbers};
pub use input::{BuiltOnTexts, SyntaxInput, VectorInput};
pub use project::Project;
pub use runner::{Runner, RunnerOptions};
pub use store::{
    Attempt, Due, FactRecord, Lead, Log, ProjectSettings, Requested, Run, Settings, StageCoverage,
    StageInput, StageResult, StoreError, StoreResult, SyncStore, Watch, WorkspaceDue,
};
