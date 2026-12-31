//! The whole way into the project file: indexing, skipping, undo, and the same answers as the
//! old storage gave (plan of Phase 5, tests 1 to 3 and 14).

mod common;

use cie_core::{
    EntityKey, Evidence, EvidenceGrade, EvidenceMethod, ExtractionBatch, Gap, GapReason, Known,
    Reading, RelationshipKind, RevisionId, RevisionRef, SemanticCoverage, Stage, TenantScope,
};
use cie_evidence::{Permission, Permissions};
use cie_graph::{
    Direction, Traversal, TraversalRequest, find_entities, find_paths, traverse_levels,
};
use cie_indexing::{
    Embedding, EmbeddingProvider, HashingEmbedding, MemoryVectorStore, SpaceId, VectorSearch,
    VectorStore,
};
use cie_ingestion::{
    ChangeSet, IngestRules, LocalFilesystemConnector, SourceConnector, SourceRef, accept_state,
};
use cie_parsing::ParseLimits;
use cie_retrieval::{ContextRequest, Needed, Retriever, Snapshot as _, SubjectRequest};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use cie_sqlite_store::SqliteStore;
use cie_sync::{
    CheckInput, Events, FactRecord, Indexer, Outcome, ProjectSettings, Settings, SyncStore, check,
};
use common::file::{During, Everything, Guesses, scope};
use sqlx::{ConnectOptions, Connection};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    model: Counting,
}

/// The stand-in for a model, which counts the texts it is asked for.
#[derive(Default)]
struct Counting {
    texts: AtomicUsize,
    /// Prepares its vectors as a later CIE might.
    newer: bool,
}

#[async_trait::async_trait]
impl EmbeddingProvider for Counting {
    fn model(&self) -> &str {
        HashingEmbedding.model()
    }

    fn dimension(&self) -> usize {
        HashingEmbedding.dimension()
    }

    fn space(&self) -> SpaceId {
        let SpaceId(space) = HashingEmbedding.space();
        SpaceId(if self.newer {
            space + ":vectors=2"
        } else {
            space
        })
    }

    async fn embed_documents(&self, texts: &[&str]) -> cie_indexing::Result<Vec<Embedding>> {
        self.texts.fetch_add(texts.len(), Ordering::Relaxed);
        HashingEmbedding.embed_documents(texts).await
    }

    async fn embed_query(&self, text: &str) -> cie_indexing::Result<Embedding> {
        HashingEmbedding.embed_query(text).await
    }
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
            model: Counting::default(),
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

    /// Indexes the folder and asks for a name, a path, callers and words.
    async fn answers(&self) -> [Reading; 4] {
        self.save().await;
        let (s, at) = (&self.scope, editor());
        let retriever = Retriever {
            snapshots: Arc::new(self.store.clone()),
            embedder: None,
        };
        let name = retriever.symbol_lookup(s, &at, "nowhere", 1).await.unwrap();
        let path = retriever.path_lookup(s, &at, "nowhere", 1).await.unwrap();
        let a = retriever.symbol_lookup(s, &at, "demo::a", 1).await.unwrap();
        let request = SubjectRequest::new(a.found[0].1.key.clone());
        let callers = retriever.impact_of(s, &at, &request).await.unwrap();
        let ask = ContextRequest::new("nowhere");
        let words = retriever.context_for_task(s, &at, &ask).await.unwrap();
        [name.reading, path.reading, callers.reading, words.reading]
    }

    async fn record_of_the_call(&self) -> FactRecord {
        let found = self.callers_of_a().await;
        let (at, needs) = (editor(), with_calls());
        let snapshot = self.store.answering(&self.scope, &at, &needs);
        let mut snapshot = snapshot.await.unwrap().expect("indexed");
        let record = snapshot.record(&found.edges[0]).await.unwrap();
        record.expect("the answer names it")
    }

    /// As if rust-analyzer had indexed every file, because the stand-in indexes none.
    async fn callers_of_a(&self) -> Traversal {
        let (at, needs) = (editor(), with_calls());
        let snapshot = self.store.answering(&self.scope, &at, &needs);
        let mut snapshot = snapshot.await.unwrap().expect("indexed");
        let found = find_entities(&mut snapshot, "demo::a", 1).await.unwrap();
        let request = TraversalRequest {
            start: vec![found[0].1.key.clone()],
            direction: Direction::Incoming,
            kinds: vec![RelationshipKind::Calls],
            min_grade: EvidenceGrade::Inferred,
            ..Default::default()
        };
        let mut found = traverse_levels(&mut snapshot, &request).await.unwrap();
        found.coverage = SemanticCoverage::Complete;
        found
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
            embedder: Some(&self.model),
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

/// What a full index of the present folder gives: another file that knows nothing else.
async fn fresh(bench: &Bench) -> Everything {
    let other = Bench {
        scope: bench.scope.clone(),
        tree: tempfile::tempdir().unwrap(),
        data: tempfile::tempdir().unwrap(),
        store: SqliteStore::new(bench.data.path().join("fresh").join(uuid())),
        provider: Guesses::default(),
        model: Counting::default(),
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
    Everything::of(&bench.store, &bench.scope, revision).await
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

    bench.provider.set_computer(Known::Value("1.94".into()));
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    assert_ne!(first, second);
    Ok(())
}

/// Each of these once made CIE refuse the whole project.
#[tokio::test]
async fn unusual_headings_and_types_do_not_stop_the_index() -> Test {
    let bench = Bench::new();
    bench.write(
        "src/lib.rs",
        "pub trait P {\n    fn f(&self);\n}\nimpl P for ::std::string::String {\n    \
         fn f(&self) {}\n}\n",
    );
    bench.write(
        "README.md",
        "# Demo\n\n##\n\nno title\n\n##\n\nagain\n\n## std::\n\nend\n\n## a :: :: b\n\nmiddle\n\n# ::\n\nonly\n",
    );
    let (revision, ..) = bench.save().await;
    let found = everything(&bench, &revision).await;
    let names = found
        .facts
        .entities
        .iter()
        .map(|e| e.qualified_name.as_str());
    let names: BTreeSet<&str> = names.collect();
    for name in [
        "demo::std::string::String::<P>::f",
        "README.md#Demo",
        "README.md#Demo > ",
        "README.md#Demo > ~2",
        "README.md#Demo > std::",
        "README.md#Demo > a :: :: b",
        "README.md#::",
    ] {
        assert!(names.contains(name), "{name}: {names:#?}");
    }
    assert_eq!(found, fresh(&bench).await);
    Ok(())
}

/// Changes the file behind the back of the store, which must be closed.
async fn direct(bench: &Bench, sql: &[&'static str]) {
    let mut files = vec![bench.data.path().to_path_buf()];
    let mut database = None;
    while let Some(path) = files.pop() {
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if path.extension().is_some_and(|end| end == "db") {
            database = Some(path);
        }
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(database.unwrap());
    let mut connection = options.connect().await.unwrap();
    for sql in sql {
        sqlx::query(*sql).execute(&mut connection).await.unwrap();
    }
    connection.close().await.unwrap();
}

#[tokio::test]
async fn sets_of_an_older_format_are_made_again_but_no_vector_is() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    bench.save().await;
    let texts = bench.model.texts.load(Ordering::Relaxed);
    assert!(texts > 0);
    let events = bench.store.event_position(&bench.scope).await?;
    bench.store.close().await;
    // What a CIE with another format would have left.
    let older = [
        "UPDATE result SET numbers = replace(numbers, 'sets=', 'sets=0') WHERE stage < 2",
        "UPDATE fact_set SET format = '0', hash = randomblob(32)",
        "UPDATE project SET numbers = replace(numbers, 'sets=', 'sets=0')",
    ];
    direct(&bench, &older).await;
    let found = bench.store.check(&bench.scope).await?;
    assert_eq!(found, Vec::<String>::new());
    assert!(bench.store.older_sets(&bench.scope).await? > 0);
    // Whoever runs the stages next makes the events begin anew.
    bench.store.recover(&bench.scope).await?;
    let now = bench.store.event_position(&bench.scope).await?;
    assert_eq!((events.number, now.number), (3, 0));
    assert_ne!(events.generation, now.generation);
    assert_eq!(bench.callers("demo::a").await, None);

    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Computed, Outcome::Computed));
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);
    assert_eq!(bench.model.texts.load(Ordering::Relaxed), texts);

    // Vectors that are prepared in another way are made again, without anybody's help.
    let bench = Bench {
        model: Counting {
            newer: true,
            ..Default::default()
        },
        ..bench
    };
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Present));
    assert_eq!(bench.model.texts.load(Ordering::Relaxed), texts);
    let active = cie_retrieval::Snapshots::active_model(&bench.store, &bench.scope).await?;
    assert_eq!(active, Some(bench.model.space()));
    Ok(())
}

/// A result that is not final answers, but does not count as done: each request and each undo
/// gives one new run, and no series of them.
#[tokio::test]
async fn a_result_that_is_not_final_is_computed_once_more() -> Test {
    let bench = Bench::new();
    let old = "pub fn a() {}\npub fn user() { a(); }\n";
    bench.write("src/lib.rs", old);
    bench.write("README.md", "# Demo\n");
    bench.save().await;
    let runs = || bench.provider.runs.load(Ordering::Relaxed);
    let calls_not_final = ["UPDATE result SET final = 0 WHERE stage = 1"];

    bench.store.close().await;
    direct(&bench, &calls_not_final).await;
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);
    // Another revision with the same code does not take it over.
    bench.write("README.md", "# Other\n");
    let (_, _, semantic) = bench.save().await;
    assert_eq!((semantic, runs()), (Outcome::Computed, 2));
    // Undo: that revision takes the final result over now.
    bench.write("README.md", "# Demo\n");
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::TakenOver));

    bench.store.close().await;
    direct(&bench, &calls_not_final).await;
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Present));
    assert_eq!(runs(), 3);

    // The same for the syntax stage. The calls fit what it finds again.
    bench.store.close().await;
    direct(&bench, &["UPDATE result SET final = 0 WHERE stage = 0"]).await;
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Computed, Outcome::Present));
    let (_, syntax, _) = bench.save().await;
    assert_eq!((syntax, runs()), (Outcome::Present, 3));
    Ok(())
}

#[tokio::test]
async fn an_update_of_the_tool_is_noticed_while_the_program_runs() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    bench.save().await;
    *bench.provider.version.lock().unwrap() = "2".into();
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    let (_, _, semantic) = bench.save().await;
    assert_eq!(semantic, Outcome::Present);
    Ok(())
}

/// Whatever happens during a run and is over at its end, the result may be a mixture.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_during_a_run_makes_its_result_not_final() -> Test {
    let value = |text: &str| Known::Value(text.to_owned());
    let store = |bench: &Bench| (bench.store.clone(), bench.scope.clone());
    type Case<'a> = (&'a str, Box<dyn Fn(&Bench) -> During + 'a>);
    let cases: Vec<Case> = vec![
        (
            "changed and changed back",
            Box::new(|_| {
                Box::new(move |computer| {
                    computer.set_computer(value("2"));
                    computer.set_computer(value("1"));
                })
            }),
        ),
        (
            "changed back only after the run",
            Box::new(|_| Box::new(move |computer| computer.set_computer(value("2")))),
        ),
        (
            "a setting of the project",
            Box::new(|bench| {
                let (store, scope) = store(bench);
                Box::new(move |_| {
                    let change = async {
                        let now = SyncStore::settings(&store, &scope).await.unwrap();
                        store.force_run(&scope, now.number).await.unwrap();
                    };
                    let runtime = tokio::runtime::Handle::current();
                    tokio::task::block_in_place(|| runtime.block_on(change));
                })
            }),
        ),
    ];
    for (name, during) in cases {
        let bench = Bench::new();
        bench.provider.set_computer(value("1"));
        bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
        *bench.provider.during.lock().unwrap() = Some(during(&bench));
        let (revision, ..) = bench.save().await;
        assert_eq!(
            bench.callers("demo::a").await.unwrap(),
            ["demo::user"],
            "{name}"
        );
        let stored = SyncStore::result(&bench.store, &bench.scope, &revision, Stage::Semantic);
        assert!(!stored.await?.expect("published").is_final, "{name}");
        bench.provider.set_computer(value("1"));
        let (.., semantic) = bench.save().await;
        assert_eq!(semantic, Outcome::Computed, "{name}");
        let (.., semantic) = bench.save().await;
        assert_eq!(semantic, Outcome::Present, "{name}");
    }

    // A value that nobody can read may have changed.
    let bench = Bench::new();
    bench.provider.set_computer(Known::Unknown);
    bench.write("src/lib.rs", "pub fn a() {}\n");
    bench.save().await;
    let (.., semantic) = bench.save().await;
    assert_eq!(semantic, Outcome::Computed);
    Ok(())
}

/// The present permissions without those that `unwanted` names.
fn without(settings: &Settings, unwanted: impl Fn(&Permission) -> bool) -> Permissions {
    let all = settings.permissions.all().iter();
    Permissions::new(all.filter(|one| !unwanted(one)).cloned().collect()).unwrap()
}

/// A withdrawn permission works at once, and only on the results of its own stage.
#[tokio::test]
async fn a_withdrawn_permission_silences_one_stage() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let (revision, ..) = bench.save().await;
    let (store, s) = (&bench.store, &bench.scope);
    let answers = |needs: Needed| async move {
        let snapshot = store.answering(s, &editor(), &needs).await.unwrap();
        snapshot.is_some()
    };
    let work = || {
        let runs = bench.provider.runs.load(Ordering::Relaxed);
        (runs, bench.model.texts.load(Ordering::Relaxed))
    };
    let before = work();
    let record = bench.record_of_the_call().await;
    assert!(record.permissions.is_some());

    // The guesses of documents, of which this project has none.
    let old = SyncStore::settings(store, s).await?;
    let fewer = without(&old, |p| {
        p.stage() == Stage::Syntax && *p.method() == EvidenceMethod::Heuristic
    });
    let new = store.set_permissions(s, old.number, fewer.clone()).await?;
    assert!(!answers(Needed::default()).await);
    // The second of two changes at the same time has not seen the first.
    assert!(store.set_permissions(s, old.number, fewer).await.is_err());
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Computed, Outcome::Present));
    assert_eq!(
        work(),
        before,
        "neither rust-analyzer nor the model was asked"
    );
    assert_eq!(bench.record_of_the_call().await.run, record.run);

    // One kind less for rust-analyzer. Names still answer, calls do not.
    let mut fewer = without(&new, |p| p.producer() == "rust-analyzer");
    let calls = Permission::verified(
        "rust-analyzer",
        Stage::Semantic,
        vec![RelationshipKind::Calls],
        EvidenceMethod::SemanticIndex,
        cie_semantic::RESOLVER,
    )?;
    fewer = Permissions::new([fewer.all(), &[calls]].concat())?;
    let new = store.set_permissions(s, new.number, fewer).await?;
    assert!(answers(Needed::default()).await && !answers(with_calls()).await);
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    assert_eq!(work(), (before.0 + 1, before.1));
    let again = bench.record_of_the_call().await;
    assert_ne!(again.permissions, record.permissions);

    // Without any permission it is not started, and the stage says why. This holds for every
    // program that opens the file, because none can bring permissions of its own.
    let none = without(&new, |p| p.producer() == "rust-analyzer");
    store.set_permissions(s, new.number, none).await?;
    let second = SqliteStore::new(bench.data.path());
    let indexer = Indexer {
        store: &second,
        provider: &bench.provider,
        embedder: None,
    };
    let error = indexer.index(s, &revision).await.unwrap_err().to_string();
    assert!(error.contains("rust-analyzer has no permission"), "{error}");
    assert_eq!(work().0, before.0 + 1);
    assert_eq!(store.check(s).await?, Vec::<String>::new());
    Ok(())
}

/// Facts found with permissions that no longer hold are not stored.
#[tokio::test(flavor = "multi_thread")]
async fn permissions_that_change_during_a_run_stop_it() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let (store, s) = (bench.store.clone(), bench.scope.clone());
    let during: During = Box::new(move |_| {
        let change = async {
            let now = SyncStore::settings(&store, &s).await.unwrap();
            let fewer = without(&now, |p| p.stage() == Stage::Syntax);
            store.set_permissions(&s, now.number, fewer).await.unwrap();
        };
        let runtime = tokio::runtime::Handle::current();
        tokio::task::block_in_place(|| runtime.block_on(change));
    });
    *bench.provider.during.lock().unwrap() = Some(during);
    let state = read(&bench.scope, bench.tree.path()).await;
    let rules = IngestRules::default();
    let accepted = accept_state(&bench.store, &bench.scope, &state, &rules, true).await?;
    let indexer = Indexer {
        store: &bench.store,
        provider: &bench.provider,
        embedder: None,
    };
    let revision = accepted.revision_id;
    let error = indexer.index(&bench.scope, &revision).await.unwrap_err();
    assert!(
        error.to_string().contains("permissions have changed"),
        "{error}"
    );
    let stored = SyncStore::result(&bench.store, &bench.scope, &revision, Stage::Semantic);
    assert_eq!(stored.await?, None);
    Ok(())
}

/// Written past every check, as a program with a fault might.
#[tokio::test]
async fn the_check_of_the_file_finds_a_kind_of_another_stage() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    bench.save().await;
    let sql = "UPDATE set_relationship SET kind_no = (SELECT kind_no FROM kind \
               WHERE name = 'CONTAINS') WHERE set_no IN (SELECT set_no FROM fact_set \
               WHERE stage = 1)";
    direct(&bench, &[sql]).await;
    let found = bench.store.check(&bench.scope).await?.join("\n");
    assert!(
        found.contains("CONTAINS stands in a set of another stage"),
        "{found}"
    );
    Ok(())
}

/// A fact leads back to the run that found it, also where its result was only taken over.
#[tokio::test]
async fn a_fact_names_its_run() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let (first, ..) = bench.save().await;
    let record = bench.record_of_the_call().await;
    assert_eq!(record.run.revision, first);
    assert_eq!(record.evidence.len(), 1);
    assert_eq!(record.evidence[0].verifier, None, "a guess is not accepted");
    assert!(record.is_final);

    bench.write("README.md", "# Demo\n");
    let (second, _, semantic) = bench.save().await;
    assert_eq!(semantic, Outcome::TakenOver);
    let taken = bench.record_of_the_call().await;
    assert_ne!(first, second);
    assert_eq!((&taken.run, &taken.input), (&record.run, &record.input));

    let settings = SyncStore::settings(&bench.store, &bench.scope).await?;
    bench.store.force_run(&bench.scope, settings.number).await?;
    bench.save().await;
    let again = bench.record_of_the_call().await;
    assert_eq!(again.run.revision, second);
    assert!(again.run.number > record.run.number);
    assert_eq!(again.relationship.id, record.relationship.id);
    assert_eq!(bench.store.check(&bench.scope).await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_run_can_be_forced_but_not_with_old_settings() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\n");
    bench.save().await;
    let old = SyncStore::settings(&bench.store, &bench.scope).await?;
    let new = bench.store.force_run(&bench.scope, old.number).await?;
    assert_eq!(new, SyncStore::settings(&bench.store, &bench.scope).await?);
    assert!(new.number > old.number);
    // Two changes at the same time: the second one has read the old settings.
    assert!(
        bench
            .store
            .force_run(&bench.scope, old.number)
            .await
            .is_err()
    );
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Computed));
    let (.., semantic) = bench.save().await;
    assert_eq!(semantic, Outcome::Present);
    Ok(())
}

#[tokio::test]
async fn a_result_that_is_not_final_never_replaces_a_final_one() -> Test {
    let bench = Bench::new();
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let (revision, ..) = bench.save().await;
    let stored = |stage| SyncStore::result(&bench.store, &bench.scope, &revision, stage);
    let settings = SyncStore::settings(&bench.store, &bench.scope).await?;
    let nothing = check(&CheckInput {
        scope: &bench.scope,
        revision: &revision,
        stage: Stage::Semantic,
        batch: &ExtractionBatch::default(),
        symbols: Vec::new(),
        chunks: &[],
        known: &BTreeMap::new(),
        files: &BTreeMap::new(),
        permissions: &settings.permissions,
        signers: &[],
    })?;
    let mut worse = stored(Stage::Semantic).await?.expect("indexed");
    worse.is_final = false;
    SyncStore::publish(
        &bench.store,
        &bench.scope,
        &revision,
        &worse,
        &nothing,
        &settings,
    )
    .await?;
    assert!(stored(Stage::Semantic).await?.expect("kept").is_final);
    assert_eq!(bench.callers("demo::a").await.unwrap(), ["demo::user"]);
    // With another input, the final one is out of date and goes.
    worse.input.hash = "0".repeat(64);
    SyncStore::publish(
        &bench.store,
        &bench.scope,
        &revision,
        &worse,
        &nothing,
        &settings,
    )
    .await?;
    assert!(!stored(Stage::Semantic).await?.expect("replaced").is_final);
    Ok(())
}

fn reasons(gaps: &[Gap]) -> Vec<(String, GapReason)> {
    gaps.iter()
        .map(|gap| (gap.path.clone(), gap.reason))
        .collect()
}

/// Nothing that was not read may look like something that is not there.
#[tokio::test]
async fn every_gap_is_named_in_every_answer() -> Test {
    let bench = Bench::new();
    let bytes = |path: &str, bytes: &[u8]| {
        bench.write(path, "");
        std::fs::write(bench.tree.path().join(path), bytes).unwrap();
    };
    bench.write("src/lib.rs", "pub fn a() {}\npub fn user() { a(); }\n");
    let clean = bench.answers().await;
    assert!(clean.iter().all(|reading| *reading == Reading::default()));
    assert!(bench.callers_of_a().await.is_complete());

    // Documents say nothing about callers, but the answer names them.
    bytes("NOTES.md", b"# N\xffotes\n");
    bench.answers().await;
    let callers = bench.callers_of_a().await;
    assert!(callers.is_complete());
    assert_eq!(callers.reading.gaps.len(), 1);

    bench.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\n[dependencies]\nx = { workspace = true }\n",
    );
    bench.write("Cargo.lock", "[[package");
    bench.write("broken/Cargo.toml", "[package");
    bytes("coded/Cargo.toml", b"# \xff\n");
    bytes("coded/Cargo.lock", b"# \xff\n");
    bytes("src/coded.rs", b"// \xff\nfn b() {}\n");
    bench.write("src/half.rs", "fn half( {}\n");
    let deep = "mod m { ".repeat(400) + &"}".repeat(400);
    bench.write("src/deep.rs", &deep);
    let expected = [
        ("Cargo.lock", GapReason::LockfileParseFailed),
        ("Cargo.toml", GapReason::ManifestIncomplete),
        ("NOTES.md", GapReason::InvalidEncoding),
        ("broken/Cargo.toml", GapReason::ManifestParseFailed),
        ("coded/Cargo.lock", GapReason::InvalidEncoding),
        ("coded/Cargo.toml", GapReason::InvalidEncoding),
        ("src/coded.rs", GapReason::InvalidEncoding),
        ("src/deep.rs", GapReason::NestingLimit),
        ("src/half.rs", GapReason::ParserFailed),
    ];
    let expected = expected.map(|(path, reason)| (path.to_owned(), reason));
    for reading in bench.answers().await {
        assert_eq!(reasons(&reading.gaps), expected);
        assert!(reading.is_final);
    }
    assert!(!bench.callers_of_a().await.is_complete());
    // The same files would give the same gaps, so nothing is due.
    let (_, syntax, semantic) = bench.save().await;
    assert_eq!((syntax, semantic), (Outcome::Present, Outcome::Present));
    Ok(())
}

#[test]
fn only_the_time_limit_makes_facts_not_final() {
    let long = "pub fn a() { b(); }\n".repeat(20_000);
    let read = |max_time_ms, max_nodes| {
        let limits = ParseLimits {
            max_time_ms,
            max_nodes,
            ..Default::default()
        };
        let files = vec![("src/lib.rs".to_owned(), long.clone().into_bytes())];
        let revision = RevisionId::from_raw("r");
        let project = cie_sync::Project::with_limits(scope("limits"), revision, files, limits);
        (reasons(&project.gaps), project.is_final())
    };
    let gap = |reason| vec![("src/lib.rs".to_owned(), reason)];
    assert_eq!(read(0, usize::MAX), (gap(GapReason::TimeLimit), false));
    assert_eq!(read(u64::MAX, 10), (gap(GapReason::NodeLimit), true));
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
        };
        indexer.index(&bench.scope, &revision).await.unwrap();
    }
}

#[tokio::test]
async fn a_killed_program_leaves_whole_stages_only() -> Test {
    let (data, s) = (tempfile::tempdir()?, scope("project-file"));
    let mut answered = 0;
    for round in 0..40u64 {
        // On a busy computer the first programs may not get far enough to index anything.
        if round >= 8 && answered > 0 {
            break;
        }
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
    };
    indexer.index(&s, &revision).await?;
    // Nothing that the run itself does may look like a change from outside.
    let again = indexer.index(&s, &revision).await?;
    assert_eq!(
        (again.syntax, again.semantic),
        (Outcome::Present, Outcome::Present)
    );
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
    // Who found it, with which version, and who accepted it.
    let edge = found.edges.iter().find(|edge| edge.source == next);
    let record = snapshot.record(edge.expect("call")).await?.expect("record");
    let indexer = provider.observe(&[], 0)?.input.producer();
    assert_eq!(indexer.name, "rust-analyzer");
    assert_eq!(record.run.revision, revision);
    let accepted = |e: &Evidence| {
        e.producer == indexer && e.verifier.as_ref() == Some(&cie_semantic::resolver())
    };
    assert!(record.evidence.iter().any(accepted), "{record:?}");

    // The best answers, recorded with the storage before this one.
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

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
