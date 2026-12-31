#![deny(unsafe_code)]

//! Semantic indexers for CIE (Phase 3): runs them and grades what they report.
//!
//! ADR-0014: unsafe OS FFI (`pre_exec`/`setrlimit`/process groups on Unix, Job Objects
//! on Windows) is confined to the single small module `process::sys`, which opts
//! back into `unsafe_code` locally and is exercised by `process` tests.

mod built_on;
mod computer;
pub mod input;
pub mod process;
pub mod provider;
pub mod resolve;
pub mod scip;

pub use built_on::{BuiltOnSyntax, CodeEntity, CodeLink, LinkKind};
pub use input::{Computer, LockedPackage, Marks, Observation, SemanticInput, Tool};
pub use provider::{ProjectFile, RustAnalyzerProvider, SemanticError, SemanticProvider};
pub use resolve::{
    ParsedProject, RESOLVER, RESOLVER_NUMBER, SemanticFile, SemanticOutput, SemanticStats,
    heuristic_producer, index_coverage, resolve, resolver,
};
