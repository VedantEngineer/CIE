//! Bounded traversal of the project file: rules, limits and latency.

mod common;

use cie_core::ids::{
    canonical_evidence_ref, derive_entity_key, derive_evidence_id, derive_relationship_id,
};
use cie_core::{
    Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceMethod,
    EvidenceRef, ExtractionBatch, IndexCoverage, PackageCoverage, ProducerRef, Relationship,
    RelationshipKind, RevisionId, RevisionRange, RuntimeMode, SemanticCoverage, SymbolId,
    TenantScope,
};
use cie_graph::{
    Direction, Traversal, TraversalLimit, TraversalLimits, TraversalRequest, traverse_levels,
};
use cie_sqlite_store::{SqliteStore, StoreError};
use cie_sync::{Indexer, Outcome};
use common::db::scope;
use common::file::{Facts, Guesses, accept, publish, write};
use common::registrations;
use sqlx::{Connection, SqliteConnection};
use std::collections::BTreeSet;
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
    for (at, (source, target, grade)) in edges.iter().enumerate() {
        let (producer, method) = if *grade == Verified {
            (indexer(), EvidenceMethod::SemanticIndex)
        } else {
            (ProducerRef::new("guess", "1"), EvidenceMethod::Heuristic)
        };
        let reference = EvidenceRef::IndexRecord {
            locator: format!("lib.rs:{}:1", at + 1),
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

struct Setup {
    folder: tempfile::TempDir,
    store: SqliteStore,
    scope: TenantScope,
}

impl Setup {
    fn new(name: &str) -> TestResult<Self> {
        let folder = tempfile::tempdir()?;
        Ok(Self {
            store: SqliteStore::new(folder.path()),
            folder,
            scope: scope(name),
        })
    }

    async fn revision(&self, source: &str) -> TestResult<RevisionId> {
        let root = tempfile::tempdir()?;
        write(root.path(), &[("lib.rs", source)])?;
        Ok(accept(&self.store, &self.scope, root.path()).await?.0)
    }

    /// Entities go to the syntax stage and what connects them to the semantic one.
    async fn publish(
        &self,
        revision: &RevisionId,
        batch: &ExtractionBatch,
        coverage: IndexCoverage,
    ) -> TestResult {
        let mut syntax = ExtractionBatch {
            entities: batch.entities.clone(),
            ..Default::default()
        };
        syntax.entities.iter_mut().for_each(|e| e.symbol = None);
        let facts = Facts {
            syntax,
            semantic: batch.clone(),
            coverage,
            trusted: registrations(indexer()),
            ..Default::default()
        };
        publish(&self.store, &self.scope, revision, facts).await?;
        assert_eq!(self.store.check(&self.scope).await?, Vec::<String>::new());
        Ok(())
    }

    async fn traverse(
        &self,
        revision: &RevisionId,
        request: &TraversalRequest,
    ) -> TestResult<Traversal> {
        let snapshot = self.store.snapshot(&self.scope, revision).await?;
        let mut snapshot = snapshot.ok_or("not indexed")?;
        Ok(traverse_levels(&mut snapshot, request).await?)
    }

    async fn facts(&self, revision: &RevisionId) -> TestResult<ExtractionBatch> {
        let snapshot = self.store.snapshot(&self.scope, revision).await?;
        Ok(snapshot.ok_or("not indexed")?.facts().await?)
    }

    /// The file itself, as another program sees it.
    async fn direct(&self) -> TestResult<SqliteConnection> {
        let folder = self.folder.path().join(self.scope.tenant_id.as_str());
        let file = folder.join(format!("{}.db", self.scope.project_id));
        let address = format!("sqlite:{}", file.display());
        Ok(SqliteConnection::connect(&address).await?)
    }
}

#[tokio::test]
async fn traversal_follows_the_rules_and_reports_every_limit() -> TestResult {
    let setup = Setup::new("traversal")?;
    let s = setup.scope.clone();
    let revision = setup.revision("fn a() {}").await?;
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

    // Nothing found is not the same as nothing there.
    let everything = from("a", limits(9, 9, 99));
    let partial = IndexCoverage {
        packages: vec![PackageCoverage {
            directory: "sub".into(),
            files: 2,
            indexed_files: 1,
        }],
        unindexed_files: vec!["sub/a.rs".into()],
        unresolved_calls: 3,
    };
    setup.publish(&revision, &batch, partial).await?;
    let found = setup.traverse(&revision, &everything).await?;
    let expected = SemanticCoverage::Partial {
        unindexed_files: 1,
        unresolved_calls: 3,
    };
    assert_eq!(found.coverage, expected);
    assert!(!found.is_complete() && !found.truncated());
    let mut contained = everything.clone();
    contained.kinds = vec![RelationshipKind::Contains];
    let found = setup.traverse(&revision, &contained).await?;
    assert!(found.is_complete(), "CONTAINS does not need the index");
    let complete = IndexCoverage::default();
    setup.publish(&revision, &batch, complete.clone()).await?;

    // A guess is returned only on request.
    let found = setup.traverse(&revision, &everything).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0", "b@1", "c@2", "d@3", "e@4"]);
    assert!(found.is_complete());

    let mut guesses = from("a", limits(9, 9, 99));
    guesses.min_grade = Inferred;
    let full = setup.traverse(&revision, &guesses).await?;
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
    let found = setup.traverse(&revision, &verified).await?;
    assert!(!found.nodes.iter().any(|n| n.key == key(&s, "x")));
    assert!(found.edges.iter().all(|e| e.grade == Some(Verified)));

    let mut users = from("c", limits(1, 9, 99));
    users.direction = Direction::Incoming;
    let found = setup.traverse(&revision, &users).await?;
    assert_eq!(nodes(&s, &all, &found), ["b@1", "c@0"]);
    assert_eq!(hit(&found), [TraversalLimit::Depth]);
    users.direction = Direction::Both;
    let found = setup.traverse(&revision, &users).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@1", "b@1", "c@0", "d@1"]);

    let mut other_kind = from("a", limits(9, 9, 99));
    other_kind.kinds = vec![RelationshipKind::Implements];
    let found = setup.traverse(&revision, &other_kind).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0"]);
    assert!(!found.truncated());

    // Exactly deep enough is not truncated.
    let found = setup
        .traverse(&revision, &from("a", limits(4, 9, 99)))
        .await?;
    assert!(!found.truncated(), "{:?}", found.limits_hit);

    guesses.limits = limits(1, 1, 99);
    let found = setup.traverse(&revision, &guesses).await?;
    assert_eq!(
        nodes(&s, &all, &found),
        ["a@0", "b@1"],
        "the best grade is kept"
    );
    assert_eq!(hit(&found), [TraversalLimit::Depth, TraversalLimit::FanOut]);

    let found = setup
        .traverse(&revision, &from("a", limits(9, 9, 2)))
        .await?;
    assert_eq!(found.nodes.len(), 2);
    assert_eq!(hit(&found), [TraversalLimit::Nodes]);
    let kept: BTreeSet<_> = found.nodes.iter().map(|n| &n.key).collect();
    let inside =
        |e: &cie_graph::TraversedEdge| kept.contains(&e.source) && kept.contains(&e.target);
    assert!(found.edges.iter().all(inside));

    let mut no_time = from("a", limits(9, 9, 99));
    no_time.limits.timeout = Duration::ZERO;
    let found = setup.traverse(&revision, &no_time).await?;
    assert_eq!(hit(&found), [TraversalLimit::Timeout]);

    let mut observed = from("a", limits(9, 9, 99));
    observed.runtime = RuntimeMode::Only;
    let found = setup.traverse(&revision, &observed).await?;
    assert!(found.edges.is_empty(), "nothing was observed while running");

    // Another tenant has no file, and an unknown entity finds nothing.
    let other = setup.store.snapshot(&scope("other"), &revision).await;
    assert!(matches!(other, Err(StoreError::UnknownProject)));
    let request = from("a", limits(9, 9, 99));
    let found = setup
        .traverse(&revision, &from("nowhere", limits(9, 9, 99)))
        .await?;
    assert!(found.nodes.is_empty() && !found.truncated());
    assert_eq!(found.missing_start, [key(&s, "nowhere")]);
    assert!(
        !found.is_complete(),
        "an unknown entity is not an empty answer"
    );

    // A later revision without `c` must not lead through it.
    let later = setup.revision("fn a() { }").await?;
    let batch = calls(&s, &later, &[("a", "b", Verified), ("d", "e", Verified)]);
    setup.publish(&later, &batch, complete).await?;
    let found = setup.traverse(&later, &request).await?;
    assert_eq!(nodes(&s, &all, &found), ["a@0", "b@1"]);
    Ok(())
}

/// Facts made with other numbers, by an older or a newer CIE.
#[tokio::test]
async fn a_stale_index_answers_nothing_until_it_is_indexed_again() -> TestResult {
    let setup = Setup::new("stale")?;
    let s = &setup.scope;
    let (provider, store) = (Guesses::default(), &setup.store);
    let indexer = Indexer {
        store,
        provider: &provider,
        embedder: None,
        trusted: &[],
    };
    let revision = setup.revision("fn a() { b() }\nfn b() {}\n").await?;
    indexer.index(s, &revision).await?;
    let before = setup.facts(&revision).await?;
    let other = setup.revision("fn c() {}\n").await?;
    indexer.index(s, &other).await?;
    let untouched = setup.facts(&other).await?;

    let mut file = setup.direct().await?;
    let mark = "UPDATE result SET numbers = 'graph=0' WHERE revision_no = \
                (SELECT revision_no FROM revision WHERE id = unhex(?))";
    let marked = sqlx::query(mark).bind(revision.as_str()).execute(&mut file);
    assert_eq!(marked.await?.rows_affected(), 2);
    assert!(store.snapshot(s, &revision).await?.is_none());
    assert_eq!(setup.facts(&other).await?, untouched);

    let report = indexer.index(s, &revision).await?;
    let computed = (Outcome::Computed, Outcome::Computed);
    assert_eq!((report.syntax, report.semantic), computed);
    assert_eq!(setup.facts(&revision).await?, before);
    assert_eq!(setup.facts(&other).await?, untouched);
    Ok(())
}

#[tokio::test]
async fn a_large_batch_is_stored_completely_and_completed_later() -> TestResult {
    let setup = Setup::new("large-batch")?;
    let s = &setup.scope;
    let revision = setup.revision("fn a() {}").await?;
    let names: Vec<String> = (0..5_300).map(|i| format!("f{i}")).collect();
    let edges: Vec<_> = names
        .windows(2)
        .enumerate()
        .map(|(i, w)| (&*w[0], &*w[1], if i % 3 == 0 { Inferred } else { Verified }))
        .collect();
    let mut batch = calls(s, &revision, &edges);
    batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
    batch.relationships.sort_by(|a, b| a.id.cmp(&b.id));
    batch.evidence.sort_by(|a, b| a.id.cmp(&b.id));
    batch.relationships[7]
        .attrs
        .insert("candidates".into(), 2.into());
    let mut first = batch.clone();
    let last = first.entities.pop().expect("entity");
    let touches = |r: &Relationship| r.source == last.key || r.target == last.key;
    let gone = first.relationships.iter().filter(|r| touches(r));
    let gone: BTreeSet<_> = gone.flat_map(|r| r.evidence.clone()).collect();
    first.relationships.retain(|r| !touches(r));
    first.evidence.retain(|e| !gone.contains(&e.id));
    let coverage = IndexCoverage::default();
    setup.publish(&revision, &first, coverage.clone()).await?;
    assert!(setup.facts(&revision).await? == first);

    // A later run adds an entity and what was not known about the others.
    for (i, entity) in batch.entities.iter_mut().enumerate() {
        entity.symbol = (i % 2 == 0).then(|| SymbolId(format!("s {i}")));
        entity.signature = (i % 5 == 0).then(|| format!("fn {i}()"));
    }
    for _ in 0..2 {
        setup.publish(&revision, &batch, coverage.clone()).await?;
        assert!(setup.facts(&revision).await? == batch);
    }
    Ok(())
}

/// 20,000 functions with 5 calls each, written directly to save time.
async fn synthetic(setup: &Setup, revision: &RevisionId) -> TestResult {
    let numbers = "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 19999)";
    // The set of the relationships is the one that the semantic result lists.
    let set = "(SELECT set_no FROM result_set JOIN result USING (result_no) \
               WHERE stage = STAGE AND revision_no = (SELECT max(revision_no) FROM revision))";
    let statements = [
        format!(
            "{numbers} INSERT INTO entity (entity_no, key, kind, qualified_name) \
             SELECT 1000 + i, unhex(printf('%064x', i)), 'function', 'n' || i FROM n"
        ),
        format!(
            "{numbers} INSERT INTO set_entity (set_no, entity_no, name) \
             SELECT {}, 1000 + i, 'n' || i FROM n",
            set.replace("STAGE", "0")
        ),
        // Spread by multiplication: repeatable, without clusters.
        format!(
            "{numbers} INSERT INTO set_relationship (set_no, source_no, target_no, kind_no, \
             qualifier, grade, evidence) SELECT r.set_no, 1000 + i, \
             1000 + (i * 7919 + j.value * 104729 + 1) % 20000, r.kind_no, '', 3, r.evidence \
             FROM n, json_each('[1,2,3,4,5]') j, \
             (SELECT * FROM set_relationship WHERE set_no = {}) r WHERE true \
             ON CONFLICT DO NOTHING",
            set.replace("STAGE", "1")
        ),
    ];
    let started = Instant::now();
    let batch = calls(&setup.scope, revision, &[("a", "b", Verified)]);
    let coverage = IndexCoverage::default();
    setup.publish(revision, &batch, coverage).await?;
    let mut file = setup.direct().await?;
    for statement in statements {
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
            .execute(&mut file)
            .await?;
    }
    println!("synthetic graph written in {:?}", started.elapsed());
    Ok(())
}

/// Median and 95th percentile of repeated questions, each with a snapshot of its own.
#[tokio::test]
async fn traversal_latency_on_a_larger_graph() -> TestResult {
    let setup = Setup::new("latency")?;
    let revision = setup.revision("fn big() {}").await?;
    synthetic(&setup, &revision).await?;
    let starts: Vec<_> = (0..50)
        .map(|i| EntityKey::from_raw(format!("{:064x}", i * 397)))
        .collect();
    for max_depth in 1..=4 {
        let (mut times, mut nodes, mut cut) = (Vec::new(), 0, 0);
        // One more in front warms the cache.
        for start in starts.iter().take(1).chain(&starts) {
            let request = TraversalRequest {
                start: vec![start.clone()],
                direction: Direction::Both,
                limits: TraversalLimits {
                    max_depth,
                    timeout: Duration::from_secs(20),
                    ..Default::default()
                },
                ..Default::default()
            };
            let started = Instant::now();
            let found = setup.traverse(&revision, &request).await?;
            times.push(started.elapsed());
            assert!(found.nodes.len() > 5, "{}", found.nodes.len());
            nodes += found.nodes.len();
            cut += usize::from(found.truncated());
        }
        times.remove(0);
        times.sort();
        println!(
            "20k functions, 100k calls: depth={max_depth} p50={:.1?} p95={:.1?} mean_nodes={} \
             truncated={cut}",
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            nodes / (times.len() + 1),
        );
    }
    Ok(())
}
