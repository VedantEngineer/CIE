#![deny(unsafe_code)]

//! Semantic indexers and bounded graph traversal for CIE (Phase 3).
//!
//! ADR-0014: unsafe OS FFI (`pre_exec`/`setrlimit`/process groups on Unix, Job Objects
//! on Windows) is confined to the single small module `process::sys`, which opts
//! back into `unsafe_code` locally and is exercised by `process` tests.

pub mod process;
