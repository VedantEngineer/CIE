//! Bounded traversal against PostgreSQL: rules, limits and early latency numbers.

mod common;

use cie_core::ids::{
    canonical_evidence_ref, derive_entity_key, derive_evidence_id, derive_relationship_id,
};
use cie_core::{
    Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceMethod,
    EvidenceRef, ExtractionBatch, IndexCoverage, PackageCoverage, ProducerRef, Relationship,
    RelationshipKind, RevisionId, RevisionRange, SemanticCoverage, SymbolId, TenantScope,
};
use cie_graph::{
    Direction, GRAPH_MODEL_VERSION, GraphError, GraphStore, PostgresGraphStore, Traversal,
    TraversalLimit, TraversalLimits, TraversalRequest,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use common::db::{EphemeralPg, ingest, scope};
use common::{Project, registrations};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
use EvidenceGrade::{Inferred, Verified};

fn key(s: &TenantScope, name: &str) -> EntityKey {
    derive_entity_key(&s.project_id, "function", name)
}

fn indexer() -> ProducerRef {
    ProducerRef::new("test-indexer", "1")
}

/// Functions named by the edges, connected by calls.
fn calls(
    s: &TenantScope,
    revision: &RevisionId,
    edges: &[(&str, &str, EvidenceGrade)],
) -> ExtractionBatch {
    let valid = RevisionRange::open_from(0);
    let names: BTreeSet<&str> = edges.iter().flat_map(|(a, b, _)| [*a, *b]).collect();
    let mut batch = ExtractionBatch::new();
    batch.entities = names
        .into_iter()
        .map(|name| Entity {
            key: key(s, name),
            kind: EntityKind::Function,
            name: name.into(),
            qualified_name: name.into(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
            valid,
        })
        .collect();
    for (source, target, grade) in edges {
        let (producer, method) = if *grade == Verified {
            (indexer(), EvidenceMethod::SemanticIndex)
        } else {
            (ProducerRef::new("guess", "1"), EvidenceMethod::Heuristic)
        };
        let reference = EvidenceRef::IndexRecord {
            locator: format!("{source}->{target}"),
        };
        let evidence = derive_evidence_id(
            &producer.name,
            &producer.version,
            revision,
            &canonical_evidence_ref(&reference),
        );
        let (from, to) = (key(s, source), key(s, target));
        batch.relationships.push(Relationship {
            id: derive_relationship_id("CALLS", &from, &to, None),
            kind: RelationshipKind::Calls,
            source: from,
            target: to,
            attrs: Attributes::new(),
            valid,
            evidence: vec![evidence.clone()],
        });
        batch.evidence.push(Evidence {
            id: evidence,
            method,
            static_grade: Some(*grade),
            confidence: None,
            producer,
            revision: revision.clone(),
            reference,
        });
    }
    batch
}

/// `name@depth`, sorted.
fn nodes(s: &TenantScope, all: &[&str], found: &Traversal) -> Vec<String> {
    let mut out: Vec<String> = found
        .nodes
        .iter()
        .map(|n| {
            let name = all.iter().find(|name| key(s, name) == n.key);
            format!("{}@{}", name.expect("known entity"), n.depth)
        })
        .collect();
    out.sort();
    out
}

async fn revision_of(db: &EphemeralPg, s: &TenantScope, source: &str) -> TestResult<RevisionId> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("lib.rs"), source)?;
    Ok(ingest(db, s, dir.path()).await?.0)
}

#[tokio::test]
async fn traversal_follows_the_rules_and_reports_every_limit() -> TestResult {
    let db = EphemeralPg::start().await?;
    let s = scope("traversal");
    let revision = revision_of(&db, &s, "fn a() {}").await?;
    let store = PostgresGraphStore::with_producers(db.pool.clone(), registrations(indexer()));
    // A cycle a -> b -> c -> a, a chain c -> d -> e, and a guess a -> x.
    let batch = calls(
        &s,
        &revision,
        &[
            ("a", "b", Verified),
            ("b", "c", Verified),
            ("c", "a", Verified),
            ("c", "d", Verified),
            ("d", "e", Verified),
            ("a", "x", Inferred),
        ],
    );
    store.commit_extraction(&s, &revision, &batch).await?;
    let all = ["a", "b", "c", "d", "e", "x"];
    let limits = |max_depth, max_fan_out, max_nodes| TraversalLimits {
        max_depth,
        max_fan_out,
        max_nodes,
        timeout: Duration::from_secs(20),
    };
    let from = |start: &str, limits: TraversalLimits| TraversalRequest {
        start: vec![key(&s, start)],
        limits,
        ..Default::default()
    };
    let hit = |t: &Traversal| t.limits_hit.iter().copied().collect::<Vec<_>>();

    // Without known coverage, nothing found is not the same as nothing there.
    let everything = from("a", limits(9, 9, 99));
    let found = store.traverse(&s, &revision, &everything).await?;
    assert_eq!(found.coverage, SemanticCoverage::Unknown);
    assert!(!found.is_complete() && !found.truncated());
    let mut contained = everything.clone();
    contained.kinds = vec![RelationshipKind::Contains];
    let found = store.traverse(&s, &revision, &contained).await?;
    assert!(found.is_complete(), "CONTAINS does not need the index");
    assert_eq!(store.load_coverage(&s, &revision).await?, None);

    let partial = IndexCoverage {
        packages: vec![PackageCoverage {
            directory: "sub".into(),
            files: 2,
            indexed_files: 1,
        }],
        unindexed_files: vec!["sub/a.rs".into()],
        unresolved_calls: 3,
    };
    store.commit_coverage(&s, &revision, &partial).await?;
    assert_eq!(store.load_coverage(&s, &revision).await?, Some(partial));
    let found = store.traverse(&s, &revision, &everything).await?;
    let expected = SemanticCoverage::Partial {
        unindexed_files: 1,
        unresolved_calls: 3,
    };
    assert_eq!(found.coverage, expected);
    assert!(!found.is_complete());
    let complete = IndexCoverage::default();
    store.commit_coverage(&s, &revision, &complete).await?;
    assert_eq!(store.load_coverage(&s, &revision).await?, Some(complete));

    // A guess is returned only on request.
    let found = store.traverse(&s, &revision, &everything).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0", "b@1", "c@2", "d@3", "e@4"]);
    assert!(found.is_complete());

    let mut guesses = from("a", limits(9, 9, 99));
    guesses.min_grade = Inferred;
    let full = store.traverse(&s, &revision, &guesses).await?;
    assert_eq!(
        nodes(&s, &all, &full),
        ["a@0", "b@1", "c@2", "d@3", "e@4", "x@1"]
    );
    assert_eq!(
        full.edges.len(),
        6,
        "the edge closing the cycle is reported once"
    );
    assert!(!full.truncated());

    let mut verified = from("a", limits(9, 9, 99));
    verified.min_grade = Verified;
    let found = store.traverse(&s, &revision, &verified).await?;
    assert!(!found.nodes.iter().any(|n| n.key == key(&s, "x")));
    assert!(found.edges.iter().all(|e| e.grade == Some(Verified)));

    let mut users = from("c", limits(1, 9, 99));
    users.direction = Direction::Incoming;
    let found = store.traverse(&s, &revision, &users).await?;
    assert_eq!(nodes(&s, &all, &found), ["b@1", "c@0"]);
    assert_eq!(hit(&found), [TraversalLimit::Depth]);
    users.direction = Direction::Both;
    let found = store.traverse(&s, &revision, &users).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@1", "b@1", "c@0", "d@1"]);

    let mut other_kind = from("a", limits(9, 9, 99));
    other_kind.kinds = vec![RelationshipKind::Implements];
    let found = store.traverse(&s, &revision, &other_kind).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0"]);
    assert!(!found.truncated());

    // Exactly deep enough is not truncated.
    let found = store
        .traverse(&s, &revision, &from("a", limits(4, 9, 99)))
        .await?;
    assert!(!found.truncated(), "{:?}", found.limits_hit);

    guesses.limits = limits(1, 1, 99);
    let found = store.traverse(&s, &revision, &guesses).await?;
    assert_eq!(
        nodes(&s, &all, &found),
        ["a@0", "b@1"],
        "the best grade is kept"
    );
    assert_eq!(hit(&found), [TraversalLimit::Depth, TraversalLimit::FanOut]);

    let found = store
        .traverse(&s, &revision, &from("a", limits(9, 9, 2)))
        .await?;
    assert_eq!(found.nodes.len(), 2);
    assert_eq!(hit(&found), [TraversalLimit::Nodes]);
    let kept: BTreeSet<_> = found.nodes.iter().map(|n| &n.key).collect();
    let inside =
        |e: &cie_graph::TraversedEdge| kept.contains(&e.source) && kept.contains(&e.target);
    assert!(found.edges.iter().all(inside));

    let mut no_time = from("a", limits(9, 9, 99));
    no_time.limits.timeout = Duration::ZERO;
    let found = store.traverse(&s, &revision, &no_time).await?;
    assert_eq!(hit(&found), [TraversalLimit::Timeout]);

    // Another tenant and an unknown entity find nothing.
    let request = from("a", limits(9, 9, 99));
    let found = store.traverse(&scope("other"), &revision, &request).await?;
    assert!(found.nodes.is_empty());
    let found = store
        .traverse(&s, &revision, &from("nowhere", limits(9, 9, 99)))
        .await?;
    assert!(found.nodes.is_empty() && !found.truncated());
    assert_eq!(found.missing_start, [key(&s, "nowhere")]);
    assert!(
        !found.is_complete(),
        "an unknown entity is not an empty answer"
    );

    // A later revision without `c` must not lead through it.
    let later = revision_of(&db, &s, "fn a() { }").await?;
    let batch = calls(&s, &later, &[("a", "b", Verified), ("d", "e", Verified)]);
    store.commit_extraction(&s, &later, &batch).await?;
    let found = store.traverse(&s, &later, &request).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0", "b@1"]);
    Ok(())
}

#[tokio::test]
async fn a_stale_index_answers_nothing_until_it_is_indexed_again() -> TestResult {
    let db = EphemeralPg::start().await?;
    let s = scope("stale");
    let revision = revision_of(&db, &s, "fn a() {}").await?;
    let store = PostgresGraphStore::with_producers(db.pool.clone(), registrations(indexer()));
    let old = calls(
        &s,
        &revision,
        &[("a", "gone", Verified), ("a", "b", Verified)],
    );
    store.commit_extraction(&s, &revision, &old).await?;
    let coverage = IndexCoverage::default();
    store.commit_coverage(&s, &revision, &coverage).await?;
    let other = revision_of(&db, &s, "fn a() { }").await?;
    store
        .commit_extraction(&s, &other, &calls(&s, &other, &[("a", "gone", Verified)]))
        .await?;
    assert!(!store.discard_index(&s, &revision).await?, "not stale");
    assert_eq!(store.load_entities(&s, &revision).await?.len(), 3);

    // As left by the migration, and as an index of some other version.
    for model in [None, Some(GRAPH_MODEL_VERSION + 1)] {
        let mark = "UPDATE revision SET graph_model = $1 WHERE revision_id = $2";
        let mark = sqlx::query(mark).bind(model).bind(revision.as_str());
        mark.execute(&db.pool).await?;
        let request = TraversalRequest::default();
        let errors = [
            store.load_entities(&s, &revision).await.err(),
            store.load_relationships(&s, &revision).await.err(),
            store.load_evidence(&s, &revision).await.err(),
            store.load_coverage(&s, &revision).await.err(),
            store.traverse(&s, &revision, &request).await.err(),
            store.commit_extraction(&s, &revision, &old).await.err(),
            store.commit_coverage(&s, &revision, &coverage).await.err(),
        ];
        for error in errors {
            assert!(
                matches!(error, Some(GraphError::StaleIndex(_))),
                "{error:?}"
            );
        }
    }

    assert!(store.discard_index(&s, &revision).await?);
    assert!(store.load_entities(&s, &revision).await?.is_empty());
    assert!(store.load_evidence(&s, &revision).await?.is_empty());
    assert_eq!(store.load_coverage(&s, &revision).await?, None);
    let new = calls(&s, &revision, &[("a", "b", Verified)]);
    store.commit_extraction(&s, &revision, &new).await?;
    assert_eq!(store.load_entities(&s, &revision).await?.len(), 2);
    let loaded = store.load_relationships(&s, &revision).await?;
    assert_eq!(loaded, new.relationships);
    // The other revision is untouched.
    assert_eq!(store.load_relationships(&s, &other).await?.len(), 1);
    assert_eq!(store.load_entities(&s, &other).await?.len(), 2);
    Ok(())
}

/// Rows are sent in groups, so a batch larger than one group must come back whole.
#[tokio::test]
async fn a_large_batch_is_stored_completely_and_completed_later() -> TestResult {
    let db = EphemeralPg::start().await?;
    let s = scope("large-batch");
    let revision = revision_of(&db, &s, "fn a() {}").await?;
    let store = PostgresGraphStore::with_producers(db.pool.clone(), registrations(indexer()));
    let names: Vec<String> = (0..5_300).map(|i| format!("f{i}")).collect();
    let edges: Vec<_> = names
        .windows(2)
        .enumerate()
        .map(|(i, w)| (&*w[0], &*w[1], if i % 3 == 0 { Inferred } else { Verified }))
        .collect();
    let mut batch = calls(&s, &revision, &edges);
    batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
    batch.relationships.sort_by(|a, b| a.id.cmp(&b.id));
    batch.evidence.sort_by(|a, b| a.id.cmp(&b.id));
    batch.relationships[7]
        .attrs
        .insert("candidates".into(), 2.into());
    let last = batch.entities.pop().expect("entity");
    let touches = |r: &Relationship| r.source == last.key || r.target == last.key;
    let (later, first): (Vec<_>, Vec<_>) = batch.relationships.drain(..).partition(touches);
    batch.relationships = first;
    store.commit_extraction(&s, &revision, &batch).await?;

    // A later stage adds an entity and what was not known about the others.
    batch.entities.push(last);
    batch.relationships.extend(later);
    batch.relationships.sort_by(|a, b| a.id.cmp(&b.id));
    for (i, entity) in batch.entities.iter_mut().enumerate() {
        entity.symbol = (i % 2 == 0).then(|| SymbolId(format!("s {i}")));
        entity.signature = (i % 5 == 0).then(|| format!("fn {i}()"));
    }
    store.commit_extraction(&s, &revision, &batch).await?;
    assert!(store.load_entities(&s, &revision).await? == batch.entities);
    assert!(store.load_relationships(&s, &revision).await? == batch.relationships);
    assert!(store.load_evidence(&s, &revision).await? == batch.evidence);
    let again = store.commit_extraction(&s, &revision, &batch).await?;
    assert_eq!(again.total_new_rows(), 0);
    Ok(())
}

/// Median and 95th percentile of repeated runs, after one to warm the cache.
async fn latency(
    store: &PostgresGraphStore,
    s: &TenantScope,
    revision: &RevisionId,
    label: &str,
    starts: &[EntityKey],
    request: &TraversalRequest,
) -> TestResult<Duration> {
    let (mut times, mut nodes, mut cut) = (Vec::new(), 0, 0);
    for start in starts.iter().take(1).chain(starts) {
        let mut request = request.clone();
        request.start = vec![start.clone()];
        let started = Instant::now();
        let found = store.traverse(s, revision, &request).await?;
        times.push(started.elapsed());
        nodes += found.nodes.len();
        cut += usize::from(found.truncated());
    }
    times.remove(0);
    times.sort();
    let (p50, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
    println!(
        "{label} depth={} runs={} p50={p50:.1?} p95={p95:.1?} mean_nodes={} truncated={cut}",
        request.limits.max_depth,
        times.len(),
        nodes / (times.len() + 1),
    );
    Ok(p95)
}

/// 20,000 functions with 5 calls each, written directly to save time.
async fn synthetic(db: &EphemeralPg, s: &TenantScope, revision: &RevisionId) -> TestResult {
    let statements = [
        "INSERT INTO entity (tenant_id, project_id, entity_key, kind, name, qualified_name) \
         SELECT $1, $2, 'n' || i, 'function', 'n' || i, 'n' || i FROM generate_series(0, 19999) i \
         WHERE $3::text IS NOT NULL",
        "INSERT INTO entity_version (tenant_id, project_id, entity_key, revision_id, valid_from) \
         SELECT $1, $2, 'n' || i, $3, 0 FROM generate_series(0, 19999) i",
        // Spread by multiplication: repeatable, without clusters.
        "INSERT INTO relationship (tenant_id, project_id, relationship_id, kind, \
                                   source_entity_key, target_entity_key, valid_from) \
         SELECT $1, $2, 'r' || i || '_' || j, 'CALLS', 'n' || i, \
                'n' || ((i::bigint * 7919 + j * 104729 + 1) % 20000), 0 \
         FROM generate_series(0, 19999) i, generate_series(1, 5) j WHERE $3::text IS NOT NULL",
        "INSERT INTO relationship_version (tenant_id, project_id, relationship_id, revision_id, valid_from) \
         SELECT $1, $2, 'r' || i || '_' || j, $3, 0 \
         FROM generate_series(0, 19999) i, generate_series(1, 5) j",
        "INSERT INTO evidence (tenant_id, project_id, evidence_id, method, static_grade, producer_name, \
                               producer_version, revision_id, reference_locator, reference_json) \
         SELECT $1, $2, 'r' || i || '_' || j, 'semantic_index', 'verified', 'p', '1', $3, '', '{}' \
         FROM generate_series(0, 19999) i, generate_series(1, 5) j",
        "INSERT INTO relationship_evidence (tenant_id, project_id, relationship_id, evidence_id) \
         SELECT $1, $2, 'r' || i || '_' || j, 'r' || i || '_' || j \
         FROM generate_series(0, 19999) i, generate_series(1, 5) j WHERE $3::text IS NOT NULL",
    ];
    let started = Instant::now();
    let mut tx = db.pool.begin().await?;
    // The rows are consistent by construction; checking 600,000 references takes
    // minutes. Only this transaction is affected.
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await?;
    for statement in statements {
        sqlx::query(statement)
            .bind(s.tenant_id.as_str())
            .bind(s.project_id.as_str())
            .bind(revision.as_str())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    sqlx::query("ANALYZE").execute(&db.pool).await?;
    println!("synthetic graph written in {:?}", started.elapsed());
    Ok(())
}

#[tokio::test]
async fn traversal_latency_on_walkdir_and_a_larger_graph() -> TestResult {
    let db = EphemeralPg::start().await?;
    let request = |max_depth| TraversalRequest {
        direction: Direction::Both,
        limits: TraversalLimits {
            max_depth,
            timeout: Duration::from_secs(20),
            ..Default::default()
        },
        ..Default::default()
    };

    let s = scope("latency-synthetic");
    let revision = revision_of(&db, &s, "fn big() {}").await?;
    synthetic(&db, &s, &revision).await?;
    let store = PostgresGraphStore::new(db.pool.clone());
    let starts: Vec<_> = (0..50)
        .map(|i| EntityKey::from_raw(format!("n{}", i * 397)))
        .collect();
    for depth in 1..=4 {
        let label = "synthetic (20k functions, 100k calls)";
        latency(&store, &s, &revision, label, &starts, &request(depth)).await?;
    }

    // The whole path: ingest, parse, index, resolve, store, traverse.
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    let Ok(provider) = RustAnalyzerProvider::detect(program, ProcessLimits::default()) else {
        println!("walkdir part skipped: rust-analyzer is not available");
        return Ok(());
    };
    let s = scope("latency-walkdir");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let (revision, files) = ingest(&db, &s, &root).await?;
    let is_code = |path: &str| {
        ["src/", "walkdir-list/", "Cargo.toml"]
            .iter()
            .any(|p| path.starts_with(p))
    };
    let files = files
        .into_iter()
        .filter(|(path, _)| is_code(path))
        .collect();
    let project = Project::at(s.clone(), revision.clone(), files);
    let out = project.with_input(|i| provider.analyze(&project.project_files(), i))?;
    let batch = project.combined(&out.batch);
    let store = PostgresGraphStore::with_producers(db.pool.clone(), registrations(provider.id()));
    let started = Instant::now();
    let first = store.commit_extraction(&s, &revision, &batch).await?;
    println!(
        "walkdir commit={:?} new_rows={}",
        started.elapsed(),
        first.total_new_rows()
    );
    let again = store.commit_extraction(&s, &revision, &batch).await?;
    assert_eq!(again.total_new_rows(), 0, "a repeated commit adds nothing");
    let loaded = store.load_entities(&s, &revision).await?;
    assert!(
        loaded.iter().any(|e| e.symbol.is_some()),
        "symbols are stored"
    );

    let starts: Vec<_> = loaded.iter().take(50).map(|e| e.key.clone()).collect();
    for depth in 1..=4 {
        latency(&store, &s, &revision, "walkdir", &starts, &request(depth)).await?;
    }
    // What is affected by changing `Error::from_path`?
    let subject = loaded
        .iter()
        .find(|e| e.qualified_name == "walkdir::error::Error::from_path");
    let mut impact = request(3);
    impact.start = vec![subject.expect("function").key.clone()];
    impact.direction = Direction::Incoming;
    impact.kinds = vec![RelationshipKind::Calls];
    impact.min_grade = Verified;
    let found = store.traverse(&s, &revision, &impact).await?;
    let next = loaded
        .iter()
        .find(|e| e.qualified_name == "walkdir::IntoIter::<Iterator>::next");
    let next = &next.expect("function").key;
    assert!(found.nodes.iter().any(|n| n.key == *next && n.depth == 1));
    Ok(())
}
