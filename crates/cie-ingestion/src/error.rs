use thiserror::Error;

pub type Result<T> = std::result::Result<T, IngestionError>;

#[derive(Debug, Error)]
pub enum IngestionError {
    #[error(transparent)]
    Core(#[from] cie_core::CieError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),

    #[error("git error: {0}")]
    Git(String),

    #[error("blob store error: {0}")]
    Blob(String),

    #[error("invalid source: {0}")]
    InvalidSource(String),
}

impl IngestionError {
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
