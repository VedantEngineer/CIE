#![forbid(unsafe_code)]

//! Stores each project in one SQLite file (ADR 0022). All SQL for SQLite lives here.

mod check;
mod clean;
mod compare;
mod copies;
mod deployments;
mod events;
mod facts;
mod folder;
mod pack;
mod project;
mod revisions;
mod runs;
mod search;
mod settings;
mod snapshot;
mod vectors;

use cie_core::{RevisionId, TenantScope};
use cie_ingestion::IngestionError;
use project::Project;
pub use snapshot::Snapshot;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::Mutex;

/// Each open project may use 64 MB of cache, all together 256 MB (ADR 0022).
const OPEN_PROJECTS: usize = 4;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("unknown project")]
    UnknownProject,
    #[error("the tenant or project identifier is not 64 hexadecimal digits in lower case")]
    InvalidScope,
    #[error("{0} is a link to another place")]
    Link(PathBuf),
    #[error("{0} is not on a local disk that CIE knows, so the data would not be safe there")]
    NotLocal(PathBuf),
    #[error("{0} belongs to another project")]
    OtherProject(PathBuf),
    #[error(
        "the project belongs to another version of CIE (tables {found}, this one needs {known})"
    )]
    OtherVersion { found: i64, known: i64 },
    #[error(
        "another program has the project open, so it cannot be created, updated or replaced now"
    )]
    InUse,
    #[error("SQLite did not accept the setting {0}")]
    Setting(&'static str),
    #[error("the project file is damaged: {0}")]
    Damaged(String),
    #[error("{0}")]
    Refused(String),
    #[error("the workspace has moved on")]
    MovedOn { current: Option<RevisionId> },
    #[error("the ingestion rules have changed")]
    OtherRules,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the question took too long and was stopped")]
    Late,
    #[error(transparent)]
    Database(sqlx::Error),
    #[error(transparent)]
    Migration(#[from] sqlx::migrate::MigrateError),
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        if snapshot::is_interrupted(&error) {
            Self::Late
        } else {
            Self::Database(error)
        }
    }
}

impl From<StoreError> for IngestionError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::MovedOn { current } => Self::MovedOn { current },
            StoreError::OtherRules => Self::OtherRules,
            error => Self::storage(error),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StoreOptions {
    pub folder: PathBuf,
    /// Accepts a kind of drive that CIE does not know. The data is not safe on a network
    /// drive, and those that CIE recognises are refused in any case.
    pub allow_unknown_drive: bool,
    /// Names of those whose deployment records are believed. A wrong record would change what
    /// `deployment:production/api` stands for.
    pub trusted_reporters: Vec<String>,
}

/// All projects below one data folder. Cheap to clone.
#[derive(Clone)]
pub struct SqliteStore {
    options: Arc<StoreOptions>,
    /// The project used last stands at the end.
    open: Arc<Mutex<Vec<Arc<Project>>>>,
}

impl SqliteStore {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self::with_options(StoreOptions {
            folder: folder.into(),
            allow_unknown_drive: false,
            trusted_reporters: Vec::new(),
        })
    }

    pub fn with_options(options: StoreOptions) -> Self {
        Self {
            options: Arc::new(options),
            open: Arc::default(),
        }
    }

    /// Only a change may `create` the file; a question about an unknown project fails.
    async fn project(&self, scope: &TenantScope, create: bool) -> Result<Arc<Project>> {
        let mut open = self.open.lock().await;
        if let Some(at) = open.iter().position(|project| project.scope() == scope) {
            let project = open.remove(at);
            open.push(project.clone());
            return Ok(project);
        }
        let unused = open.iter().position(|p| Arc::strong_count(p) == 1);
        if let (true, Some(at)) = (open.len() >= OPEN_PROJECTS, unused) {
            open.remove(at).close().await;
        }
        let project = Arc::new(Project::open(&self.options, scope, create).await?);
        open.push(project.clone());
        Ok(project)
    }

    /// Closes every project that is not in use, for example before the program ends.
    pub async fn close(&self) {
        let mut open = self.open.lock().await;
        for project in std::mem::take(&mut *open) {
            if Arc::strong_count(&project) == 1 {
                project.close().await;
            } else {
                open.push(project);
            }
        }
    }

    /// Writes a copy of a project to `target`, which must not exist yet, while CIE goes on.
    /// Deployment records cannot be computed again, so they need such copies. A copy is as
    /// secret as the project itself.
    pub async fn copy(&self, scope: &TenantScope, target: &Path) -> Result<()> {
        copies::copy(&*self.project(scope, false).await?, target).await
    }

    /// Puts a copy in the place of the project, which loses everything that came after the copy.
    /// Refused while anybody else has the project open. Readers of events have to begin anew.
    pub async fn restore(&self, scope: &TenantScope, copy: &Path) -> Result<()> {
        self.leave(scope).await?;
        copies::restore(&self.options, scope, copy).await
    }

    /// Makes the file smaller. Cleaning up alone only lets it use its space again. It needs free
    /// disk space for a second file, and changes by others can fail meanwhile.
    pub async fn compact(&self, scope: &TenantScope) -> Result<()> {
        clean::compact(&*self.project(scope, false).await?).await
    }

    /// Closes the project here, and waits a little for questions that still use it.
    async fn leave(&self, scope: &TenantScope) -> Result<()> {
        let start = Instant::now();
        loop {
            let mut open = self.open.lock().await;
            let Some(at) = open.iter().position(|project| project.scope() == scope) else {
                return Ok(());
            };
            if Arc::strong_count(&open[at]) == 1 {
                open.remove(at).close().await;
                return Ok(());
            }
            drop(open);
            if start.elapsed() >= project::PATIENCE {
                return Err(StoreError::InUse);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Everything that is wrong with the file of a project; empty if nothing is.
    pub async fn check(&self, scope: &TenantScope) -> Result<Vec<String>> {
        check::check(&*self.project(scope, false).await?).await
    }

    /// How many sets of facts have an older format. `check` cannot compare them.
    pub async fn older_sets(&self, scope: &TenantScope) -> Result<u64> {
        check::older_sets(&*self.project(scope, false).await?).await
    }
}
