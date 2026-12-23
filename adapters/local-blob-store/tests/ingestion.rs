use cie_core::{ProjectId, TenantId, TenantScope};
use cie_graph::{PostgresIngestionStore, migrate};
use cie_ingestion::{
    BlobStore, GitConnector, IngestRules, Ingestor, LocalFilesystemConnector, SkipReason,
    SourceConnector, SourceRef, content_hash,
};
use cie_local_blob_store::LocalBlobStore;
use sqlx::{PgPool, Row};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

struct EphemeralPg {
    pool: PgPool,
    container: Option<String>,
}

impl EphemeralPg {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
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
        let host_port = mapping
            .rsplit(':')
            .next()
            .ok_or("invalid docker port mapping")?;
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

fn scope(name: &str) -> TenantScope {
    TenantScope::new(
        TenantId::from_hash(blake3::hash(format!("{name}-tenant").as_bytes())),
        ProjectId::from_hash(blake3::hash(format!("{name}-project").as_bytes())),
    )
}

async fn count(
    pool: &PgPool,
    table: &str,
    s: &TenantScope,
) -> Result<i64, Box<dyn std::error::Error>> {
    let query = match table {
        "artifact" => "SELECT COUNT(*) FROM artifact WHERE tenant_id = $1 AND project_id = $2",
        "artifact_blob" => {
            "SELECT COUNT(*) FROM artifact_blob WHERE tenant_id = $1 AND project_id = $2"
        }
        "revision_manifest" => {
            "SELECT COUNT(*) FROM revision_manifest WHERE tenant_id = $1 AND project_id = $2"
        }
        "revision" => "SELECT COUNT(*) FROM revision WHERE tenant_id = $1 AND project_id = $2",
        "revision_skip" => {
            "SELECT COUNT(*) FROM revision_skip WHERE tenant_id = $1 AND project_id = $2"
        }
        other => return Err(format!("unsupported table: {other}").into()),
    };
    Ok(sqlx::query_scalar(query)
        .bind(s.tenant_id.as_str())
        .bind(s.project_id.as_str())
        .fetch_one(pool)
        .await?)
}

fn git(args: &[&str], dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new("git").args(args).current_dir(dir).output()?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

#[tokio::test]
async fn local_filesystem_ingest_is_idempotent_and_shares_blobs()
-> Result<(), Box<dyn std::error::Error>> {
    let db = EphemeralPg::start().await?;
    let s = scope("local-ingest");
    let tree = tempfile::tempdir()?;
    let blob_root = tempfile::tempdir()?;

    let shared = b"shared payload";
    std::fs::write(tree.path().join("a.txt"), shared)?;
    std::fs::write(tree.path().join("b.txt"), shared)?;
    std::fs::write(tree.path().join(".env"), b"SECRET=1")?;
    std::fs::create_dir_all(tree.path().join("target"))?;
    std::fs::write(tree.path().join("target/ignored.rs"), b"ignored")?;
    std::fs::write(tree.path().join("large.txt"), vec![b'x'; 64])?;

    let rules = IngestRules {
        max_file_bytes: 32,
        ..IngestRules::default()
    };
    let connector = LocalFilesystemConnector::new(rules.clone());
    let source = SourceRef::LocalFilesystem {
        name: "local-tree".into(),
        root: tree.path().to_path_buf(),
        workspace_id: "ws-1".into(),
    };
    let change_set = connector.collect(&s, &source).await?;
    assert_eq!(change_set.files.len(), 2);
    assert!(
        change_set
            .skipped
            .iter()
            .any(|f| f.path == ".env" && f.reason == SkipReason::SecretPath)
    );
    assert!(
        change_set
            .skipped
            .iter()
            .any(|f| f.path == "target/ignored.rs")
    );
    assert!(
        change_set
            .skipped
            .iter()
            .any(|f| f.path == "large.txt" && f.reason == SkipReason::TooLarge)
    );

    let blobs = Arc::new(LocalBlobStore::new(blob_root.path()));
    let store = Arc::new(PostgresIngestionStore::new(db.pool.clone()));
    let ingestor = Ingestor::with_rules(store.clone(), blobs.clone(), rules.clone());
    let first = ingestor.ingest(&s, &change_set).await?;
    assert!(first.created_revision);
    assert_eq!(first.new_blob_rows, 1, "identical bytes share one blob row");
    assert_eq!(first.new_artifact_rows, 2, "two paths are two artifacts");
    assert_eq!(first.new_manifest_rows, 2);
    assert_eq!(
        first.new_skip_rows, 3,
        "skipped files are persisted per revision"
    );

    let second = ingestor.ingest(&s, &change_set).await?;
    assert!(second.is_noop(), "re-ingest must write no rows: {second:?}");
    assert_eq!(second.revision.revision_id, first.revision.revision_id);

    assert_eq!(count(&db.pool, "artifact", &s).await?, 2);
    assert_eq!(count(&db.pool, "artifact_blob", &s).await?, 1);
    assert_eq!(count(&db.pool, "revision_manifest", &s).await?, 2);
    assert_eq!(count(&db.pool, "revision", &s).await?, 1);
    assert_eq!(count(&db.pool, "revision_skip", &s).await?, 3);

    let hash = content_hash(shared);
    assert!(blobs.get(&s, &hash).await?.is_some());
    assert!(
        blob_root
            .path()
            .join(s.tenant_id.as_str())
            .join(s.project_id.as_str())
            .join(hash)
            .is_file()
    );

    // A changed tree produces a delta against the previous revision.
    std::fs::write(tree.path().join("a.txt"), b"changed payload")?;
    std::fs::remove_file(tree.path().join("b.txt"))?;
    std::fs::write(tree.path().join("c.txt"), b"new payload")?;
    let changed_source = SourceRef::LocalFilesystem {
        name: "local-tree".into(),
        root: tree.path().to_path_buf(),
        workspace_id: "ws-2".into(),
    };
    let changed_set = connector.collect(&s, &changed_source).await?;
    let changed = ingestor.ingest(&s, &changed_set).await?;
    assert!(changed.created_revision);
    assert_eq!(changed.new_manifest_rows, 3, "modified + added + removed");
    assert_eq!(changed.new_artifact_rows, 2);
    assert_eq!(changed.new_blob_rows, 2);
    assert_ne!(changed.revision.revision_id, first.revision.revision_id);

    let base: Option<String> = sqlx::query_scalar(
        "SELECT base_revision_id FROM revision WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(s.tenant_id.as_str())
    .bind(s.project_id.as_str())
    .bind(changed.revision.revision_id.as_str())
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(base.as_deref(), Some(first.revision.revision_id.as_str()));

    let kinds: Vec<String> = sqlx::query(
        "SELECT change_kind FROM revision_manifest WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 ORDER BY path",
    )
    .bind(s.tenant_id.as_str())
    .bind(s.project_id.as_str())
    .bind(changed.revision.revision_id.as_str())
    .fetch_all(&db.pool)
    .await?
    .into_iter()
    .map(|row| row.get(0))
    .collect();
    assert_eq!(kinds, vec!["modified", "removed", "added"]);

    Ok(())
}

#[tokio::test]
async fn git_connector_ingests_vendored_benchmark_files_without_network()
-> Result<(), Box<dyn std::error::Error>> {
    let db = EphemeralPg::start().await?;
    let s = scope("git-ingest");
    let repo_dir = tempfile::tempdir()?;
    let source_tree =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    for relative in ["Cargo.toml", "src/lib.rs", "src/dent.rs", "README.md"] {
        let target = repo_dir.path().join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source_tree.join(relative), target)?;
    }
    git(&["init", "-q"], repo_dir.path())?;
    git(&["add", "."], repo_dir.path())?;
    git(
        &[
            "-c",
            "user.name=cie",
            "-c",
            "user.email=cie@example.invalid",
            "commit",
            "-q",
            "-m",
            "seed",
        ],
        repo_dir.path(),
    )?;

    let connector = GitConnector::default();
    let source = SourceRef::Git {
        name: "walkdir-seed".into(),
        path: repo_dir.path().to_path_buf(),
        rev: "HEAD".into(),
    };
    let change_set = connector.collect(&s, &source).await?;
    assert!(
        change_set
            .files
            .iter()
            .any(|file| file.path == "src/lib.rs")
    );
    assert!(
        change_set
            .files
            .iter()
            .any(|file| file.path == "src/dent.rs")
    );

    let blob_root = tempfile::tempdir()?;
    let store = Arc::new(PostgresIngestionStore::new(db.pool.clone()));
    let ingestor = Ingestor::new(store, Arc::new(LocalBlobStore::new(blob_root.path())));
    let first = ingestor.ingest(&s, &change_set).await?;
    let second = ingestor.ingest(&s, &change_set).await?;
    assert!(first.created_revision);
    assert!(second.is_noop(), "unchanged git tree must be a no-op");
    assert_eq!(second.revision.revision_id, first.revision.revision_id);
    assert_eq!(count(&db.pool, "revision", &s).await?, 1);
    assert_eq!(
        count(&db.pool, "artifact", &s).await?,
        change_set.files.len() as i64
    );
    assert_eq!(
        count(&db.pool, "revision_skip", &s).await?,
        change_set.skipped.len() as i64
    );

    Ok(())
}

#[tokio::test]
async fn walkdir_benchmark_ingest_reports_counts_and_is_noop()
-> Result<(), Box<dyn std::error::Error>> {
    let db = EphemeralPg::start().await?;
    let s = scope("walkdir-bench");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let connector = LocalFilesystemConnector::default();
    let source = SourceRef::LocalFilesystem {
        name: "walkdir-2.5.0".into(),
        root,
        workspace_id: "walkdir-snapshot".into(),
    };
    let change_set = connector.collect(&s, &source).await?;
    eprintln!(
        "walkdir benchmark: files={} skipped={}",
        change_set.files.len(),
        change_set.skipped.len()
    );
    for sfile in &change_set.skipped {
        eprintln!("  skip: {} ({})", sfile.path, sfile.reason.as_str());
    }

    let blob_root = tempfile::tempdir()?;
    let store = Arc::new(PostgresIngestionStore::new(db.pool.clone()));
    let ingestor = Ingestor::new(store, Arc::new(LocalBlobStore::new(blob_root.path())));
    let first = ingestor.ingest(&s, &change_set).await?;
    let second = ingestor.ingest(&s, &change_set).await?;

    eprintln!(
        "walkdir ingest: revision={} created={} artifacts={} blobs={} manifest={} skips={}",
        first.revision.revision_id,
        first.created_revision,
        first.new_artifact_rows,
        first.new_blob_rows,
        first.new_manifest_rows,
        first.new_skip_rows
    );
    eprintln!(
        "walkdir re-ingest: noop={} same_revision={}",
        second.is_noop(),
        second.revision.revision_id == first.revision.revision_id
    );

    assert!(first.created_revision);
    assert!(second.is_noop());
    assert_eq!(second.revision.revision_id, first.revision.revision_id);
    assert_eq!(count(&db.pool, "revision", &s).await?, 1);
    Ok(())
}
