#![forbid(unsafe_code)]

pub mod changes;
pub mod coverage;
pub mod deployment;
pub mod error;
pub mod fingerprint;
pub mod ids;
pub mod model;
pub mod revision;
pub mod search;
pub mod standing;
pub mod syntax;

pub use changes::{
    Answering, ChangeCursor, ChangeList, ChangedEntity, Changes, ComparedSide, DeploymentEvent,
    EntityChange, EntityName, Event, EventHistory, EventPosition, FileChange, FileState, Listed,
    Mark, Place, RelationshipChange, RelationshipState, Rename, Running, StageEvent,
};
pub use coverage::{Gap, GapReason, IndexCoverage, PackageCoverage, Reading, SemanticCoverage};
pub use deployment::{Deployment, DeploymentReport, deployments_of, running_commit};
pub use error::{CieError, Result};
pub use fingerprint::{Content, DuplicateKey, Fingerprint, Known, Sorted};
pub use ids::{
    ArtifactId, ChunkId, EntityKey, EvidenceId, ProjectId, RelationshipId, RevisionId, TenantId,
};
pub use model::{
    Artifact, ArtifactKind, Attributes, Entity, EntityKind, Evidence, EvidenceGrade,
    EvidenceMethod, EvidenceRef, ExtractionBatch, Language, ProducerRef, Relationship,
    RelationshipKind, RuntimeMode, SourceSpan, SymbolId,
};
pub use revision::{ReadinessLevel, RevisionKind, RevisionRef, Stage, TenantScope};
pub use search::{CandidateSource, ContextBundle, ContextItem, EmbeddingUse, InclusionReason};
pub use standing::{Newer, StageState, Standing};
