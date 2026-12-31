//! The whole way into the project file: indexing, skipping, undo, and the same answers as the
//! old storage gave (plan of Phase 5, tests 1 to 3 and 14).

mod common;

use cie_core::{
    EntityKey, EvidenceGrade, ExtractionBatch, ProducerRef, RelationshipKind, RevisionId,
    RevisionRef, RuntimeMode, Stage, TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_graph::{
    Direction, GraphStore, PostgresGraphStore, TraversalLimits, TraversalRequest, find_entities,
    find_paths, traverse_levels,
};
use cie_ingestion::{
    ChangeSet, IngestRules, LocalFilesystemConnector, SourceConnector, SourceRef, accept_state,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{
    ProjectFile, RustAnalyzerProvider, SemanticError, SemanticInput, SemanticOutput,
    SemanticProvider, resolve,
};
use cie_sqlite_store::SqliteStore;
use cie_sync::{Indexer, Outcome};
use common::db::{EphemeralPg, ingest, scope};
use common::registrations;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

type Test = Result<(), Box<dyn std::error::Error>>;

/// Stands in for rust-analyzer. It proves nothing, so every call becomes a guess.
#[derive(Default)]
struct Guesses {
    runs: AtomicUsize,
    /// Something on the computer, such as a downloaded package.
    computer: Mutex<String>,
}

impl SemanticProvider for Guesses {
    fn id(&self) -> ProducerRef {
        ProducerRef::new("stand-in", "1")
    }

    fn inputs(&self, project: &[ProjectFile]) -> Result<Vec<(String, String)>, SemanticError> {
        let code = |path: &str| path.ends_with(".rs") || path.ends_with("Cargo.toml");
        let files = project.iter().filter(|file| code(file.path));
        let hash = |file: &ProjectFile| blake3::hash(file.bytes).to_hex().to_string();
        let mut out: Vec<_> = files.map(|f| (f.path.to_owned(), hash(f))).collect();
        out.push(("computer".into(), self.computer.lock().unwrap().clone()));
        Ok(out)
    }

    fn analyze(
        &self,
        _: &[ProjectFile],
        input: &SemanticInput,
    ) -> Result<SemanticOutput, SemanticError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        Ok(resolve(input, &[], &self.id()))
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
        let needs = [Stage::Syntax, Stage::Semantic];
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
async fn fresh(bench: &Bench) -> ExtractionBatch {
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
    let snapshot = other.store.snapshot(&other.scope, &revision).await.unwrap();
    snapshot.unwrap().facts().await.unwrap()
}

fn uuid() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

async fn facts(bench: &Bench, revision: &RevisionId) -> ExtractionBatch {
    let snapshot = bench.store.snapshot(&bench.scope, revision).await.unwrap();
    snapshot.unwrap().facts().await.unwrap()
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
    let all = facts(&bench, &undone).await.entities;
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
    assert_eq!(facts(&bench, &second).await, fresh(&bench).await);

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
    let needs = [Stage::Syntax, Stage::Semantic];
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
            facts(&bench, &revision).await,
            fresh(&bench).await,
            "edit {at}"
        );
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
        let needs = [Stage::Syntax, Stage::Semantic];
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
            let clock = Instant::now();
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
        let two = find_entities(&mut new, name, 20).await?;
        assert_eq!(one, two, "{name}");
    }
    for path in ["lib.rs", "src", "Cargo.toml", "s/", "_", "%", "nothing"] {
        let one = old.find_paths(&s, &old_revision, path, 20).await?;
        assert_eq!(one, find_paths(&mut new, path, 20).await?, "{path}");
    }
    drop(new);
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
