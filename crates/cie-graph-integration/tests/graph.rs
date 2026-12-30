//! Phase 2 end-to-end PostgreSQL graph persistence integration test
//! (dedicated integration-test crate; no production adapter depends on it).

use cie_core::ids::{
    canonical_evidence_ref, derive_artifact_id, derive_evidence_id, derive_project_id,
    derive_relationship_id, derive_tenant_id,
};
use cie_core::{
    EvidenceGrade, EvidenceRef, ExtractionBatch, ProducerRef, RelationshipKind, RuntimeMode,
    TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_graph::{
    GraphStore, PostgresGraphStore, PostgresIngestionStore, filter_relationships, migrate,
};
use cie_ingestion::{
    BlobStore, BlobWrite, IngestionError, Ingestor, LocalFilesystemConnector, SourceConnector,
    SourceRef, content_hash,
};
use cie_parsing::{ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
struct TestBlobStore {
    root: PathBuf,
}

impl TestBlobStore {
    fn new(root: impl Into<PathBuf>) -> Self {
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

fn scope(name: &str) -> TenantScope {
    let tenant = derive_tenant_id(&format!("{name}-tenant"));
    let project = derive_project_id(&tenant, &format!("{name}-project"));
    TenantScope::new(tenant, project)
}

#[tokio::test]
async fn phase2_graph_persistence_is_deterministic_and_idempotent()
-> Result<(), Box<dyn std::error::Error>> {
    let db = EphemeralPg::start().await?;
    let s = scope("phase2-walkdir");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let change_set = LocalFilesystemConnector::default()
        .collect(
            &s,
            &SourceRef::LocalFilesystem {
                name: "walkdir-2.5.0".into(),
                root,
                workspace_id: "walkdir-phase2".into(),
            },
        )
        .await?;
    let blob_root = tempfile::tempdir()?;
    let ingestion = Arc::new(PostgresIngestionStore::new(db.pool.clone()));
    let ingestor = Ingestor::new(ingestion, Arc::new(TestBlobStore::new(blob_root.path())));
    let outcome = ingestor.ingest(&s, &change_set).await?;
    let revision = outcome.revision.revision_id;

    let ctx = ExtractionContext::new(s.clone(), revision.clone(), "walkdir");
    let adapter = RustAdapter::default();
    let mut merged = ExtractionBatch::new();
    let mut entities: BTreeMap<String, cie_core::Entity> = BTreeMap::new();
    let mut relationships: BTreeMap<String, cie_core::Relationship> = BTreeMap::new();
    let mut evidence: BTreeMap<String, cie_core::Evidence> = BTreeMap::new();
    let mut parsed = 0usize;
    let mut degraded = Vec::new();
    for file in &change_set.files {
        if !file.path.ends_with(".rs") {
            continue;
        }
        let hash = content_hash(&file.bytes);
        let source = SourceArtifact {
            id: derive_artifact_id(&s.project_id, &file.path, &hash),
            project_relative_path: file.path.clone(),
            content_hash: hash,
            bytes: file.bytes.clone(),
            language: cie_core::Language::rust(),
        };
        let out = adapter.extract(&source, &ctx)?;
        if out.degraded {
            degraded.push(format!("{}: {}", file.path, out.errors.join("; ")));
        }
        parsed += 1;
        for e in out.batch.entities {
            entities.insert(e.key.as_str().to_owned(), e);
        }
        for r in out.batch.relationships {
            relationships.insert(r.id.as_str().to_owned(), r);
        }
        for e in out.batch.evidence {
            evidence.insert(e.id.as_str().to_owned(), e);
        }
    }
    merged.entities = entities.into_values().collect();
    merged.relationships = relationships.into_values().collect();
    merged.evidence = evidence.into_values().collect();
    assert!(parsed >= 8, "expected walkdir Rust sources, got {parsed}");

    let graph = PostgresGraphStore::new(db.pool.clone());
    let first = graph.commit_extraction(&s, &revision, &merged).await?;
    let second = graph.commit_extraction(&s, &revision, &merged).await?;
    eprintln!(
        "graph commit: parsed_files={} degraded_files={} entities={} relationships={} evidence={} new_rows={} recommit_new_rows={}",
        parsed,
        degraded.len(),
        merged.entities.len(),
        merged.relationships.len(),
        merged.evidence.len(),
        first.total_new_rows(),
        second.total_new_rows()
    );
    eprintln!("degraded={degraded:?}");
    assert_eq!(first.new_entities, merged.entities.len() as u64);
    assert_eq!(first.new_relationships, merged.relationships.len() as u64);
    assert_eq!(first.new_evidence, merged.evidence.len() as u64);
    assert_eq!(second.total_new_rows(), 0, "re-commit must be a no-op");

    let loaded_entities = graph.load_entities(&s, &revision).await?;
    let loaded_rels = graph.load_relationships(&s, &revision).await?;
    let loaded_ev = graph.load_evidence(&s, &revision).await?;
    assert_eq!(loaded_entities.len(), merged.entities.len());
    assert_eq!(loaded_rels.len(), merged.relationships.len());
    assert_eq!(loaded_ev.len(), merged.evidence.len());
    assert!(loaded_entities.iter().all(|e| e.location.is_some()));
    assert!(loaded_rels.iter().all(|r| !r.evidence.is_empty()));
    assert!(
        loaded_ev
            .iter()
            .all(|e| e.static_grade == Some(EvidenceGrade::Structural))
    );
    assert_eq!(
        filter_relationships(
            &loaded_rels,
            &loaded_ev,
            EvidenceGrade::Structural,
            RuntimeMode::Exclude
        )
        .len(),
        loaded_rels.len()
    );
    assert!(
        filter_relationships(
            &loaded_rels,
            &loaded_ev,
            EvidenceGrade::Verified,
            RuntimeMode::Exclude
        )
        .is_empty()
    );

    let readiness: String = sqlx::query_scalar(
        "SELECT readiness FROM revision WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(s.tenant_id.as_str())
    .bind(s.project_id.as_str())
    .bind(revision.as_str())
    .fetch_one(&db.pool)
    .await?;
    assert_eq!(readiness, "syntax_ready");
    let other = scope("phase2-other-tenant");
    assert!(graph.load_entities(&other, &revision).await?.is_empty());
    assert!(
        graph
            .load_relationships(&other, &revision)
            .await?
            .is_empty()
    );

    let bad = ExtractionBatch {
        relationships: vec![cie_core::Relationship {
            id: cie_core::RelationshipId::from_raw("bad"),
            kind: cie_core::RelationshipKind::Contains,
            source: loaded_entities[0].key.clone(),
            target: loaded_entities[0].key.clone(),
            attrs: Default::default(),
            valid: cie_core::RevisionRange::open_from(0),
            evidence: vec![],
        }],
        ..Default::default()
    };
    assert!(graph.commit_extraction(&s, &revision, &bad).await.is_err());
    assert_eq!(
        graph.load_entities(&s, &revision).await?.len(),
        loaded_entities.len()
    );
    Ok(())
}

/// Commits one `walkdir::Widget::open` revision and returns its extraction.
async fn commit_source(
    db: &EphemeralPg,
    graph: &PostgresGraphStore,
    s: &TenantScope,
    src: &str,
) -> Result<(cie_core::RevisionId, ExtractionBatch), Box<dyn std::error::Error>> {
    let source_dir = tempfile::tempdir()?;
    std::fs::create_dir(source_dir.path().join("src"))?;
    std::fs::write(source_dir.path().join("src/lib.rs"), src)?;
    let change_set = LocalFilesystemConnector::default()
        .collect(
            s,
            &SourceRef::LocalFilesystem {
                name: "widget".into(),
                root: source_dir.path().to_path_buf(),
                workspace_id: "widget".into(),
            },
        )
        .await?;
    let blobs = tempfile::tempdir()?;
    let revision = Ingestor::new(
        Arc::new(PostgresIngestionStore::new(db.pool.clone())),
        Arc::new(TestBlobStore::new(blobs.path())),
    )
    .ingest(s, &change_set)
    .await?
    .revision
    .revision_id;
    let hash = content_hash(src.as_bytes());
    let source = SourceArtifact {
        id: derive_artifact_id(&s.project_id, "src/lib.rs", &hash),
        project_relative_path: "src/lib.rs".into(),
        content_hash: hash,
        bytes: src.as_bytes().to_vec(),
        language: cie_core::Language::rust(),
    };
    let ctx = ExtractionContext::new(s.clone(), revision.clone(), "widget");
    let batch = RustAdapter::default().extract(&source, &ctx)?.batch;
    graph.commit_extraction(s, &revision, &batch).await?;
    Ok((revision, batch))
}

#[tokio::test]
async fn facts_are_versioned_and_only_registered_verifiers_emit_verified()
-> Result<(), Box<dyn std::error::Error>> {
    let db = EphemeralPg::start().await?;
    let s = scope("versioned-facts");
    let scip = ProducerRef::new("test-scip", "1");
    let graph = PostgresGraphStore::with_producers(
        db.pool.clone(),
        vec![ProducerRegistration::new(
            scip.clone(),
            EvidenceGrade::Verified,
            true,
        )],
    );
    let (first, _) = commit_source(&db, &graph, &s, "fn f(a: u8) {}\nfn g() { f(1) }\n").await?;
    let (second, batch) = commit_source(
        &db,
        &graph,
        &s,
        "fn f(a: u8, b: u8) {}\nfn g() { f(1, 2) }\n",
    )
    .await?;
    assert_ne!(first, second);

    let find = |entities: &[cie_core::Entity], name: &str| {
        entities
            .iter()
            .find(|e| e.qualified_name == name)
            .cloned()
            .expect("entity")
    };
    // `g` changed its body only; its key and signature are the same.
    let g_first = find(&graph.load_entities(&s, &first).await?, "widget::g");
    let g_second = find(&graph.load_entities(&s, &second).await?, "widget::g");
    assert_eq!(g_first.key, g_second.key);
    assert!(g_first.content_hash.is_some() && g_second.content_hash.is_some());
    assert_ne!(g_first.content_hash, g_second.content_hash);

    // Each revision keeps its own signature.
    for (revision, signature) in [
        (&first, "fn f(a: u8) {}"),
        (&second, "fn f(a: u8, b: u8) {}"),
    ] {
        let f = find(&graph.load_entities(&s, revision).await?, "widget::f");
        assert_eq!(f.signature.as_deref(), Some(signature));
        // Relationships only cite evidence of the revision they are read at.
        let known: Vec<_> = graph
            .load_evidence(&s, revision)
            .await?
            .into_iter()
            .map(|e| e.id)
            .collect();
        for r in graph.load_relationships(&s, revision).await? {
            assert!(!r.evidence.is_empty());
            assert!(r.evidence.iter().all(|id| known.contains(id)));
        }
    }

    // A semantic pass adds a symbol and a Verified edge to the same entities.
    let f = cie_core::Entity {
        symbol: Some(cie_core::SymbolId::new("test cargo widget 0.1.0 f().")),
        ..find(&batch.entities, "widget::f")
    };
    let g = find(&batch.entities, "widget::g");
    let semantic = |revision: &cie_core::RevisionId, note: &str| {
        let reference = EvidenceRef::IndexRecord {
            locator: "g->f".into(),
        };
        let evidence = cie_core::Evidence {
            id: derive_evidence_id(
                &scip.name,
                &scip.version,
                revision,
                &canonical_evidence_ref(&reference),
            ),
            method: cie_core::EvidenceMethod::SemanticIndex,
            static_grade: Some(EvidenceGrade::Verified),
            confidence: None,
            producer: scip.clone(),
            revision: revision.clone(),
            reference,
        };
        ExtractionBatch {
            entities: vec![f.clone(), g.clone()],
            relationships: vec![cie_core::Relationship {
                id: derive_relationship_id("CALLS", &g.key, &f.key, None),
                kind: RelationshipKind::Calls,
                source: g.key.clone(),
                target: f.key.clone(),
                attrs: [("note".to_owned(), note.into())].into(),
                valid: cie_core::RevisionRange::open_from(0),
                evidence: vec![evidence.id.clone()],
            }],
            evidence: vec![evidence],
        }
    };
    let batch = semantic(&second, "second");
    assert!(
        PostgresGraphStore::new(db.pool.clone())
            .commit_extraction(&s, &second, &batch)
            .await
            .is_err(),
        "an unregistered producer must not emit Verified"
    );
    let stats = graph.commit_extraction(&s, &second, &batch).await?;
    assert_eq!((stats.new_entities, stats.new_entity_versions), (0, 0));
    assert_eq!(stats.new_relationships, 1);
    let loaded = find(&graph.load_entities(&s, &second).await?, "widget::f");
    assert_eq!(loaded.symbol, f.symbol);
    assert_eq!(loaded.signature.as_deref(), Some("fn f(a: u8, b: u8) {}"));
    let earlier = find(&graph.load_entities(&s, &first).await?, "widget::f");
    assert_eq!(earlier.symbol, None, "earlier revisions are unchanged");
    assert_eq!(
        graph
            .commit_extraction(&s, &second, &batch)
            .await?
            .total_new_rows(),
        0
    );

    // Attributes are per revision too.
    graph
        .commit_extraction(&s, &first, &semantic(&first, "first"))
        .await?;
    for (revision, note) in [(&first, "first"), (&second, "second")] {
        let relationships = graph.load_relationships(&s, revision).await?;
        let evidence = graph.load_evidence(&s, revision).await?;
        let verified = filter_relationships(
            &relationships,
            &evidence,
            EvidenceGrade::Verified,
            RuntimeMode::Exclude,
        );
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].attrs["note"], note);
    }
    Ok(())
}
