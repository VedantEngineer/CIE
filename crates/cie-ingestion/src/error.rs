use cie_core::RevisionId;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, IngestionError>;

#[derive(Debug, Error)]
pub enum IngestionError {
    #[error(transparent)]
    Core(#[from] cie_core::CieError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("git error: {0}")]
    Git(String),

    #[error("blob store error: {0}")]
    Blob(String),

    /// The change set was made for another state than the present one.
    #[error("the workspace has moved on{}", current.as_ref().map(|id| format!(" to {id}")).unwrap_or_default())]
    MovedOn { current: Option<RevisionId> },

    /// The whole project must be read again, because every file may now be treated otherwise.
    #[error("the ingestion rules have changed, so the project must be read again")]
    OtherRules,

    #[error("invalid source: {0}")]
    InvalidSource(String),
}

impl IngestionError {
    pub fn storage(err: impl std::fmt::Display) -> Self {
        Self::Storage(err.to_string())
    }

    pub fn git(err: impl std::fmt::Display) -> Self {
        Self::Git(err.to_string())
    }

    pub fn blob(err: impl std::fmt::Display) -> Self {
        Self::Blob(err.to_string())
    }

    pub fn invalid_source(err: impl std::fmt::Display) -> Self {
        Self::InvalidSource(err.to_string())
    }
}
