//! What each stage may use, and what a result is built on (ADR 0024, sections 1 and 3). The
//! input of the semantic stage is `cie_semantic::SemanticInput`.

use cie_core::{Fingerprint, RevisionId};
use serde::Serialize;
use std::collections::BTreeSet;

/// The revision names its repository and every file with path, content, kind and labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyntaxInput {
    pub revision: RevisionId,
}

impl Fingerprint for SyntaxInput {
    const DOMAIN: &'static str = "cie:input:syntax";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VectorInput {
    /// The hash of each text.
    pub texts: BTreeSet<String>,
    /// Names the model with everything that changes its vectors, see `EmbeddingProvider`.
    pub model: String,
}

impl Fingerprint for VectorInput {
    const DOMAIN: &'static str = "cie:input:vectors";
}

/// The part of the syntax result that the vectors rest on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuiltOnTexts {
    /// The hash of each text.
    pub texts: BTreeSet<String>,
}

impl Fingerprint for BuiltOnTexts {
    const DOMAIN: &'static str = "cie:built-on:vectors";
}
