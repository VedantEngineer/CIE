//! Stages in the background while files change (plan of Phase 5, tests 1, 5, 7, 8 and 12).

mod common;

use cie_core::{
    ContextBundle, EmbeddingUse, EntityKey, EvidenceGrade, Known, Newer, RevisionId, RevisionRef,
    Stage, StageState, TenantScope,
};
use cie_evidence::{Permission, Permissions};
use cie_graph::{
    Direction, EntityInfo, NameMatch, TraversalRequest, find_entities, traverse_levels,
};
use cie_indexing::{Embedding, EmbeddingProvider, HashingEmbedding, IndexingError, SpaceId};
use cie_ingestion::{
    Accepted, IngestRules, IngestionError, RevisionStore, WorkspaceChange, accept_change,
};
use cie_retrieval::{ContextRequest, Lookup, Needed, RetrievalError, Retriever, SubjectRequest};
use cie_sqlite_store::SqliteStore;
use cie_sync::{Cleaner, Events, Indexer, Keep, ProjectSettings, Runner, RunnerOptions, SyncStore};
use common::changes::{Reader, check_changes};
use common::file::{Everything, Guesses, accept, scope, workspace, write};
use sqlx::{ConnectOptions, Connection};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

type Test = Result<(), Box<dyn std::error::Error>>;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";

/// A model that can be switched off.
#[derive(Default)]
struct Model {
    is_off: AtomicBool,
}

#[async_trait::async_trait]
impl EmbeddingProvider for Model {
    fn model(&self) -> &str {
        HashingEmbedding.model()
    }

    fn dimension(&self) -> usize {
        HashingEmbedding.dimension()
    }

    fn space(&self) -> SpaceId {
        HashingEmbedding.space()
    }

    async fn embed_documents(&self, texts: &[&str]) -> cie_indexing::Result<Vec<Embedding>> {
        if self.is_off.load(Ordering::SeqCst) {
            return Err(IndexingError::Embedding("the model is off".into()));
        }
        HashingEmbedding.embed_documents(texts).await
    }

    async fn embed_query(&self, text: &str) -> cie_indexing::Result<Embedding> {
        HashingEmbedding.embed_query(text).await
    }
}

/// An editor with its own idea of the files.
struct Editor {
    store: SqliteStore,
    scope: TenantScope,
    provider: Arc<Guesses>,
    model: Arc<Model>,
    data: Arc<tempfile::TempDir>,
    workspace: RevisionRef,
    files: BTreeMap<String, String>,
    at: RevisionId,
}

impl Editor {
    async fn open(files: &[(&str, &str)]) -> Self {
        let (data, tree) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut all = vec![("Cargo.toml", MANIFEST)];
        all.extend(files);
        write(tree.path(), &all).unwrap();
        let (store, scope) = (SqliteStore::new(data.path()), scope("editor"));
        let (at, _) = accept(&store, &scope, tree.path()).await.unwrap();
        let files = all.iter().map(|(p, t)| ((*p).to_owned(), (*t).to_owned()));
        Self {
            store,
            scope,
            provider: Arc::default(),
            model: Arc::default(),
            data: Arc::new(data),
            workspace: workspace(),
            files: files.collect(),
            at,
        }
    }

    /// Another workspace of the same project, opened at a commit with the present files.
    async fn second(&self, commit: &str) -> Self {
        let tree = tempfile::tempdir().unwrap();
        write(tree.path(), &self.list()).unwrap();
        let (store, s) = (&self.store, &self.scope);
        let committed = common::file::accept_commit(store, s, tree.path(), commit).await;
        assert_eq!(committed.unwrap(), self.at);
        let second = Self {
            store: SqliteStore::new(self.data.path()),
            scope: self.scope.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            data: self.data.clone(),
            workspace: RevisionRef::Workspace {
                id: "second".into(),
            },
            files: self.files.clone(),
            at: self.at.clone(),
        };
        second.open_at(commit).await;
        second
    }

    async fn open_at(&self, commit: &str) {
        let base = RevisionRef::Git { sha: commit.into() };
        let opened = self
            .store
            .open_workspace(&self.scope, &self.workspace, &base);
        assert_eq!(opened.await.unwrap().revision_id, self.at);
    }

    fn list(&self) -> Vec<(&str, &str)> {
        let files = self.files.iter();
        files.map(|(p, t)| (p.as_str(), t.as_str())).collect()
    }

    /// Makes the files what they were.
    async fn go_back(&mut self, saved: bool, to: &BTreeMap<String, String>) -> Accepted {
        let from = self.files.clone();
        let gone = from.keys().filter(|path| !to.contains_key(*path));
        let gone = gone.map(|path| (path.as_str(), None));
        let other = to
            .iter()
            .filter(|(path, text)| from.get(*path) != Some(text));
        let other = other.map(|(path, text)| (path.as_str(), Some(text.as_str())));
        let changed: Vec<_> = gone.chain(other).collect();
        self.send(saved, &changed).await
    }

    async fn send(&mut self, saved: bool, changed: &[(&str, Option<&str>)]) -> Accepted {
        let mut change = WorkspaceChange {
            workspace: self.workspace.clone(),
            follows: self.at.clone(),
            saved,
            changed: Vec::new(),
            removed: Vec::new(),
        };
        for (path, text) in changed {
            match text {
                Some(text) => {
                    self.files.insert((*path).into(), (*text).into());
                    let bytes = text.as_bytes().to_vec();
                    change.changed.push(((*path).into(), bytes));
                }
                None => {
                    self.files.remove(*path);
                    change.removed.push((*path).into());
                }
            }
        }
        let rules = IngestRules::default();
        let accepted = accept_change(&self.store, &self.scope, &change, &rules);
        let accepted = accepted.await.unwrap();
        self.at = accepted.revision_id.clone();
        accepted
    }

    async fn save(&mut self, path: &str, text: &str) -> RevisionId {
        self.send(true, &[(path, Some(text))]).await.revision_id
    }

    async fn type_in(&mut self, path: &str, text: &str) -> RevisionId {
        self.send(false, &[(path, Some(text))]).await.revision_id
    }

    fn runner_on(&self, store: &SqliteStore, options: RunnerOptions) -> Arc<Runner<SqliteStore>> {
        let (store, scope) = (Arc::new(store.clone()), self.scope.clone());
        let model = Some(self.model.clone() as Arc<dyn EmbeddingProvider>);
        let provider = self.provider.clone();
        Arc::new(Runner::new(store, provider, model, scope, options))
    }

    fn runner(&self) -> Arc<Runner<SqliteStore>> {
        self.runner_on(&self.store, RunnerOptions::default())
    }

    fn runs(&self) -> usize {
        self.provider.runs.load(Ordering::SeqCst)
    }

    async fn finished(&self, revision: &RevisionId) -> [bool; 3] {
        let (store, s) = (&self.store, &self.scope);
        let syntax = store.result(s, revision, Stage::Syntax).await.unwrap();
        let semantic = store.result(s, revision, Stage::Semantic).await.unwrap();
        let space = HashingEmbedding.space();
        let vectors = store.vector_result(s, revision, &space).await.unwrap();
        [syntax.is_some(), semantic.is_some(), vectors.is_some()]
    }

    async fn state(&self, revision: &RevisionId, stage: Stage) -> Option<StageState> {
        let attempt = self.store.attempt(&self.scope, revision, stage).await;
        attempt.unwrap().map(|attempt| attempt.state)
    }

    /// The revision that answers for calls, or for names.
    async fn answering(&self, semantic: bool) -> Option<RevisionId> {
        let needed = Needed {
            semantic,
            vectors: None,
        };
        let snapshot = self.store.answering(&self.scope, &self.workspace, &needed);
        let snapshot = snapshot.await.unwrap()?;
        Some(cie_retrieval::Snapshot::revision(&snapshot).clone())
    }

    /// What another file holds after it indexed the same files at once.
    async fn fresh(&self) -> (RevisionId, Everything) {
        let (data, tree) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(tree.path(), &self.list()).unwrap();
        let store = SqliteStore::new(data.path());
        let (revision, _) = accept(&store, &self.scope, tree.path()).await.unwrap();
        let provider = Guesses::default();
        provider.like(&self.provider);
        let indexer = Indexer {
            store: &store,
            provider: &provider,
            embedder: Some(&HashingEmbedding),
        };
        indexer.index(&self.scope, &revision).await.unwrap();
        let all = Everything::of(&store, &self.scope, &revision).await;
        store.close().await;
        (revision, all)
    }

    async fn check(&self) {
        let found = self.store.check(&self.scope).await.unwrap();
        assert_eq!(found, Vec::<String>::new());
    }
}

const LIB: &str = "pub mod other;\npub fn a() {}\npub fn user() { a(); }\n";

fn failed(state: Option<StageState>) -> Option<String> {
    match state {
        Some(StageState::Failed { reason }) => Some(reason),
        _ => None,
    }
}

/// Waits for something that happens in the background.
async fn until<F: Future<Output = bool>>(what: &str, mut is_so: impl FnMut() -> F) {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn saving_starts_all_stages_and_typing_only_names() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB), ("src/other.rs", "")]).await;
    let runner = editor.runner();
    assert!(runner.settle().await?);
    let first = editor.at.clone();
    assert_eq!(editor.finished(&first).await, [true; 3]);
    assert_eq!((runner.parsed_files(), editor.runs()), (2, 1));

    let typed = editor.type_in("src/other.rs", "pub fn new() {}\n").await;
    runner.settle().await?;
    assert_eq!(editor.finished(&typed).await, [true, false, false]);
    // Only the changed file was read again.
    assert_eq!((runner.parsed_files(), editor.runs()), (3, 1));
    assert_eq!(editor.answering(false).await, Some(typed.clone()));
    assert_eq!(editor.answering(true).await, Some(first.clone()));

    // The same state is saved.
    assert!(!editor.send(true, &[]).await.created);
    runner.settle().await?;
    assert_eq!(editor.finished(&typed).await, [true; 3]);
    assert_eq!((runner.parsed_files(), editor.runs()), (3, 2));
    assert_eq!(editor.answering(true).await, Some(typed.clone()));
    let (revision, all) = editor.fresh().await;
    assert_eq!(revision, typed);
    let found = Everything::of(&editor.store, &editor.scope, &typed).await;
    assert_eq!(found, all);

    // Back to a state that is known: nothing runs.
    editor.save("src/other.rs", "").await;
    assert_eq!(editor.at, first);
    runner.settle().await?;
    assert_eq!((runner.parsed_files(), editor.runs()), (3, 2));
    editor.check().await;
    Ok(())
}

#[tokio::test]
async fn a_request_counts_as_a_save_and_a_commit_needs_one() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", "pub fn a() {}\n")]).await;
    let runner = editor.runner();
    runner.settle().await?;
    let typed = editor.type_in("src/lib.rs", "pub fn b() {}\n").await;
    runner.settle().await?;
    let (store, s) = (editor.store.clone(), editor.scope.clone());
    assert_eq!(store.request(&s, &workspace()).await?, typed);
    runner.settle().await?;
    assert_eq!(editor.finished(&typed).await, [true; 3]);
    let moves = store.moves(&s, &workspace()).await?;
    assert_eq!(moves.last().map(|last| last.saved), Some(true));

    let commit = RevisionRef::Git { sha: "c1".into() };
    assert!(store.request(&s, &commit).await.is_err());
    let tree = tempfile::tempdir()?;
    write(
        tree.path(),
        &[("Cargo.toml", MANIFEST), ("src/lib.rs", "fn c() {}\n")],
    )?;
    let revision = common::file::accept_commit(&store, &s, tree.path(), "c1").await?;
    runner.settle().await?;
    assert_eq!(editor.finished(&revision).await, [false; 3], "nobody asked");
    store.request(&s, &commit).await?;
    assert_eq!(
        editor.state(&revision, Stage::Semantic).await,
        Some(StageState::Waiting)
    );
    runner.settle().await?;
    assert_eq!(editor.finished(&revision).await, [true; 3]);
    for stage in [Stage::Syntax, Stage::Semantic, Stage::Vectors] {
        assert_eq!(editor.state(&revision, stage).await, None);
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_stage_is_tried_again_only_for_a_reason() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner();
    runner.settle().await?;
    let first = editor.at.clone();
    let fail_next = |editor: &Editor| {
        *editor.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    };

    fail_next(&editor);
    let broken = editor.save("src/lib.rs", "pub fn b() {}\n").await;
    runner.settle().await?;
    assert_eq!(editor.finished(&broken).await, [true, false, true]);
    let reason = failed(editor.state(&broken, Stage::Semantic).await).unwrap();
    assert!(reason.contains("panicked"), "{reason}");
    assert_eq!(editor.answering(true).await, Some(first));
    // Neither a new look nor a new start tries it again.
    runner.settle().await?;
    editor.runner().settle().await?;
    assert_eq!(editor.runs(), 2);
    let state = editor.state(&broken, Stage::Semantic).await;
    assert_eq!(failed(state), Some(reason));

    // On request.
    editor.store.request(&editor.scope, &workspace()).await?;
    runner.settle().await?;
    assert_eq!(
        (editor.finished(&broken).await, editor.runs()),
        ([true; 3], 3)
    );

    // With another input.
    fail_next(&editor);
    let broken = editor.save("src/lib.rs", "pub fn c() {}\n").await;
    runner.settle().await?;
    editor.provider.set_computer(Known::Value("new".into()));
    editor.runner().settle().await?;
    assert_eq!(
        (editor.finished(&broken).await, editor.runs()),
        ([true; 3], 5)
    );

    // Vectors fail alone, and with the next change they are made.
    editor.model.is_off.store(true, Ordering::SeqCst);
    let broken = editor.save("src/lib.rs", "pub fn d() {}\n").await;
    runner.settle().await?;
    assert_eq!(editor.finished(&broken).await, [true, true, false]);
    let reason = failed(editor.state(&broken, Stage::Vectors).await).unwrap();
    assert!(reason.contains("the model is off"), "{reason}");
    editor.model.is_off.store(false, Ordering::SeqCst);
    let next = editor.save("src/lib.rs", "pub fn e() {}\n").await;
    runner.settle().await?;
    assert_eq!(editor.finished(&next).await, [true; 3]);
    editor.check().await;
    Ok(())
}

#[tokio::test]
async fn a_stage_that_kills_the_program_twice_has_failed() -> Test {
    let editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let (store, s, at) = (&editor.store, &editor.scope, &editor.at);
    let input = "0".repeat(64);
    // The program is closed as it should be, however often.
    for _ in 0..3 {
        store.begin(s, at, Stage::Syntax, &input).await?;
        store.release(s).await?;
        store.recover(s).await?;
        assert_eq!(
            editor.state(at, Stage::Syntax).await,
            Some(StageState::Waiting)
        );
    }
    store.begin(s, at, Stage::Syntax, &input).await?;
    store.recover(s).await?;
    assert_eq!(
        editor.state(at, Stage::Syntax).await,
        Some(StageState::Waiting)
    );
    store.begin(s, at, Stage::Syntax, &input).await?;
    store.recover(s).await?;
    let reason = failed(editor.state(at, Stage::Syntax).await).unwrap();
    assert!(reason.contains("2 times"), "{reason}");
    // Another input starts to count again.
    store.begin(s, at, Stage::Syntax, &"1".repeat(64)).await?;
    store.recover(s).await?;
    assert_eq!(
        editor.state(at, Stage::Syntax).await,
        Some(StageState::Waiting)
    );
    editor.runner().settle().await?;
    assert_eq!(editor.finished(at).await, [true; 3]);
    assert_eq!(editor.state(at, Stage::Syntax).await, None);
    Ok(())
}

#[tokio::test]
async fn an_outdated_result_answers_until_there_is_a_new_one() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    editor.runner().settle().await?;
    let at = editor.at.clone();
    let (store, s) = (editor.store.clone(), editor.scope.clone());
    let is_outdated = async || {
        let result = store.result(&s, &at, Stage::Semantic).await.unwrap();
        result.unwrap().outdated
    };
    assert!(!is_outdated().await);
    // The new run fails, so the old result has to do.
    editor.provider.set_computer(Known::Value("new".into()));
    *editor.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    editor.runner().settle().await?;
    assert!(is_outdated().await);
    assert_eq!(editor.answering(true).await, Some(at.clone()));
    // The computer is as it was before.
    editor.provider.set_computer(Known::Absent);
    editor.runner().settle().await?;
    assert_eq!((is_outdated().await, editor.runs()), (false, 2));

    // Something changes during the run: outdated from the start, and it runs once more with
    // each start, but not again and again.
    let settings = SyncStore::settings(&store, &s).await?;
    store.force_run(&s, settings.number).await?;
    let change = |to: &'static str| -> common::file::During {
        Box::new(move |provider| provider.set_computer(Known::Value(to.into())))
    };
    *editor.provider.during.lock().unwrap() = Some(change("x"));
    let runner = editor.runner();
    runner.settle().await?;
    assert_eq!((is_outdated().await, editor.runs()), (true, 3));
    editor.runner().settle().await?;
    assert_eq!((is_outdated().await, editor.runs()), (false, 4));

    // A new state is analysed with the computer as it is, and so is what answered before.
    editor.save("README.md", "# Demo\n").await;
    runner.settle().await?;
    assert_eq!(editor.runs(), 4, "taken over");
    editor.check().await;
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_permission_stops_a_stage_and_a_new_one_starts_it() -> Test {
    let editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let (store, s, at) = (&editor.store, &editor.scope, &editor.at);
    let runner = editor.runner();
    runner.settle().await?;
    let settings = SyncStore::settings(store, s).await?;
    let all = settings.permissions.all().iter();
    let others: Vec<Permission> = all
        .filter(|one| one.producer() != "rust-analyzer")
        .cloned()
        .collect();
    let without = Permissions::new(others)?;
    let changed = store.set_permissions(s, settings.number, without).await?;
    runner.settle().await?;
    let reason = failed(editor.state(at, Stage::Semantic).await).unwrap();
    assert!(reason.contains("no permission"), "{reason}");
    assert_eq!(editor.answering(true).await, None);
    let standard = Permissions::standard();
    store.set_permissions(s, changed.number, standard).await?;
    runner.settle().await?;
    assert_eq!(editor.answering(true).await, Some(at.clone()));
    assert_eq!(editor.runs(), 1);
    Ok(())
}

/// Some changes to the files of a small project, always the same for one seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % limit
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }

    fn code(&mut self) -> String {
        const NAMES: [&str; 5] = ["a", "b", "c", "run", "user"];
        let mut out = String::new();
        if self.below(3) == 0 {
            out += "use crate::one::a;\n";
        }
        if self.below(4) == 0 {
            out += "/// Doc.\nstruct S;\nimpl S {\n    fn a(&self) {}\n}\n";
        }
        for name in NAMES {
            if self.below(2) == 0 {
                let (other, doc) = (self.of(&NAMES), self.of(&["", "/// Says é.\n", "\n"]));
                out += &format!("{doc}pub fn {name}() {{ {other}(); }}\n");
            }
        }
        if self.below(8) == 0 {
            out += "fn broken( {{{\n";
        }
        out
    }

    fn change(&mut self) -> (&'static str, Option<String>) {
        const FILES: [&str; 6] = [
            "src/one.rs",
            "src/two.rs",
            "src/two/deep.rs",
            "member/src/lib.rs",
            "member/src/one.rs",
            "src/bin/tool.rs",
        ];
        match self.below(12) {
            0 => {
                let parts = ["pub mod one;\n", "mod two;\n", "pub mod gone;\n"];
                ("src/lib.rs", Some(self.of(&parts).to_owned()))
            }
            1 => {
                let name = self.of(&["demo", "other"]);
                let more = self.of(&["", "\n[workspace]\nmembers = [\"member\"]\n"]);
                let text = MANIFEST.replace("demo", name) + more;
                ("Cargo.toml", Some(text))
            }
            2 => {
                let name = self.of(&["member", "helper"]);
                ("member/Cargo.toml", Some(MANIFEST.replace("demo", name)))
            }
            3 => ("member/Cargo.toml", None),
            4 => {
                let name = self.of(&["demo::one::a", "src/two.rs", "nothing"]);
                ("README.md", Some(format!("# Demo\n\nSee `{name}`.\n")))
            }
            5 | 6 => (self.of(&FILES), None),
            _ => (self.of(&FILES), Some(self.code())),
        }
    }
}

/// Compares the newest state with a full index of the same files.
async fn compare(editor: &Editor, saved: bool, about: &str) {
    let (revision, wanted) = editor.fresh().await;
    assert_eq!(editor.at, revision, "{about}");
    let (store, s) = (&editor.store, &editor.scope);
    if saved {
        assert_eq!(editor.finished(&revision).await, [true; 3], "{about}");
        assert_eq!(
            editor.answering(true).await,
            Some(revision.clone()),
            "{about}"
        );
        let found = Everything::of(store, s, &revision).await;
        assert!(found == wanted, "{about}");
    } else {
        // It has names, and maybe nothing else.
        assert_eq!(
            editor.answering(false).await,
            Some(revision.clone()),
            "{about}"
        );
        let mut snapshot = store.snapshot(s, &revision).await.unwrap().unwrap();
        let entities = snapshot.facts().await.unwrap().entities;
        assert!(entities == wanted.facts.entities, "{about}");
    }
}

/// Nothing that anybody can ask for is gone, whatever happened before.
async fn clean(editors: &[Editor; 2], keep_saved: Duration, about: &str) {
    let (store, s) = (&editors[0].store, &editors[0].scope);
    let answers = async || {
        let mut out = Vec::new();
        for editor in editors {
            out.extend([editor.answering(false).await, editor.answering(true).await]);
        }
        let mut held = Vec::new();
        for revision in out.iter().skip(1).step_by(2).flatten() {
            held.push(Everything::of(store, s, revision).await);
        }
        (out, held, store.event_position(s).await.unwrap())
    };
    let before = answers().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let keep = Keep {
        now: now.unwrap().as_millis() as i64,
        saved: keep_saved,
        events: Keep::WEEK,
    };
    let expected = store.preview_cleaning(s, &keep).await.unwrap();
    let lead = store.lead(s).await.unwrap().expect("nobody else runs");
    let never = AtomicBool::new(false);
    let done = store.clean(s, &keep, &lead, &never).await.unwrap();
    assert_eq!(done, expected, "{about}");
    let left = store.preview_cleaning(s, &keep).await.unwrap();
    assert!(left.is_nothing(), "{about}: {left:?}");
    assert!(answers().await == before, "{about}");
}

/// Test 1 of the plan: whatever the changes were, the file holds what a full index finds.
async fn random_changes(seed: u64, changes: usize) {
    let mut dice = Dice(seed);
    let files = [
        ("src/lib.rs", "pub mod one;\nmod two;\n"),
        ("src/one.rs", "pub fn a() {}\n"),
    ];
    let first = Editor::open(&files).await;
    let mut editors = [first.second("c0").await, first];
    let mut before = [
        vec![editors[0].files.clone()],
        vec![editors[1].files.clone()],
    ];
    let mut runner = editors[1].runner();
    let mut reader = Reader::default();
    let mut compared: Option<RevisionId> = None;
    let mut commits = vec!["c0".to_owned()];
    let others = [0, 1].map(|who: usize| editors[who].workspace.clone());
    assert_ne!(others[0], others[1]);
    for step in 0..changes {
        // Mostly the first one, and the other in between.
        let who = usize::from(dice.below(4) != 0);
        let editor = &mut editors[who];
        let saved = dice.below(4) != 0;
        let mut about = format!("seed {seed}, change {step} of {who}, saved {saved}: ");
        match dice.below(10) {
            0 => {
                let to = dice.below(before[who].len());
                about += &format!("back to {to}");
                editor.go_back(saved, &before[who][to]).await;
            }
            1 => {
                // Moves or copies a file.
                let paths: Vec<_> = editor.files.keys().cloned().collect();
                let from = &paths[dice.below(paths.len())];
                let to = dice.of(&["src/moved.rs", "src/two.rs", "vendor/x.rs", "tests/t.rs"]);
                let text = editor.files[from].clone();
                let mut changed = vec![(to, Some(text.as_str()))];
                if from != to && from != "Cargo.toml" && dice.below(2) == 0 {
                    changed.push((from.as_str(), None));
                }
                about += &format!("{changed:?}");
                editor.send(saved, &changed).await;
            }
            _ => {
                let mut changed: BTreeMap<&str, Option<String>> = BTreeMap::new();
                for _ in 0..=dice.below(3) {
                    let (path, text) = dice.change();
                    changed.insert(path, text);
                }
                let changed: Vec<_> = changed.iter().map(|(p, t)| (*p, t.as_deref())).collect();
                about += &format!("{changed:?}");
                editor.send(saved, &changed).await;
            }
        }
        before[who].push(editor.files.clone());
        match dice.below(20) {
            0..3 => runner = editor.runner(),
            3 => {
                let settings = SyncStore::settings(&editor.store, &editor.scope).await;
                let number = settings.unwrap().number;
                editor.store.force_run(&editor.scope, number).await.unwrap();
            }
            4 => {
                let version = format!("{step}");
                editor.provider.set_computer(Known::Value(version));
                // It is noticed at the latest with the next start.
                runner = editor.runner();
            }
            5 => {
                // A crash, and then someone asks again.
                *editor.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
                assert!(runner.settle().await.unwrap());
                *editor.provider.during.lock().unwrap() = None;
                let request = editor.store.request(&editor.scope, &editor.workspace);
                request.await.unwrap();
                // It may have hit the other one.
                let other = &others[1 - who];
                let request = editor.store.request(&editor.scope, other);
                request.await.unwrap();
                assert!(runner.settle().await.unwrap());
                compare(editor, true, &about).await;
            }
            6 => {
                // Everything so far is committed, and work goes on from there.
                let commit = format!("c{}", step + 1);
                let tree = tempfile::tempdir().unwrap();
                write(tree.path(), &editor.list()).unwrap();
                let (store, s) = (&editor.store, &editor.scope);
                let accepted = common::file::accept_commit(store, s, tree.path(), &commit);
                assert_eq!(accepted.await.unwrap(), editor.at);
                editor.open_at(&commit).await;
                commits.push(commit);
            }
            7 | 8 => {
                let week = [Duration::ZERO, Keep::WEEK][dice.below(2)];
                about += ", cleaned";
                assert!(runner.settle().await.unwrap());
                clean(&editors, week, &about).await;
                compared = None;
            }
            _ => {}
        }
        let editor = &editors[who];
        if dice.below(3) == 0 {
            // Several changes before a run.
            continue;
        }
        assert!(runner.settle().await.unwrap());
        compare(editor, saved, &about).await;
        // Whoever only follows events knows the same, and both ways to compare agree.
        let (store, s) = (&editor.store, &editor.scope);
        reader.follow(store, s, &about).await;
        if let Some(last) = compared.replace(editor.at.clone()) {
            check_changes(store, s, &last, &editor.at, &about).await;
            check_changes(store, s, &editor.at, &last, &about).await;
        }
    }
    assert!(runner.settle().await.unwrap());
    let (store, s) = (&editors[0].store, &editors[0].scope);
    reader
        .follow(store, s, &format!("seed {seed}, at the end"))
        .await;
    assert!(reader.seen > 0);
    for editor in &editors {
        editor.check().await;
        let due = editor.store.due(&editor.scope).await.unwrap();
        assert!(due.requested.is_empty(), "seed {seed}: {due:?}");
        for workspace in due.workspaces {
            // Nothing that was due is left out.
            let saved = workspace.saved.unwrap();
            let state = editor.state(&saved, Stage::Semantic).await;
            let all = editor.finished(&saved).await;
            assert_eq!(all, [true; 3], "seed {seed}: {state:?}");
            // The newest state with calls answers. After an undo that may be an unsaved one.
            let at = workspace.reference.parse().unwrap();
            let moves = editor.store.moves(&editor.scope, &at).await.unwrap();
            let mut newest = None;
            for one in moves.iter().rev() {
                if newest.is_none() && editor.finished(&one.revision_id).await[1] {
                    newest = Some(one.revision_id.clone());
                }
            }
            assert_eq!(workspace.answers_calls, newest, "seed {seed}");
        }
    }
    // Without workspaces and commits nothing is needed any more, and nothing is left.
    for editor in &editors {
        let closed = store.close_workspace(s, &editor.workspace).await;
        assert!(closed.unwrap());
    }
    for commit in commits {
        let commit = RevisionRef::Git { sha: commit };
        assert!(store.remove_commit(s, &commit).await.unwrap());
    }
    reader.follow(store, s, "closed").await;
    clean(&editors, Duration::ZERO, "closed").await;
    let mut direct = direct(&editors[0]).await;
    for table in [
        "revision", "fact_set", "run", "text", "term", "entity", "artifact", "content",
    ] {
        let sql = sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
        let rows: i64 = sqlx::query_scalar(sql)
            .fetch_one(&mut direct)
            .await
            .unwrap();
        assert_eq!(rows, 0, "seed {seed}: {table}");
    }
    editors[0].check().await;
}

const SEEDS: std::ops::Range<u64> = 1..51;

/// The long run before Gate B: `CIE_SEEDS=1..2001` plays these seeds with 50 changes each. It
/// says which seeds passed, so that it can be stopped and go on later.
fn long_run() -> Option<std::ops::Range<u64>> {
    let text = std::env::var("CIE_SEEDS").ok()?;
    let (from, to) = text.split_once("..").expect("CIE_SEEDS=1..2001");
    Some(from.parse().unwrap()..to.parse().unwrap())
}

/// The seeds are shared out, so that they run side by side.
async fn lane(number: u64) {
    let is_long = long_run().is_some();
    let changes = if is_long { 50 } else { 30 };
    for seed in long_run().unwrap_or(SEEDS) {
        if seed % 10 == number {
            random_changes(seed, changes).await;
            if is_long {
                println!("seed {seed} passed");
            }
        }
    }
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_0() {
    lane(0).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_1() {
    lane(1).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_2() {
    lane(2).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_3() {
    lane(3).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_4() {
    lane(4).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_5() {
    lane(5).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_6() {
    lane(6).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_7() {
    lane(7).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_8() {
    lane(8).await;
}

#[tokio::test]
async fn random_changes_give_what_a_full_index_gives_9() {
    lane(9).await;
}

fn quick() -> RunnerOptions {
    RunnerOptions {
        quiet: Duration::from_millis(30),
        longest: Duration::from_millis(200),
        poll: Duration::from_millis(50),
        retry: Duration::from_millis(50),
        ..RunnerOptions::default()
    }
}

/// Cleans up all the time and keeps no saved state for later.
fn quick_and_clean() -> RunnerOptions {
    RunnerOptions {
        keep_saved: Duration::ZERO,
        clean_every: Duration::from_millis(20),
        ..quick()
    }
}

#[tokio::test]
async fn questions_are_answered_while_stages_run() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner_on(&editor.store, quick());
    let running = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    let first = editor.at.clone();
    until("the first calls", async || {
        editor.answering(true).await == Some(first.clone())
    })
    .await;

    // rust-analyzer takes until the test lets it go on.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    *editor.provider.during.lock().unwrap() = Some(Box::new(move |_| {
        let _ = wait.lock().unwrap().recv();
    }));
    let second = editor
        .save("src/lib.rs", "pub fn b() {}\npub fn user() { b(); }\n")
        .await;
    until("rust-analyzer runs", async || {
        editor.state(&second, Stage::Semantic).await == Some(StageState::Running)
    })
    .await;
    // Meanwhile names of still newer states are found, and calls come from before.
    let third = editor.save("src/lib.rs", "pub fn c() {}\n").await;
    until("new names", async || {
        editor.answering(false).await == Some(third.clone())
    })
    .await;
    let fourth = editor.save("src/lib.rs", "pub fn d() {}\n").await;
    until("newer names", async || {
        editor.answering(false).await == Some(fourth.clone())
    })
    .await;
    assert_eq!(editor.answering(true).await, Some(first));
    go.send(())?;
    until("new calls", async || {
        editor.answering(true).await == Some(fourth.clone())
    })
    .await;
    // The state in between got no calls of its own.
    assert_eq!(
        (editor.finished(&third).await[1], editor.runs()),
        (false, 3)
    );
    runner.stop();
    running.await?;
    editor.check().await;
    Ok(())
}

#[tokio::test]
async fn the_next_program_takes_over() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let stores = [
        SqliteStore::new(editor.data.path()),
        SqliteStore::new(editor.data.path()),
    ];
    let runners = stores
        .each_ref()
        .map(|store| editor.runner_on(store, quick()));
    let start = |runner: &Arc<Runner<SqliteStore>>| {
        let runner = runner.clone();
        tokio::spawn(async move { runner.run().await })
    };
    let first = start(&runners[0]);
    let at = editor.at.clone();
    until("the first program", async || {
        editor.finished(&at).await == [true; 3]
    })
    .await;
    // There is one lock.
    let second = start(&runners[1]);
    assert!(!runners[1].settle().await?);
    let at = editor.save("src/lib.rs", "pub fn b() {}\n").await;
    until("the first program", async || {
        editor.finished(&at).await == [true; 3]
    })
    .await;
    assert_eq!(runners[1].parsed_files(), 0);

    // It is stopped in the middle of a stage.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    *editor.provider.during.lock().unwrap() = Some(Box::new(move |_| {
        let _ = wait.lock().unwrap().recv();
    }));
    let at = editor.save("src/lib.rs", "pub fn c() {}\n").await;
    until("rust-analyzer runs", async || {
        editor.state(&at, Stage::Semantic).await == Some(StageState::Running)
    })
    .await;
    runners[0].stop();
    first.await?;
    assert_eq!(
        editor.state(&at, Stage::Semantic).await,
        Some(StageState::Waiting)
    );
    assert!(!runners[1].settle().await?, "its thread still has the lock");
    go.send(())?;
    until("the second program", async || {
        editor.finished(&at).await == [true; 3]
    })
    .await;
    assert_eq!(editor.runs(), 4);
    runners[1].stop();
    second.await?;
    for store in stores {
        store.close().await;
    }
    editor.check().await;
    Ok(())
}

#[tokio::test]
async fn the_log_is_emptied_between_runs() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner();
    runner.settle().await?;
    let (store, s) = (editor.store.clone(), editor.scope.clone());
    editor.save("src/lib.rs", "pub fn b() {}\n").await;
    assert!(!store.empty_log(&s, Duration::ZERO).await?.is_empty);
    // Whoever reads an old state holds it up.
    let needed = Needed::default();
    let snapshot = store.answering(&s, &workspace(), &needed).await?;
    editor.save("src/lib.rs", "pub fn c() {}\n").await;
    let short = Duration::from_millis(100);
    assert!(!store.empty_log(&s, short).await?.is_empty);
    drop(snapshot);
    assert!(store.empty_log(&s, short).await?.is_empty);

    let runner = editor.runner_on(&store, quick());
    let running = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    until("an empty log", async || {
        let log = store.empty_log(&s, Duration::ZERO).await.unwrap();
        editor.finished(&editor.at).await == [true; 3] && log.is_empty
    })
    .await;
    runner.stop();
    running.await?;
    Ok(())
}

fn key_of(found: &Lookup<(NameMatch, EntityInfo)>) -> EntityKey {
    found.found[0].1.key.clone()
}

/// Test 6 of the plan: which revision answers, and what the answer says about it.
#[tokio::test]
async fn an_answer_says_how_old_it_is_and_what_is_missing() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let (s, at) = (editor.scope.clone(), workspace());
    let retriever = Retriever {
        snapshots: Arc::new(editor.store.clone()),
        embedder: Some(editor.model.clone()),
    };
    let lookup = async |name: &str| retriever.symbol_lookup(&s, &at, name, 1).await;
    let callers = async |key: &EntityKey| {
        let request = SubjectRequest {
            min_grade: EvidenceGrade::Inferred,
            ..SubjectRequest::new(key.clone())
        };
        retriever.impact_of(&s, &at, &request).await
    };
    let not_ready = |error: RetrievalError| match error {
        RetrievalError::NotReady { stage, state, .. } => (stage, state),
        error => panic!("{error}"),
    };
    // Nothing has run yet.
    let error = lookup("demo::a").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "workspace:project is not ready yet: the syntax stage is waiting"
    );
    let runner = editor.runner();
    runner.settle().await?;
    let first = editor.at.clone();
    let found = lookup("demo::a").await?;
    let a = key_of(&found);
    let all = vec![Stage::Syntax, Stage::Semantic, Stage::Vectors];
    assert_eq!(
        (found.revision, &found.standing.finished),
        (first.clone(), &all)
    );
    assert_eq!(
        (found.standing.newer, found.standing.outdated),
        (None, vec![])
    );
    assert!(found.standing.age_ms < 60_000);

    // A function is added and saved. First nothing is finished.
    let second = format!("{LIB}pub fn b() {{}}\npub fn new() {{ b(); }}\n");
    let second = editor.save("src/lib.rs", &second).await;
    let newer = |missing, state| Newer {
        revision: second.clone(),
        missing,
        state,
    };
    let found = lookup("demo::b").await?;
    let waits = newer(Stage::Syntax, StageState::Waiting);
    assert_eq!(
        (found.revision, found.standing.newer),
        (first.clone(), Some(waits.clone()))
    );
    let bundle = callers(&a).await?;
    assert_eq!(
        (bundle.revision, bundle.standing.newer),
        (first.clone(), Some(waits.clone()))
    );
    // Whether the newer state knows it cannot be said yet.
    let unknown = EntityKey::from_raw("0".repeat(64));
    let error = callers(&unknown).await.unwrap_err();
    assert_eq!(not_ready(error), (Stage::Syntax, StageState::Waiting));

    // Then the names are there, and rust-analyzer fails.
    *editor.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    editor.model.is_off.store(true, Ordering::SeqCst);
    runner.settle().await?;
    let found = lookup("demo::b").await?;
    assert_eq!((&found.revision, &found.standing.newer), (&second, &None));
    assert_eq!(found.standing.finished, [Stage::Syntax]);
    let b = key_of(&found);
    let (stage, state) = not_ready(callers(&b).await.unwrap_err());
    assert_eq!(stage, Stage::Semantic);
    assert!(failed(Some(state)).unwrap().contains("panicked"));
    let error = callers(&unknown).await.unwrap_err();
    assert!(matches!(error, RetrievalError::UnknownEntity(key) if key == unknown));
    let bundle = callers(&a).await?;
    let newest = bundle.standing.newer.unwrap();
    assert_eq!(
        (bundle.revision, newest.missing),
        (first.clone(), Stage::Semantic)
    );
    assert_eq!(bundle.items.len(), 2);
    assert_eq!(bundle.standing.finished, all);

    // The model cannot be asked, so words answer from the newer state.
    let ask = ContextRequest::new("new");
    let error_of = |bundle: &ContextBundle| match &bundle.embedding {
        EmbeddingUse::Unavailable { reason } => reason.clone(),
        used => panic!("{used:?}"),
    };
    let without = Retriever {
        snapshots: Arc::new(editor.store.clone()),
        embedder: None,
    };
    let bundle = without.context_for_task(&s, &at, &ask).await?;
    assert_eq!(bundle.revision, second);
    assert!(error_of(&bundle).contains("no embedding model"));
    // With a model the older state answers, because only that one has vectors.
    let bundle = retriever.context_for_task(&s, &at, &ask).await?;
    let newest = bundle.standing.newer.unwrap();
    assert_eq!(
        (bundle.revision, newest.missing),
        (first.clone(), Stage::Vectors)
    );
    assert!(
        failed(Some(newest.state))
            .unwrap()
            .contains("the model is off")
    );

    // Unsaved typing does not get calls, and the answer says that none are planned.
    let typed = editor.type_in("src/lib.rs", LIB.trim_end()).await;
    runner.settle().await?;
    let bundle = callers(&a).await?;
    let newest = bundle.standing.newer.unwrap();
    assert_eq!((bundle.revision, newest.revision), (first.clone(), typed));
    assert_eq!(
        (newest.missing, newest.state),
        (Stage::Semantic, StageState::NotPlanned)
    );

    // An outdated result says so where it is used.
    editor.model.is_off.store(false, Ordering::SeqCst);
    editor.save("src/lib.rs", LIB).await;
    editor.provider.set_computer(Known::Value("new".into()));
    *editor.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    runner.settle().await?;
    let bundle = callers(&a).await?;
    assert_eq!((bundle.revision, bundle.standing.newer), (first, None));
    assert_eq!(bundle.standing.outdated, [Stage::Semantic]);
    assert_eq!(lookup("demo::a").await?.standing.outdated, []);
    Ok(())
}

/// A connection past the store.
async fn direct(editor: &Editor) -> sqlx::SqliteConnection {
    let mut files = vec![editor.data.path().to_path_buf()];
    while let Some(path) = files.pop() {
        if path.is_dir() {
            let entries = std::fs::read_dir(path).unwrap();
            files.extend(entries.map(|entry| entry.unwrap().path()));
        } else if path.extension().is_some_and(|ending| ending == "db") {
            let options = sqlx::sqlite::SqliteConnectOptions::new().filename(path);
            return options.connect().await.unwrap();
        }
    }
    panic!("no project file");
}

/// As a full disk does: SQLite takes the change back and reports an error.
#[tokio::test]
async fn a_result_that_cannot_be_stored_takes_nothing_away() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner();
    runner.settle().await?;
    let first = editor.at.clone();
    let mut direct = direct(&editor).await;
    let full = "BEGIN SELECT RAISE(ABORT, 'the disk is full'); END";
    let no_result = format!("CREATE TRIGGER t1 BEFORE INSERT ON result WHEN NEW.stage = 1 {full}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(no_result))
        .execute(&mut direct)
        .await?;

    let second = editor.save("src/lib.rs", "pub fn b() {}\n").await;
    runner.settle().await?;
    let reason = failed(editor.state(&second, Stage::Semantic).await).unwrap();
    assert!(reason.contains("the disk is full"), "{reason}");
    assert_eq!(editor.answering(true).await, Some(first.clone()));
    editor.check().await;

    // Not even the failure can be noted. Then nothing goes on, and the owner is told.
    let no_attempt = format!("CREATE TRIGGER t2 BEFORE INSERT ON attempt {full}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(no_attempt))
        .execute(&mut direct)
        .await?;
    let third = editor.save("src/lib.rs", "pub fn c() {}\n").await;
    let error = runner.settle().await.unwrap_err();
    assert!(error.to_string().contains("the disk is full"), "{error}");
    assert_eq!(editor.answering(false).await, Some(second));
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = told.clone();
    let runner = editor.runner_on(
        &editor.store,
        RunnerOptions {
            report: Arc::new(move |text| sink.lock().unwrap().push(text.to_owned())),
            ..quick()
        },
    );
    let running = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    until("a report", async || !told.lock().unwrap().is_empty()).await;
    assert!(told.lock().unwrap()[0].contains("the disk is full"));

    // There is room again, and the runner goes on by itself.
    sqlx::raw_sql("DROP TRIGGER t1; DROP TRIGGER t2")
        .execute(&mut direct)
        .await?;
    direct.close().await?;
    until("all stages", async || {
        editor.finished(&third).await == [true; 3]
    })
    .await;
    runner.stop();
    running.await?;
    editor.check().await;
    Ok(())
}

/// Another program writes for longer than a writer waits.
#[tokio::test]
async fn a_result_is_not_lost_because_it_had_to_wait() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner();
    runner.settle().await?;
    let mut direct = direct(&editor).await;
    let at = editor.save("src/lib.rs", "pub fn b() {}\n").await;
    let (hold, held) = tokio::sync::oneshot::channel();
    let hold = std::sync::Mutex::new(Some(hold));
    *editor.provider.during.lock().unwrap() = Some(Box::new(move |_| {
        let _ = hold.lock().unwrap().take().unwrap().send(());
        std::thread::sleep(Duration::from_millis(300));
    }));
    let blocker = tokio::spawn(async move {
        held.await.unwrap();
        sqlx::raw_sql("BEGIN IMMEDIATE")
            .execute(&mut direct)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(7)).await;
        sqlx::raw_sql("COMMIT").execute(&mut direct).await.unwrap();
    });
    let start = Instant::now();
    runner.settle().await?;
    assert!(start.elapsed() > Duration::from_secs(5));
    blocker.await?;
    assert_eq!((editor.finished(&at).await, editor.runs()), ([true; 3], 2));
    Ok(())
}

/// Test 5 of the plan: each saved state has its own mark in a name, a call, a document and the
/// vectors. An answer may only hold the mark of the revision that it names.
#[tokio::test(flavor = "multi_thread")]
async fn every_answer_comes_from_one_revision() -> Test {
    let mut editor = Editor::open(&[("src/lib.rs", "pub fn same() {}\n")]).await;
    let runner = editor.runner_on(&editor.store, quick_and_clean());
    let running = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    let marks: Arc<std::sync::Mutex<BTreeMap<RevisionId, u32>>> = Arc::default();
    let is_over = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for reader in 0..3 {
        // One in the same program, the others as another program would.
        let store = match reader {
            0 => editor.store.clone(),
            _ => SqliteStore::new(editor.data.path()),
        };
        let retriever = Retriever {
            snapshots: Arc::new(store.clone()),
            embedder: (reader != 2).then(|| editor.model.clone() as Arc<dyn EmbeddingProvider>),
        };
        let (s, marks, is_over) = (editor.scope.clone(), marks.clone(), is_over.clone());
        readers.push(tokio::spawn(async move {
            let at = workspace();
            let mut seen = std::collections::BTreeSet::new();
            let mut check = |revision: &RevisionId, names: Vec<String>| {
                let own = marks.lock().unwrap().get(revision).copied();
                for name in names {
                    let Some(at) = name.find("mark_") else {
                        continue;
                    };
                    let digits = name[at + 5..].chars().take_while(char::is_ascii_digit);
                    let mark: u32 = digits.collect::<String>().parse().unwrap();
                    assert_eq!(Some(mark), own, "{name}");
                    seen.insert(mark);
                }
            };
            while !is_over.load(Ordering::SeqCst) {
                let found = retriever.symbol_lookup(&s, &at, "demo::same", 1).await;
                let Ok(found) = found else { continue };
                let same = key_of(&found);
                let ask = ContextRequest::new("mark");
                let request = SubjectRequest {
                    min_grade: EvidenceGrade::Inferred,
                    ..SubjectRequest::new(same)
                };
                let words = retriever.context_for_task(&s, &at, &ask).await;
                let calls = retriever.impact_of(&s, &at, &request).await;
                for bundle in [words, calls].into_iter().flatten() {
                    let texts = bundle.items.iter();
                    let texts = texts.flat_map(|i| [i.qualified_name.clone(), i.text.clone()]);
                    check(&bundle.revision, texts.collect());
                }
                let found = retriever.symbol_lookup(&s, &at, "mark_", 5).await.unwrap();
                let names = found.found.iter().map(|(_, info)| info.name.clone());
                check(&found.revision, names.collect());
            }
            drop(retriever);
            store.close().await;
            seen.len()
        }));
    }
    let start = Instant::now();
    let mut mark = 0;
    while mark < 20 || start.elapsed() < Duration::from_secs(5) {
        mark += 1;
        let code = format!("pub fn same() {{}}\npub fn mark_{mark}() {{ same(); }}\n");
        let note = format!("# Notes\n\nSee `demo::mark_{mark}`.\n");
        // The reader must know the mark before anybody can read it.
        let mut files = editor.files.clone();
        files.insert("src/lib.rs".into(), code.clone());
        files.insert("README.md".into(), note.clone());
        let tree = tempfile::tempdir()?;
        let list: Vec<_> = files
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        write(tree.path(), &list)?;
        let elsewhere = tempfile::tempdir()?;
        let elsewhere = SqliteStore::new(elsewhere.path());
        let (revision, _) = accept(&elsewhere, &editor.scope, tree.path()).await?;
        elsewhere.close().await;
        marks.lock().unwrap().insert(revision, mark);
        let changed = [("src/lib.rs", Some(&*code)), ("README.md", Some(&*note))];
        editor.send(mark % 3 != 0, &changed).await;
        tokio::time::sleep(Duration::from_millis(u64::from(mark % 4) * 60)).await;
    }
    editor.send(true, &[]).await;
    until("all stages", async || {
        editor.finished(&editor.at).await == [true; 3]
    })
    .await;
    is_over.store(true, Ordering::SeqCst);
    for reader in readers {
        assert!(reader.await? > 1, "it saw no change");
    }
    runner.stop();
    running.await?;
    editor.check().await;
    Ok(())
}

const CHILD: &str = "CIE_TEST_EDITOR_CHILD";

/// Not a test of its own: the program that the next test kills.
#[tokio::test(flavor = "multi_thread")]
async fn child_that_edits_until_it_is_killed() {
    let Some(folder) = std::env::var_os(CHILD) else {
        return;
    };
    let editor = Editor::open(&[]).await;
    let mut editor = Editor {
        store: SqliteStore::new(folder),
        ..editor
    };
    let tree = tempfile::tempdir().unwrap();
    write(tree.path(), &[("Cargo.toml", MANIFEST)]).unwrap();
    let opened = accept(&editor.store, &editor.scope, tree.path()).await;
    editor.at = opened.unwrap().0;
    let runner = editor.runner_on(&editor.store, quick_and_clean());
    tokio::spawn(async move { runner.run().await });
    for change in std::process::id()..u32::MAX {
        let code = "pub fn a() { b(); }\nfn b() {}\n".repeat(20);
        let (path, text) = (
            format!("src/m{}.rs", change % 12),
            format!("// {change}\n{code}"),
        );
        let changed = [(path.as_str(), Some(text.as_str()))];
        editor.send(change % 3 == 0, &changed).await;
        tokio::time::sleep(Duration::from_millis(u64::from(change % 7) * 20)).await;
    }
}

#[tokio::test]
async fn a_killed_program_is_continued() -> Test {
    let editor = Editor::open(&[]).await;
    let data = tempfile::tempdir()?;
    let mut answered = 0;
    for round in 0..40u64 {
        if round >= 6 && answered > 0 {
            break;
        }
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "child_that_edits_until_it_is_killed"])
            .env(CHILD, data.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        tokio::time::sleep(Duration::from_millis(900 + 170 * round)).await;
        child.kill()?;
        child.wait()?;
        let store = SqliteStore::new(data.path());
        let Ok(found) = store.check(&editor.scope).await else {
            assert_eq!(answered, 0);
            continue;
        };
        assert_eq!(found, Vec::<String>::new(), "round {round}");
        // The next program finishes what this one has begun.
        assert!(editor.runner_on(&store, quick()).settle().await?);
        let newest = store.current(&editor.scope, &workspace()).await?;
        let newest = newest.expect("a workspace").revision_id;
        let (at, needed) = (workspace(), Needed::default());
        let names = store.answering(&editor.scope, &at, &needed);
        let names = names.await?.expect("names");
        assert_eq!(cie_retrieval::Snapshot::revision(&names), &newest);
        drop(names);
        let due = store.due(&editor.scope).await?;
        assert_eq!(due.workspaces[0].answers_calls, due.workspaces[0].saved);
        assert!(due.requested.is_empty(), "{due:?}");
        answered += 1;
        store.close().await;
    }
    assert!(answered > 0, "the program was always killed too early");
    Ok(())
}

/// Two programs send changes at once. Each change is in the end part of the workspace.
#[tokio::test(flavor = "multi_thread")]
async fn two_programs_send_changes_and_none_is_lost() -> Test {
    let editor = Editor::open(&[("src/lib.rs", LIB)]).await;
    let runner = editor.runner_on(&editor.store, quick());
    let running = tokio::spawn({
        let runner = runner.clone();
        async move { runner.run().await }
    });
    let mut writers = Vec::new();
    for writer in 0..2 {
        let (store, s) = (SqliteStore::new(editor.data.path()), editor.scope.clone());
        let mut follows = editor.at.clone();
        writers.push(tokio::spawn(async move {
            for number in 0..25 {
                let path = format!("src/w{writer}_{number}.rs");
                let code = format!("pub fn f{number}() {{}}\n");
                loop {
                    let change = WorkspaceChange {
                        workspace: workspace(),
                        follows: follows.clone(),
                        saved: number % 2 == 0,
                        changed: vec![(path.clone(), code.clone().into_bytes())],
                        removed: Vec::new(),
                    };
                    match accept_change(&store, &s, &change, &IngestRules::default()).await {
                        Ok(accepted) => {
                            follows = accepted.revision_id;
                            break;
                        }
                        Err(IngestionError::MovedOn { current }) => {
                            follows = current.expect("it is open");
                        }
                        Err(error) => panic!("{error}"),
                    }
                }
                // Every answer comes from one revision, which has every entity it names.
                let needed = Needed {
                    semantic: number % 2 == 0,
                    vectors: None,
                };
                let snapshot = store.answering(&s, &workspace(), &needed).await.unwrap();
                if let Some(mut snapshot) = snapshot {
                    let user = find_entities(&mut snapshot, "demo::user", 1).await.unwrap();
                    let request = TraversalRequest {
                        start: vec![user[0].1.key.clone()],
                        direction: Direction::Both,
                        ..Default::default()
                    };
                    let found = traverse_levels(&mut snapshot, &request).await.unwrap();
                    let keys: Vec<_> = found.nodes.iter().map(|node| node.key.clone()).collect();
                    let known = cie_graph::GraphLevels::present(&mut snapshot, &keys).await;
                    assert_eq!(known.unwrap().len(), keys.len());
                }
            }
            store.close().await;
        }));
    }
    for writer in writers {
        writer.await?;
    }
    let (store, s) = (&editor.store, &editor.scope);
    let last = store.current(s, &workspace()).await?.unwrap().revision_id;
    let files = RevisionStore::files(store, s, &last).await?.unwrap();
    assert_eq!(files.files().len(), 2 + 50);
    store.request(s, &workspace()).await?;
    until("all stages", async || {
        editor.finished(&last).await == [true; 3]
    })
    .await;
    runner.stop();
    running.await?;
    editor.check().await;
    Ok(())
}
