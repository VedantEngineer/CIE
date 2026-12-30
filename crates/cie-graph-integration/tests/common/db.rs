//! A PostgreSQL database for one test: `TEST_DATABASE_URL`, or a container.

use cie_core::ids::{derive_project_id, derive_tenant_id};
use cie_core::{RevisionId, TenantScope};
use cie_graph::{PostgresIngestionStore, migrate};
use cie_ingestion::{
    BlobStore, BlobWrite, IngestionError, Ingestor, LocalFilesystemConnector, SourceConnector,
    SourceRef,
};
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct TestBlobStore {
    root: PathBuf,
}

impl TestBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    fn path_for(&self, scope: &TenantScope, hash: &str) -> PathBuf {
        self.root
            .join(scope.tenant_id.as_str())
            .join(scope.project_id.as_str())
            .join(hash)
    }
}

#[async_trait::async_trait]
impl BlobStore for TestBlobStore {
    async fn put(
        &self,
        scope: &TenantScope,
        hash: &str,
        bytes: &[u8],
    ) -> Result<BlobWrite, IngestionError> {
        let path = self.path_for(scope, hash);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| IngestionError::Blob(e.to_string()))?;
        }
        if path.exists() {
            return Ok(BlobWrite { created: false });
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes).map_err(|e| IngestionError::Blob(e.to_string()))?;
        std::fs::rename(&tmp, &path).map_err(|e| IngestionError::Blob(e.to_string()))?;
        Ok(BlobWrite { created: true })
    }
    async fn get(
        &self,
        scope: &TenantScope,
        hash: &str,
    ) -> Result<Option<Vec<u8>>, IngestionError> {
        let path = self.path_for(scope, hash);
        if !path.exists() {
            return Ok(None);
        }
        std::fs::read(path)
            .map(Some)
            .map_err(|e| IngestionError::Blob(e.to_string()))
    }
}

pub struct EphemeralPg {
    pub pool: PgPool,
    container: Option<String>,
}

impl EphemeralPg {
    pub async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        if let Ok(url) = std::env::var("TEST_DATABASE_URL") {
            let pool = PgPool::connect(&url).await?;
            migrate(&pool).await?;
            return Ok(Self {
                pool,
                container: None,
            });
        }
        let run = Command::new("docker")
            .args([
                "run",
                "--rm",
                "-d",
                "-P",
                "-e",
                "POSTGRES_PASSWORD=cie",
                "postgres:16-alpine",
            ])
            .output()?;
        if !run.status.success() {
            return Err(format!(
                "docker run failed: {}",
                String::from_utf8_lossy(&run.stderr)
            )
            .into());
        }
        let container = String::from_utf8(run.stdout)?.trim().to_owned();
        let port = Command::new("docker")
            .args(["port", &container, "5432/tcp"])
            .output()?;
        let mapping = String::from_utf8(port.stdout)?
            .lines()
            .next()
            .ok_or("docker port returned no mapping")?
            .trim()
            .to_owned();
        let host_port = mapping.rsplit(':').next().ok_or("invalid port mapping")?;
        let url = format!("postgres://postgres:cie@127.0.0.1:{host_port}/postgres");
        for _ in 0..60 {
            if let Ok(pool) = PgPool::connect(&url).await {
                migrate(&pool).await?;
                return Ok(Self {
                    pool,
                    container: Some(container),
                });
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err("postgres did not become ready in 30 seconds".into())
    }
}

impl Drop for EphemeralPg {
    fn drop(&mut self) {
        if let Some(id) = &self.container {
            let _ = Command::new("docker").args(["rm", "-f", id]).output();
        }
    }
}

pub fn scope(name: &str) -> TenantScope {
    let tenant = derive_tenant_id(&format!("{name}-tenant"));
    let project = derive_project_id(&tenant, &format!("{name}-project"));
    TenantScope::new(tenant, project)
}

/// Ingests a directory and returns its revision and files.
pub async fn ingest(
    db: &EphemeralPg,
    s: &TenantScope,
    root: &Path,
) -> Result<(RevisionId, Vec<(String, Vec<u8>)>), Box<dyn std::error::Error>> {
    let blobs = tempfile::tempdir()?;
    ingest_into(db, s, root, &TestBlobStore::new(blobs.path())).await
}

/// The same, keeping the file contents in `blobs`.
pub async fn ingest_into(
    db: &EphemeralPg,
    s: &TenantScope,
    root: &Path,
    blobs: &TestBlobStore,
) -> Result<(RevisionId, Vec<(String, Vec<u8>)>), Box<dyn std::error::Error>> {
    let source = SourceRef::LocalFilesystem {
        name: "project".into(),
        root: root.to_path_buf(),
        workspace_id: "project".into(),
    };
    let changes = LocalFilesystemConnector::default()
        .collect(s, &source)
        .await?;
    let store = Arc::new(PostgresIngestionStore::new(db.pool.clone()));
    let ingestor = Ingestor::new(store, Arc::new(blobs.clone()));
    let revision = ingestor.ingest(s, &changes).await?.revision.revision_id;
    let files = changes.files.into_iter().map(|f| (f.path, f.bytes));
    Ok((revision, files.collect()))
}
