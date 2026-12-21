use thiserror::Error;

pub type Result<T> = std::result::Result<T, CieError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CieError {
    #[error("invalid id: {0}")]
    InvalidId(String),

    #[error("invalid revision range: start {start} must be <= end {end}")]
    InvalidRevisionRange { start: u64, end: u64 },

    #[error("revision range is not open but has no end")]
    OpenRangeInvariant,

    #[error("missing evidence: {0}")]
    MissingEvidence(String),

    #[error(
        "evidence grade ceiling exceeded: producer {producer} may emit at most {ceiling:?}, got {actual:?}"
    )]
    GradeCeilingExceeded {
        producer: String,
        ceiling: crate::model::EvidenceGrade,
        actual: crate::model::EvidenceGrade,
    },

    #[error("invalid relationship: {0}")]
    InvalidRelationship(String),

    #[error("invalid revision ref: {0}")]
    InvalidRevisionRef(String),
}
