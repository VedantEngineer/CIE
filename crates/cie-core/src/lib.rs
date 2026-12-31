#![forbid(unsafe_code)]

pub mod coverage;
pub mod error;
pub mod ids;
pub mod model;
pub mod revision;
pub mod search;
pub mod syntax;

pub use coverage::{IndexCoverage, PackageCoverage, SemanticCoverage};
pub use error::{CieError, Result};
pub use ids::{
    ArtifactId, ChunkId, EntityKey, EvidenceId, ProjectId, RelationshipId, RevisionId, TenantId,
};
pub use model::{
    Artifact, ArtifactKind, Attributes, Entity, EntityKind, Evidence, EvidenceGrade,
    EvidenceMethod, EvidenceRef, ExtractionBatch, Language, ProducerRef, Relationship,
    RelationshipKind, RuntimeMode, SourceSpan, SymbolId,
};
pub use revision::{ReadinessLevel, RevisionKind, RevisionRange, RevisionRef, Stage, TenantScope};
pub use search::{CandidateSource, ContextBundle, ContextItem, EmbeddingUse, InclusionReason};
