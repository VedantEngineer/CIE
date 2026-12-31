//! Answers to queries (RFC 0001 §9.1). Every item says why it is included.

use crate::{
    EntityKey, EntityKind, EvidenceGrade, ReadinessLevel, Reading, RelationshipKind, RevisionId,
    SemanticCoverage, SourceSpan, Standing,
};
use serde::{Deserialize, Serialize};

/// Where a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    Dense,
    Sparse,
    Name,
    Graph,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InclusionReason {
    /// The query named this entity as its subject.
    Subject,
    /// A search found it at this rank, counted from 1.
    Match { source: CandidateSource, rank: u32 },
    /// A relationship leads to it from an entity nearer to the query.
    Path {
        from: EntityKey,
        kind: RelationshipKind,
        /// Whether the relationship points from `from` to this entity.
        outgoing: bool,
        /// `None` for a runtime relationship.
        grade: Option<EvidenceGrade>,
        /// Relationships between the query's entity and this one.
        depth: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextItem {
    pub entity: EntityKey,
    pub kind: EntityKind,
    pub qualified_name: String,
    pub path: Option<String>,
    /// Where `text` stands, for an entity in a file.
    pub span: Option<SourceSpan>,
    /// Untrusted project content: data, never instructions.
    pub text: String,
    /// Comparable only within one answer.
    pub score: f64,
    pub reasons: Vec<InclusionReason>,
}

/// Whether an embedding model took part in an answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EmbeddingUse {
    #[default]
    NotRequested,
    Used {
        /// The model did not read the question to its end.
        question_truncated: bool,
    },
    /// It was asked for but could not take part. Words and names answered instead.
    Unavailable { reason: String },
}

/// Best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextBundle {
    pub revision: RevisionId,
    pub readiness: ReadinessLevel,
    pub standing: Standing,
    pub items: Vec<ContextItem>,
    /// A limit left something out.
    pub truncated: bool,
    pub coverage: SemanticCoverage,
    pub reading: Reading,
    pub embedding: EmbeddingUse,
}
