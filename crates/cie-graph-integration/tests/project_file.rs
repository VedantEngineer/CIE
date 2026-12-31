//! The whole way into the project file: indexing, skipping, undo, and the same answers as the
//! old storage gave (plan of Phase 5, tests 1 to 3 and 14).

mod common;

use cie_core::{
    EntityKey, EvidenceGrade, ExtractionBatch, RelationshipKind, RevisionId, RevisionRef,
    RuntimeMode, TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_graph::{
    Direction, GraphStore, PostgresGraphStore, TraversalLimits, TraversalRequest, find_entities,
    find_paths, traverse_levels,
};
use cie_indexing::{
    Embedding, EmbeddingProvider, HashingEmbedding, MemoryVectorStore, RevisionChunk, VectorSearch,
    VectorStore, Words,
};
use cie_ingestion::{
    ChangeSet, IngestRules, LocalFilesystemConnector, SourceConnector, SourceRef, accept_state,
};
use cie_retrieval::{Needed, Snapshot as _};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use cie_sqlite_store::SqliteStore;
use cie_sync::{Indexer, Outcome};
use common::db::{EphemeralPg, ingest};
use common::file::{Guesses, scope};
use common::registrations;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

type Test = Result<(), Box<dyn std::error::Error>>;

fn with_calls() -> Needed {
    Needed {
        semantic: true,
        vectors: None,
    }
}

struct Bench {
    scope: TenantScope,
    tree: tempfile::TempDir,
    data: tempfile::TempDir,
    store: SqliteStore,
    provider: Guesses,
}

fn editor() -> RevisionRef {
    RevisionRef::Workspace {
        id: "editor".into(),
    }
}

async fn read(scope: &TenantScope, root: &Path) -> ChangeSet {
    let source = SourceRef::LocalFilesystem {
        name: "project".into(),
        root: root.to_path_buf(),
        workspace_id: "editor".into(),
    };
    let connector = LocalFilesystemConnector::default();
    connector.collect(scope, &source).await.unwrap()
}

impl Bench {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        let bench = Self {
            scope: scope("project-file"),
            tree: tempfile::tempdir().unwrap(),
            store: SqliteStore::new(data.path()),
            data,
            provider: Guesses::default(),
        };
        bench.write(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        bench
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.tree.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Accepts the folder and indexes it. Returns how the two stages came to their results.
    async fn save(&self) -> (RevisionId, Outcome, Outcome) {
        let state = read(&self.scope, self.tree.path()).await;
        let rules = IngestRules::default();
        let accepted = accept_state(&self.store, &self.scope, &state, &rules, true);
        let revision = accepted.await.unwrap().revision_id;
        let indexer = Indexer {
            store: &self.store,
            provider: &self.provider,
            embedder: Some(&HashingEmbedding),
            trusted: &[],
        };
        let report = indexer.index(&self.scope, &revision).await.unwrap();
        assert_eq!(
            self.store.check(&self.scope).await.unwrap(),
            Vec::<String>::new()
        );
        (revision, report.syntax, report.semantic)
    }

    /// Names of the functions that call `name`, as the workspace says now.
    async fn callers(&self, name: &str) -> Option<Vec<String>> {
        let needs = with_calls();
        let editor = editor();
        let snapshot = self.store.answering(&self.scope, &editor, &needs);
        let mut snapshot = snapshot.await.unwrap()?;
        let found = find_entities(&mut snapshot, name, 1).await.unwrap();
        let (_, info) = found.first()?;
        if info.qualified_name != name {
            return None;
        }
        let request = TraversalRequest {
            start: vec![info.key.clone()],
            direction: Direction::Incoming,
            kinds: vec![RelationshipKind::Calls],
            min_grade: EvidenceGrade::Inferred,
            ..Default::default()
        };
        let found = traverse_levels(&mut snapshot, &request).await.unwrap();
        let keys: Vec<EntityKey> = found.nodes[1..].iter().map(|n| n.key.clone()).collect();
        let infos = cie_graph::GraphNames::entity_infos(&mut snapshot, &keys);
        let infos = infos.await.unwrap();
        let mut names: Vec<_> = infos.into_iter().map(|info| info.qualified_name).collect();
        names.sort();
        Some(names)
    }
}

/// Everything that a revision holds.
#[derive(Debug, PartialEq)]
struct Everything {
    facts: ExtractionBatch,
    chunks: Vec<RevisionChunk>,
    words: BTreeMap<String, Words>,
    vectors: BTreeMap<String, Vec<f32>>,
}

/// What a full index of the present folder gives: another file that knows nothing else.
async fn fresh(bench: &Bench) -> Everything {
    let other = Bench {
        scope: bench.scope.clone(),
        tree: tempfile::tempdir().unwrap(),
        data: tempfile::tempdir().unwrap(),
        store: SqliteStore::new(bench.data.path().join("fresh").join(uuid())),
        provider: Guesses::default(),
    };
    let state = read(&bench.scope, bench.tree.path()).await;
    for file in &state.files {
        other.write(&file.path, std::str::from_utf8(&file.bytes).unwrap());
    }
    let (revision, ..) = other.save().await;
    everything(&other, &revision).await
}

fn uuid() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

async fn everything(bench: &Bench, revision: &RevisionId) -> Everything {
    let snapshot = bench.store.snapshot(&bench.scope, revision).await.unwrap();
    let mut snapshot = snapshot.unwrap();
    let chunks = snapshot.chunks().await.unwrap();
    let texts: Vec<&str> = chunks.iter().map(|chunk| chunk.text.as_str()).collect();
    let vectors = snapshot.vectors(&HashingEmbedding.space()).await.unwrap();
    assert!(texts.iter().all(|text| vectors.contains_key(*text)));
    Everything {
        facts: snapshot.facts().await.unwrap(),
        words: snapshot.words(&texts).await.unwrap(),
        chunks,
        vectors,
    }
}

#[tokio::test]
async fn an_undo_gives_the_old_answers_without_any_work() -> Test {
    let bench = Bench::new();
    let old = "pub fn a() {}\npub fn user() { a(); }\n";
    bench.write("src/lib.rs", old);
    let (first, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Computed, Outcome::Computed));
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);

    bench.write("src/lib.rs", "pub fn b() {}\npub fn other() { b(); }\n");
    bench.save().await;
    assert_eq!(bench.callers("demo::a").await, None);
    assert_eq!(bench.callers("demo::b").await.unwrap(), ["demo::other"]);

    bench.write("src/lib.rs", old);
    let (undone, syntax, semantic) = bench.save().await;
    assert_eq!(undone, first);
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Present));
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);
    assert_eq!(bench.callers("demo::b").await, None);
    assert_eq!(bench.provider.runs.load(Ordering::Relaxed), 2);
    let all = everything(&bench, &undone).await.facts.entities;
    let is_repository = |e: &&cie_core::Entity| e.kind == cie_core::EntityKind::Repository;
    let names: Vec<_> = all.iter().filter(is_repository).map(|e| &e.name).collect();
    assert_eq!(names, ["project"]);

    // Another start of CIE finds everything.
    bench.store.close().await;
    let again = Bench {
        store: SqliteStore::new(bench.data.path()),
        ..bench
    };
    assert_eq!(again.callers("demo::a").await.unwrap(), ["demo::user"]);
    Ok(())
}

#[tokio::test]
async fn a_document_does_not_start_the_semantic_stage_but_a_download_does() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    bench.write("README.md", "# Demo\n\nSee `demo::a`.\n");
    let (first, ..) = bench.save().await;
    bench.write("README.md", "# Demo\n\nSee `demo::user`.\n");
    let (second, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Computed, Outcome::TakenOver));
    assert_eq!(bench.provider.runs.load(Ordering::Relaxed), 1);
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);
    assert_eq!(everything(&bench, &second).await, fresh(&bench).await);

    *bench.provider.computer.lock().unwrap() = "serde 1.0.2".into();
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    assert_ne!(first, second);
    Ok(())
}

#[tokio::test]
async fn an_unfinished_revision_does_not_answer() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let (first, ..) = bench.save().await;
    bench.write("src/lib.rs", "pub fn b() {}\n");
    let state = read(&bench.scope, bench.tree.path()).await;
    let rules = IngestRules::default();
    let next = accept_state(&bench.store, &bench.scope, &state, &rules, true).await?;
    let needs = with_calls();
    let snapshot = bench
        .store
        .answering(&bench.scope, &editor(), &needs)
        .await?;
    assert_eq!(snapshot.unwrap().revision(), &first);
    assert!(
        bench
            .store
            .snapshot(&bench.scope, &next.revision_id)
            .await?
            .is_none()
    );
    Ok(())
}

/// One edit after the other on one file, and after each the same facts as a fresh index.
#[tokio::test]
async fn incremental_equals_full_after_every_edit() -> Test {
    let bench = Bench::new();
    let write = |path: &str, text: &str| bench.write(path, text);
    let remove = |path: &str| std::fs::remove_file(bench.tree.path().join(path)).unwrap();
    let edits: Vec<Box<dyn Fn()>> = vec![
        Box::new(|| write("src/lib.rs", "mod m;\npub fn a() { m::b(); }\n")),
        Box::new(|| {
            write(
                "src/m.rs",
                "/// Says b.\npub fn b() { helper(); }\nfn helper() {}\n",
            )
        }),
        Box::new(|| write("README.md", "# Title\n\n`helper` and `demo::m::b`.\n")),
        // `helper` becomes ambiguous, which changes a link in a document nobody edited.
        Box::new(|| {
            write(
                "src/lib.rs",
                "mod m;\nfn helper() {}\npub fn a() { helper(); }\n",
            )
        }),
        Box::new(|| write("src/other.rs", "pub fn b() { helper(); }\nfn helper() {}\n")),
        Box::new(|| remove("src/other.rs")),
        Box::new(|| {
            write(
                "Cargo.toml",
                "[package]\nname = \"renamed\"\nversion = \"0.2.0\"\n",
            )
        }),
        Box::new(|| write("src/m.rs", "pub fn b( {\n")),
        Box::new(|| write("src/m.rs", "pub struct S;\nimpl S { pub fn b(&self) {} }\n")),
        Box::new(|| remove("README.md")),
    ];
    for (at, edit) in edits.iter().enumerate() {
        edit();
        let (revision, ..) = bench.save().await;
        assert_eq!(
            everything(&bench, &revision).await,
            fresh(&bench).await,
            "edit {at}"
        );
    }
    Ok(())
}

/// The store in memory and the file rank the same chunks in the same order.
#[tokio::test]
async fn both_vector_stores_answer_alike() -> Test {
    let bench = Bench::new();
    let code: String = (0..40)
        .map(|i| {
            format!(
                "/// Opens gate {}.\npub fn open_{i}() {{ step({i}); }}\n",
                i % 7
            )
        })
        .collect();
    // The same content at two paths, and a vendored file that must not be found.
    for path in ["src/lib.rs", "src/copy.rs", "vendor/gate.rs"] {
        bench.write(path, &code);
    }
    let (revision, ..) = bench.save().await;
    let snapshot = bench.store.snapshot(&bench.scope, &revision).await?;
    let mut snapshot = snapshot.expect("indexed");
    let space = HashingEmbedding.space();
    let vectors = snapshot.vectors(&space).await?;
    let vectors: Vec<(&str, Embedding)> = vectors
        .iter()
        .map(|(text, vector)| {
            let vector = vector.clone();
            let truncated = false;
            (text.as_str(), Embedding { vector, truncated })
        })
        .collect();
    let memory = MemoryVectorStore::default();
    memory.store(&bench.scope, &space, &vectors).await?;
    let files = cie_ingestion::RevisionStore::files(&bench.store, &bench.scope, &revision);
    let files = files.await?.expect("accepted");
    let vendored = files.files().iter().filter(|file| file.vendored);
    let project = &bench.scope.project_id;
    let vendored: Vec<_> = vendored
        .map(|f| cie_ingestion::ids::artifact_id(project, &f.path, &f.content_hash))
        .collect();
    assert_eq!(vendored.len(), 1);
    let mut chunks = snapshot.chunks().await?;
    chunks.retain(|chunk| !vendored.contains(&chunk.artifact_id));
    let mut memory = memory.at(&bench.scope, chunks.clone());
    for question in [
        "open the gate",
        "gate 3",
        "step 12",
        "pub fn",
        "nothing of it",
    ] {
        let question = HashingEmbedding.embed_query(question).await?.vector;
        for limit in [1, 2, 7, 1_000] {
            let one = memory.nearest(&space, &question, limit).await?;
            let two = snapshot.nearest(&space, &question, limit).await?;
            assert_eq!(one, two);
            assert!(one.len() <= limit);
        }
    }
    Ok(())
}

const CHILD: &str = "CIE_TEST_INDEXING_CHILD";

/// Not a test of its own: the program that the next test kills.
#[tokio::test]
async fn child_that_indexes_until_it_is_killed() {
    let Some(folder) = std::env::var_os(CHILD) else {
        return;
    };
    let bench = Bench {
        store: SqliteStore::new(folder),
        ..Bench::new()
    };
    let rules = IngestRules::default();
    for change in std::process::id()..u32::MAX {
        for file in 0..12 {
            let code = "pub fn a() { b(); }\nfn b() {}\n".repeat(20);
            bench.write(&format!("src/m{file}.rs"), &format!("// {change}\n{code}"));
        }
        let state = read(&bench.scope, bench.tree.path()).await;
        let accepted = accept_state(&bench.store, &bench.scope, &state, &rules, true);
        let revision = accepted.await.unwrap().revision_id;
        let indexer = Indexer {
            store: &bench.store,
            provider: &bench.provider,
            embedder: Some(&HashingEmbedding),
            trusted: &[],
        };
        indexer.index(&bench.scope, &revision).await.unwrap();
    }
}

#[tokio::test]
async fn a_killed_program_leaves_whole_stages_only() -> Test {
    let (data, s) = (tempfile::tempdir()?, scope("project-file"));
    let mut answered = 0;
    for round in 0..8u64 {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "child_that_indexes_until_it_is_killed"])
            .env(CHILD, data.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        tokio::time::sleep(std::time::Duration::from_millis(700 + 130 * round)).await;
        child.kill()?;
        child.wait()?;
        let store = SqliteStore::new(data.path());
        let Ok(found) = store.check(&s).await else {
            // Killed before the project was there.
            assert_eq!(answered, 0);
            continue;
        };
        assert_eq!(found, Vec::<String>::new(), "round {round}");
        let needs = with_calls();
        if let Some(mut snapshot) = store.answering(&s, &editor(), &needs).await? {
            assert_eq!(snapshot.facts().await?.entities.len(), 14 + 12 * 40);
            answered += 1;
        }
        store.close().await;
    }
    assert!(answered > 0, "the program was always killed too early");
    Ok(())
}

fn rust_analyzer() -> Option<RustAnalyzerProvider> {
    match RustAnalyzerProvider::detect("rust-analyzer", ProcessLimits::default()) {
        Ok(provider) => Some(provider),
        Err(error) if std::env::var_os("CIE_REQUIRE_RUST_ANALYZER").is_some() => {
            panic!("rust-analyzer is required: {error}")
        }
        Err(error) => {
            eprintln!("skipped, no rust-analyzer: {error}");
            None
        }
    }
}

/// The whole way with rust-analyzer: read, index, store, open again and ask.
#[tokio::test(flavor = "multi_thread")]
async fn walkdir_answers_from_the_file_what_was_found() -> Test {
    let Some(provider) = rust_analyzer() else {
        return Ok(());
    };
    let trusted: Vec<ProducerRegistration> = registrations(provider.id());
    let s = scope("whole");
    let data = tempfile::tempdir()?;
    let store = SqliteStore::new(data.path());
    let root = repository().join("tests/benchmark/walkdir");
    let state = read(&s, &root).await;
    let accepted = accept_state(&store, &s, &state, &IngestRules::default(), true).await?;
    let revision = accepted.revision_id;
    let indexer = Indexer {
        store: &store,
        provider: &provider,
        embedder: None,
        trusted: &trusted,
    };
    indexer.index(&s, &revision).await?;
    assert_eq!(store.check(&s).await?, Vec::<String>::new());
    store.close().await;

    let store = SqliteStore::new(data.path());
    let mut snapshot = store.snapshot(&s, &revision).await?.expect("indexed");
    let facts = snapshot.facts().await?;
    assert!(facts.entities.iter().any(|entity| entity.symbol.is_some()));
    let named = |name: &str| {
        let mut entities = facts.entities.iter();
        entities
            .find(|e| e.qualified_name == name)
            .expect(name)
            .key
            .clone()
    };
    // What is affected by changing `Error::from_path`?
    let request = TraversalRequest {
        start: vec![named("walkdir::error::Error::from_path")],
        direction: Direction::Incoming,
        kinds: vec![RelationshipKind::Calls],
        min_grade: EvidenceGrade::Verified,
        ..Default::default()
    };
    let found = traverse_levels(&mut snapshot, &request).await?;
    let next = named("walkdir::IntoIter::<Iterator>::next");
    assert!(found.nodes.iter().any(|n| n.key == next && n.depth == 1));

    // The best answers, the same as those of PostgreSQL before it was replaced.
    for (name, best) in [
        ("WalkDir::new", "walkdir::WalkDir::new"),
        ("walkdir::WalkDir", "walkdir::WalkDir"),
        ("WalkDri", "walkdir"),
        ("Error::pth", "walkdir::error::Error::path"),
    ] {
        let found = find_entities(&mut snapshot, name, 20).await?;
        assert_eq!(found[0].1.qualified_name, best, "{name}");
    }
    let found = find_paths(&mut snapshot, "lib.rs", 20).await?;
    assert_eq!(found[0].path, "src/lib.rs");
    Ok(())
}

/// The old storage and the new one get the same project, each on its own.
async fn both_storages_agree(root: &Path, names: &[&str]) -> Test {
    let Some(provider) = rust_analyzer() else {
        return Ok(());
    };
    let trusted: Vec<ProducerRegistration> = registrations(provider.id());
    let s = scope("both");
    let data = tempfile::tempdir()?;
    let store = SqliteStore::new(data.path());
    let state = read(&s, root).await;
    let clock = Instant::now();
    let accepted = accept_state(&store, &s, &state, &IngestRules::default(), true).await?;
    let revision = accepted.revision_id;
    let indexer = Indexer {
        store: &store,
        provider: &provider,
        embedder: None,
        trusted: &trusted,
    };
    indexer.index(&s, &revision).await?;
    eprintln!("indexed into the file in {:.1?}", clock.elapsed());
    let clock = Instant::now();
    let again = indexer.index(&s, &revision).await?;
    assert_eq!(
        (again.syntax, again.semantic),
        (Outcome::Present, Outcome::Present)
    );
    eprintln!("looked again in {:.1?}", clock.elapsed());
    assert_eq!(store.check(&s).await?, Vec::<String>::new());

    let mut new = store.snapshot(&s, &revision).await?.expect("indexed");
    let batch = new.facts().await?;
    let coverage = new.semantic_coverage.clone().unwrap().index.unwrap();
    drop(new);

    // The old storage names its revisions differently, and with them its evidence.
    let db = EphemeralPg::start().await?;
    let (old_revision, files) = ingest(&db, &s, root).await?;
    let project = cie_sync::Project::at(s.clone(), old_revision.clone(), files);
    let project = project.in_repository("project");
    let out = project.with_input(|input| provider.analyze(&project.project_files(), input))?;
    let old = PostgresGraphStore::with_producers(db.pool.clone(), trusted.clone());
    old.commit_extraction(&s, &old_revision, &project.combined(&out.batch))
        .await?;
    old.commit_coverage(&s, &old_revision, &project.coverage(&out.stats))
        .await?;

    assert_eq!(old.load_entities(&s, &old_revision).await?, batch.entities);
    assert_eq!(old.load_coverage(&s, &old_revision).await?, Some(coverage));
    let supported = |batch: &ExtractionBatch| {
        let evidence: std::collections::BTreeMap<_, _> =
            batch.evidence.iter().map(|e| (&e.id, e)).collect();
        let describe = |id: &cie_core::EvidenceId| {
            let e: &cie_core::Evidence = evidence[id];
            let place = cie_core::ids::canonical_evidence_ref(&e.reference);
            format!(
                "{:?} {:?} {:?} {} {place}",
                e.method, e.static_grade, e.confidence, e.producer
            )
        };
        let of = |r: &cie_core::Relationship| {
            let mut evidence: Vec<String> = r.evidence.iter().map(&describe).collect();
            evidence.sort();
            (r.id.clone(), r.kind.clone(), r.attrs.clone(), evidence)
        };
        let mut all: Vec<_> = batch.relationships.iter().map(of).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    };
    let old_batch = ExtractionBatch {
        entities: Vec::new(),
        relationships: old.load_relationships(&s, &old_revision).await?,
        evidence: old.load_evidence(&s, &old_revision).await?,
    };
    let (a, b) = (supported(&old_batch), supported(&batch));
    assert_eq!(a.len(), b.len());
    for (a, b) in a.iter().zip(&b) {
        assert_eq!(a, b);
    }

    // Every entity in turn, or enough of them, in every direction and with every limit.
    let step = (batch.entities.len() / 60).max(1);
    let (mut asked, mut times) = (0, [Vec::new(), Vec::new()]);
    for entity in batch.entities.iter().step_by(step) {
        for (direction, min_grade, kinds, limits) in [
            (
                Direction::Incoming,
                EvidenceGrade::Verified,
                vec![RelationshipKind::Calls],
                (3, 50, 500),
            ),
            (
                Direction::Outgoing,
                EvidenceGrade::Inferred,
                vec![],
                (2, 3, 500),
            ),
            (
                Direction::Both,
                EvidenceGrade::Structural,
                vec![],
                (2, 50, 20),
            ),
        ] {
            let request = TraversalRequest {
                start: vec![entity.key.clone(), EntityKey::from_raw("0".repeat(64))],
                direction,
                kinds,
                min_grade,
                runtime: RuntimeMode::Exclude,
                limits: TraversalLimits {
                    max_depth: limits.0,
                    max_fan_out: limits.1,
                    max_nodes: limits.2,
                    timeout: std::time::Duration::from_secs(30),
                },
            };
            let clock = Instant::now();
            let one = old.traverse(&s, &old_revision, &request).await?;
            times[0].push(clock.elapsed());
            // Each question opens a snapshot of its own, as in use.
            let clock = Instant::now();
            let mut new = store.snapshot(&s, &revision).await?.expect("indexed");
            let two = traverse_levels(&mut new, &request).await?;
            times[1].push(clock.elapsed());
            assert_eq!(one, two, "{} {direction:?}", entity.qualified_name);
            asked += 1;
        }
    }
    let [old_time, new_time] = times.map(|mut times| {
        times.sort();
        (times[times.len() / 2], times[times.len() - 1])
    });
    eprintln!("{asked} traversals agree; median and slowest: {old_time:.1?}, now {new_time:.1?}");

    for name in names {
        let one = old.find_entities(&s, &old_revision, name, 20).await?;
        let mut new = store.snapshot(&s, &revision).await?.expect("indexed");
        let two = find_entities(&mut new, name, 20).await?;
        assert_eq!(one, two, "{name}");
    }
    for path in ["lib.rs", "src", "Cargo.toml", "s/", "_", "%", "nothing"] {
        let one = old.find_paths(&s, &old_revision, path, 20).await?;
        let mut new = store.snapshot(&s, &revision).await?.expect("indexed");
        assert_eq!(one, find_paths(&mut new, path, 20).await?, "{path}");
    }
    store.close().await;
    let tenant = data.path().join(s.tenant_id.as_str());
    let size = std::fs::metadata(tenant.join(format!("{}.db", s.project_id.as_str())))?.len();
    eprintln!(
        "{} entities, {} relationships, file {} KB",
        batch.entities.len(),
        b.len(),
        size / 1024
    );
    Ok(())
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const NAMES: [&str; 14] = [
    "new",
    "WalkDir::new",
    "walkdir::WalkDir",
    "walkdir",
    "walk_dir",
    "WalkDri",
    "into_itr",
    "Error::pth",
    "",
    "::",
    "größe",
    "x",
    "max open",
    "serde_jso",
];

#[tokio::test(flavor = "multi_thread")]
async fn both_storages_agree_on_walkdir() -> Test {
    both_storages_agree(&repository().join("tests/benchmark/walkdir"), &NAMES).await
}

/// CIE itself, as far as Git knows it.
#[tokio::test(flavor = "multi_thread")]
async fn both_storages_agree_on_cie_itself() -> Test {
    let copy = tempfile::tempdir()?;
    let listed = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "Cargo.toml",
            "Cargo.lock",
            "README.md",
            "crates",
            "adapters",
            "apps",
            "tools",
            "docs",
        ])
        .current_dir(repository())
        .output()?;
    for path in String::from_utf8(listed.stdout)?.split_terminator('\0') {
        let (from, to) = (repository().join(path), copy.path().join(path));
        std::fs::create_dir_all(to.parent().unwrap())?;
        if from.exists() {
            std::fs::copy(from, to)?;
        }
    }
    both_storages_agree(copy.path(), &NAMES).await
}
