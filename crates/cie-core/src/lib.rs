#![forbid(unsafe_code)]

pub mod coverage;
pub mod error;
pub mod ids;
pub mod model;
pub mod revision;
pub mod syntax;

pub use coverage::{IndexCoverage, PackageCoverage};
pub use error::{CieError, Result};
pub use ids::{ArtifactId, EntityKey, EvidenceId, ProjectId, RelationshipId, RevisionId, TenantId};
pub use model::{
    Artifact, ArtifactKind, Attributes, Entity, EntityKind, Evidence, EvidenceGrade,
    EvidenceMethod, EvidenceRef, ExtractionBatch, Language, ProducerRef, Relationship,
    RelationshipKind, RuntimeMode, SourceSpan, SymbolId,
};
pub use revision::{ReadinessLevel, RevisionKind, RevisionRange, RevisionRef, TenantScope};
