#![forbid(unsafe_code)]

//! Turns the files of a revision into facts and keeps them up to date (ADR 0021).

mod project;

pub use project::Project;
