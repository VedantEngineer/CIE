use thiserror::Error;

pub type Result<T> = std::result::Result<T, CieError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CieError {
    #[error("invalid id: {0}")]
    InvalidId(String),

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

    #[error("not permitted: {0}")]
    NotPermitted(String),

    #[error("invalid relationship: {0}")]
    InvalidRelationship(String),

    #[error("invalid deployment: {0}")]
    InvalidDeployment(String),

    #[error("invalid revision ref: {0}")]
    InvalidRevisionRef(String),
}
