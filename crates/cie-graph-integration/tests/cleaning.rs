//! What cleaning up keeps and what it takes (plan of Phase 5, test 9).

mod common;

use cie_core::{
    DeploymentReport, EventHistory, ProducerRef, RevisionId, RevisionRef, Stage, TenantScope,
};
use cie_indexing::{Embedding, EmbeddingProvider, HashingEmbedding, SpaceId};
use cie_ingestion::{IngestRules, RevisionStore, WorkspaceChange, accept_change};
use cie_retrieval::{Needed, Snapshot as _};
use cie_sqlite_store::{SqliteStore, StoreOptions};
use cie_sync::{
    Cleaned, Cleaner, Deployments, Events, Indexer, Keep, Runner, RunnerOptions, SyncStore,
};
use common::file::{Everything, Guesses, accept_commit, scope, workspace, write};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Test = Result<(), Box<dyn std::error::Error>>;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";

fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as i64
}

/// After so many days.
fn in_days(days: i64) -> Keep {
    Keep {
        now: now() + days * 24 * 60 * 60 * 1000,
        saved: Keep::WEEK,
        events: Keep::WEEK,
    }
}

struct Setup {
    store: SqliteStore,
    scope: TenantScope,
    data: tempfile::TempDir,
    at: RevisionId,
    runner: Arc<Runner<SqliteStore>>,
}

fn runner(store: &SqliteStore, scope: &TenantScope, options: RunnerOptions) -> Runner<SqliteStore> {
    let model: Arc<dyn EmbeddingProvider> = Arc::new(HashingEmbedding);
    let (store, provider) = (Arc::new(store.clone()), Arc::new(Guesses::default()));
    Runner::new(store, provider, Some(model), scope.clone(), options)
}

impl Setup {
    /// A workspace at a commit named `a…`, with all stages finished.
    async fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        let store = SqliteStore::with_options(StoreOptions {
            folder: data.path().into(),
            allow_unknown_drive: false,
            trusted_reporters: vec!["ci".into()],
        });
        let scope = scope("cleaning");
        let runner = Arc::new(runner(&store, &scope, RunnerOptions::default()));
        let tree = tempfile::tempdir().unwrap();
        let files = [
            ("Cargo.toml", MANIFEST),
            ("src/lib.rs", "pub fn base() {}\n"),
        ];
        write(tree.path(), &files).unwrap();
        let sha = "a".repeat(40);
        let commit = accept_commit(&store, &scope, tree.path(), &sha);
        let at = commit.await.unwrap();
        let base = commit_ref('a');
        let opened = store.open_workspace(&scope, &workspace(), &base).await;
        assert_eq!(opened.unwrap().revision_id, at);
        assert!(runner.settle().await.unwrap());
        Self {
            store,
            scope,
            data,
            at,
            runner,
        }
    }

    async fn change(&mut self, saved: bool, path: &str, text: &str) -> RevisionId {
        let change = WorkspaceChange {
            workspace: workspace(),
            follows: self.at.clone(),
            saved,
            changed: vec![(path.into(), text.as_bytes().to_vec())],
            removed: Vec::new(),
        };
        let rules = IngestRules::default();
        let accepted = accept_change(&self.store, &self.scope, &change, &rules);
        self.at = accepted.await.unwrap().revision_id;
        self.at.clone()
    }

    async fn code(&mut self, saved: bool, name: &str) -> RevisionId {
        let text = format!("/// Says {name}.\npub fn {name}() {{ {name}(); }}\n");
        self.change(saved, "src/lib.rs", &text).await
    }

    async fn settle(&self) {
        assert!(self.runner.settle().await.unwrap());
    }

    async fn is_there(&self, revision: &RevisionId) -> bool {
        let files = RevisionStore::files(&self.store, &self.scope, revision).await;
        files.unwrap().is_some()
    }

    /// Cleans up as the preview said.
    async fn clean(&self, keep: &Keep) -> Cleaned {
        clean(&self.store, &self.scope, keep).await
    }

    async fn answering(&self, semantic: bool) -> Option<RevisionId> {
        let vectors = semantic.then(|| HashingEmbedding.space());
        let needed = Needed { semantic, vectors };
        let found = self
            .store
            .answering(&self.scope, &workspace(), &needed)
            .await;
        found.unwrap().map(|found| found.revision().clone())
    }

    async fn direct(&self) -> sqlx::SqliteConnection {
        use sqlx::Connection;
        let tenant = self.data.path().join(self.scope.tenant_id.as_str());
        let file = tenant.join(format!("{}.db", self.scope.project_id.as_str()));
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(file);
        sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap()
    }

    /// How many rows each table has that can grow with every save.
    async fn rows(&self) -> BTreeMap<&'static str, i64> {
        let mut connection = self.direct().await;
        let mut out = BTreeMap::new();
        for table in [
            "revision",
            "manifest",
            "artifact",
            "content",
            "result",
            "run",
            "attempt",
            "fact_set",
            "result_set",
            "entity",
            "set_entity",
            "set_relationship",
            "set_chunk",
            "text",
            "term",
            "text_word",
            "text_vector",
        ] {
            let sql = sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
            let count = sqlx::query_scalar(sql).fetch_one(&mut connection).await;
            out.insert(table, count.unwrap());
        }
        out
    }
}

fn commit_ref(digit: char) -> RevisionRef {
    RevisionRef::Git {
        sha: digit.to_string().repeat(40),
    }
}

async fn clean(store: &SqliteStore, s: &TenantScope, keep: &Keep) -> Cleaned {
    let expected = store.preview_cleaning(s, keep).await.unwrap();
    let lead = store.lead(s).await.unwrap().expect("no stage runs");
    let never = AtomicBool::new(false);
    let done = store.clean(s, keep, &lead, &never).await.unwrap();
    assert_eq!(done, expected);
    let left = store.preview_cleaning(s, keep).await.unwrap();
    assert!(left.is_nothing(), "{left:?}");
    assert_eq!(store.check(s).await.unwrap(), Vec::<String>::new());
    done
}

#[tokio::test]
async fn every_state_that_is_needed_stays_and_the_others_go() -> Test {
    let mut setup = Setup::new().await;
    let base = setup.at.clone();
    let old = setup.code(true, "old").await;
    setup.settle().await;
    let typed = setup.code(false, "typed").await;
    setup.settle().await;
    let calls = setup.code(true, "calls").await;
    setup.settle().await;
    let names = setup.code(false, "names").await;
    setup.settle().await;
    // Its stages are still due, and so are those of the state after it.
    let saved = setup.code(true, "saved").await;
    let present = setup.code(false, "present").await;
    let (store, s) = (&setup.store, &setup.scope);
    assert_eq!(setup.answering(false).await, Some(names.clone()));
    assert_eq!(setup.answering(true).await, Some(calls.clone()));
    let before = Everything::of(store, s, &calls).await;
    let at = store.event_position(s).await?;

    let gone = setup.clean(&in_days(0)).await;
    assert_eq!(gone.revisions, std::slice::from_ref(&typed));
    assert!(gone.contents == 1 && gone.content_bytes > 20, "{gone:?}");
    assert!(
        gone.words > 0 && gone.entities > 0 && gone.runs > 0,
        "{gone:?}"
    );
    // Six days later, the older saved state is still there. After another two it is not.
    assert!(setup.clean(&in_days(6)).await.is_nothing());
    let gone = setup.clean(&in_days(8)).await;
    assert_eq!(gone.revisions, std::slice::from_ref(&old));
    assert_eq!(gone.events, at.number);
    for one in [&base, &calls, &names, &saved, &present] {
        assert!(setup.is_there(one).await);
    }
    assert_eq!(setup.answering(false).await, Some(names));
    assert_eq!(setup.answering(true).await, Some(calls.clone()));
    assert!(Everything::of(store, s, &calls).await == before);

    // Who has read all events misses none. Others have to begin anew.
    let after = |number| store.events_after(s, &at.generation, number, 10);
    assert_eq!(after(at.number).await?, EventHistory::Events(Vec::new()));
    assert_eq!(after(at.number - 1).await?, EventHistory::NotAvailable);
    // Whoever comes back to a state that is gone brings its files, and its stages run again.
    let again = setup.code(true, "typed").await;
    assert_eq!(again, typed);
    setup.settle().await;
    assert_eq!(setup.answering(true).await, Some(typed.clone()));
    let EventHistory::Events(events) = setup
        .store
        .events_after(&setup.scope, &at.generation, at.number, 10)
        .await?
    else {
        panic!("events are missing");
    };
    assert_eq!(events[0].number(), at.number + 1, "no number is used twice");

    // The workspace needs only this state and its base now. The file holds what a new one does.
    setup.clean(&in_days(8)).await;
    let mut new = Setup::new().await;
    new.code(true, "typed").await;
    new.settle().await;
    assert_eq!(setup.rows().await, new.rows().await);

    // Closing releases all its states, and the commit stays.
    setup
        .store
        .close_workspace(&setup.scope, &workspace())
        .await?;
    let gone = setup.clean(&in_days(0)).await;
    assert_eq!(gone.revisions, [typed]);
    assert!(setup.is_there(&base).await);
    Ok(())
}

#[tokio::test]
async fn the_week_begins_when_the_workspace_leaves_a_state() -> Test {
    let mut setup = Setup::new().await;
    setup.code(true, "saved").await;
    setup.code(false, "one").await;
    let sql = "SELECT left_at FROM reference_move WHERE reference = 'workspace:project' \
               AND number = 2";
    let mut direct = setup.direct().await;
    let left: Option<i64> = sqlx::query_scalar(sql).fetch_one(&mut direct).await?;
    assert!(left.is_some());
    tokio::time::sleep(Duration::from_millis(20)).await;
    // The state that came next is gone, but that changes nothing.
    setup.code(false, "two").await;
    setup.code(true, "three").await;
    assert_eq!(setup.clean(&in_days(0)).await.revisions.len(), 2);
    let after: Option<i64> = sqlx::query_scalar(sql).fetch_one(&mut direct).await?;
    assert_eq!(after, left);
    let mut keep = in_days(0);
    keep.now = left.unwrap() + Keep::WEEK.as_millis() as i64;
    assert_eq!(setup.clean(&keep).await.revisions, []);
    keep.now += 1;
    assert_eq!(setup.clean(&keep).await.revisions.len(), 1);
    Ok(())
}

/// Between two moves to one state lay another, which is gone. The age counts from the last.
#[tokio::test]
async fn an_answer_does_not_become_older() -> Test {
    let mut setup = Setup::new().await;
    setup.code(true, "a").await;
    setup.settle().await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    setup.code(false, "b").await;
    setup.code(true, "a").await;
    let gone = setup.clean(&in_days(0)).await;
    assert_eq!(gone.revisions.len(), 1);
    let (needed, at) = (Needed::default(), workspace());
    let answer = setup.store.answering(&setup.scope, &at, &needed);
    let answer = answer.await?.expect("names");
    assert!(answer.standing().age_ms < 1_400, "{:?}", answer.standing());
    Ok(())
}

#[tokio::test]
async fn a_commit_goes_only_if_nothing_needs_it() -> Test {
    let setup = Setup::new().await;
    let (store, s) = (&setup.store, &setup.scope);
    let tree = tempfile::tempdir()?;
    write(
        tree.path(),
        &[("Cargo.toml", MANIFEST), ("src/lib.rs", "fn other() {}\n")],
    )?;
    let mut ids = Vec::new();
    for digit in ['b', 'c', 'd'] {
        write(
            tree.path(),
            &[("src/lib.rs", &format!("fn {digit}() {{}}\n"))],
        )?;
        let id = accept_commit(store, s, tree.path(), &digit.to_string().repeat(40)).await?;
        let indexer = Indexer {
            store,
            provider: &Guesses::default(),
            embedder: Some(&HashingEmbedding),
        };
        indexer.index(s, &id).await?;
        ids.push(id);
    }
    let report = DeploymentReport {
        reporter: ProducerRef::new("ci", "1"),
        record_id: "1".into(),
        environment: "production".into(),
        service: "api".into(),
        commit: "b".repeat(40),
        started: 10,
        ended: Some(20),
        package: None,
    };
    store.record_deployment(s, &report).await?;
    // Commits stay, however old they are.
    let gone = setup.clean(&in_days(1_000)).await;
    assert_eq!(gone.revisions, []);

    let refused = |digit| async move {
        let error = store.remove_commit(s, &commit_ref(digit)).await;
        error.unwrap_err().to_string()
    };
    assert!(refused('b').await.contains("deployed at production/api"));
    assert!(refused('a').await.contains("based on"));
    assert!(store.remove_commit(s, &workspace()).await.is_err());
    assert!(!store.remove_commit(s, &commit_ref('e')).await?);
    let at = store.event_position(s).await?;
    assert!(store.remove_commit(s, &commit_ref('c')).await?);
    let events = store.events_after(s, &at.generation, at.number, 10).await?;
    let EventHistory::Events(events) = events else {
        panic!("events are missing");
    };
    // One for each stage: from this revision to nothing.
    assert_eq!(events.len(), 3);
    for event in events {
        let cie_core::Event::Stage(event) = event else {
            panic!("{event:?}");
        };
        assert_eq!((event.before.as_ref(), event.after), (Some(&ids[1]), None));
    }
    assert_eq!(setup.clean(&in_days(0)).await.revisions, [ids[1].clone()]);
    assert!(setup.is_there(&ids[0]).await && setup.is_there(&ids[2]).await);
    let records = store.deployments(s, "production", "api").await?;
    assert_eq!(records[0].report, report);

    // Without its workspace, the first commit can go too.
    store.close_workspace(s, &workspace()).await?;
    assert!(store.remove_commit(s, &commit_ref('a')).await?);
    assert!(store.remove_commit(s, &commit_ref('d')).await?);
    setup.clean(&in_days(0)).await;
    assert!(setup.is_there(&ids[0]).await);
    assert_eq!(setup.rows().await["revision"], 1);
    Ok(())
}

/// Another program types, goes back to states that are just being removed, and hands in their
/// contents again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn others_can_work_while_it_cleans() -> Test {
    let mut setup = Setup::new().await;
    for state in 0..12 {
        for file in 0..40 {
            let code = format!("/// Number {state}.\npub fn f{file}_{state}() {{}}\n").repeat(3);
            setup.change(true, &format!("src/m{file}.rs"), &code).await;
        }
        setup.settle().await;
    }
    let is_over = Arc::new(AtomicBool::new(false));
    let other = SqliteStore::new(setup.data.path());
    let writer = tokio::spawn({
        let (s, is_over, mut at) = (setup.scope.clone(), is_over.clone(), setup.at.clone());
        async move {
            let mut longest = Duration::ZERO;
            let mut count = 0;
            while !is_over.load(Ordering::SeqCst) || count < 30 {
                count += 1;
                let (file, state) = (count % 40, count % 12);
                let code = format!("/// Number {state}.\npub fn f{file}_{state}() {{}}\n");
                let change = WorkspaceChange {
                    workspace: workspace(),
                    follows: at,
                    saved: count % 2 == 0,
                    changed: vec![(format!("src/m{file}.rs"), code.repeat(3).into_bytes())],
                    removed: Vec::new(),
                };
                let start = Instant::now();
                let rules = IngestRules::default();
                let accepted = accept_change(&other, &s, &change, &rules).await.unwrap();
                longest = longest.max(start.elapsed());
                at = accepted.revision_id;
                assert!(other.current(&s, &workspace()).await.unwrap().is_some());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            other.close().await;
            (at, longest)
        }
    });
    let (store, s) = (&setup.store, &setup.scope);
    let lead = store.lead(s).await?.expect("no stage runs");
    let never = AtomicBool::new(false);
    let mut gone = 0;
    for _ in 0..4 {
        let done = store.clean(s, &in_days(8), &lead, &never).await?;
        assert!(done.is_finished);
        gone += done.revisions.len();
    }
    drop(lead);
    is_over.store(true, Ordering::SeqCst);
    let (at, longest) = writer.await?;
    assert!(gone > 400, "{gone}");
    assert!(longest < Duration::from_secs(3), "{longest:?}");
    assert_eq!(store.check(s).await?, Vec::<String>::new());
    assert_eq!(
        store.current(s, &workspace()).await?.unwrap().revision_id,
        at
    );
    setup.at = at;
    // The last change may have been typed only, and then it gets no calls.
    let saved = setup.code(true, "last").await;
    setup.settle().await;
    assert_eq!(setup.answering(true).await, Some(saved));
    setup.clean(&in_days(8)).await;
    Ok(())
}

#[tokio::test]
async fn cleaning_ends_when_it_is_told_to_and_can_go_on() -> Test {
    let mut setup = Setup::new().await;
    setup.code(false, "one").await;
    setup.code(false, "two").await;
    let before = setup.rows().await;
    let (store, s, keep) = (&setup.store, &setup.scope, in_days(8));
    let lead = store.lead(s).await?.expect("no stage runs");
    let done = store.clean(s, &keep, &lead, &AtomicBool::new(true)).await?;
    assert!(!done.is_finished && done.is_nothing(), "{done:?}");
    assert_eq!(setup.rows().await, before);
    drop(lead);
    assert_eq!(setup.clean(&keep).await.revisions.len(), 1);
    Ok(())
}

/// A program cleans up at its start, stops for a stage, and goes on later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stage_does_not_wait_for_cleaning() -> Test {
    let mut setup = Setup::new().await;
    for number in 0..900 {
        setup.code(false, &format!("typed_{number}")).await;
    }
    setup.settle().await;
    let options = RunnerOptions {
        quiet: Duration::from_millis(30),
        poll: Duration::from_millis(30),
        ..RunnerOptions::default()
    };
    let provider = Arc::new(Guesses::default());
    // While a stage runs, nothing is deleted. The stage ends only when the test has looked.
    let (began, begins) = std::sync::mpsc::channel::<()>();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let program = Arc::new(Runner::new(
        Arc::new(setup.store.clone()),
        provider.clone(),
        Some(Arc::new(HashingEmbedding)),
        setup.scope.clone(),
        options,
    ));
    let running = tokio::spawn({
        let program = program.clone();
        async move { program.run().await }
    });
    let states = async || setup.rows().await["revision"];
    let start = Instant::now();
    while states().await > 890 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "it does not clean"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    *provider.during.lock().unwrap() = Some(Box::new(move |_| {
        let _ = began.send(());
        let _ = wait.lock().unwrap().recv();
    }));
    let saved = setup.code(true, "saved").await;
    let begins = tokio::task::spawn_blocking(move || begins.recv_timeout(Duration::from_secs(30)));
    begins.await?.expect("the stage waits for the cleaning");
    let before = setup.rows().await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let after = setup.rows().await;
    for table in ["revision", "manifest", "artifact", "content", "entity"] {
        assert_eq!(
            before[table], after[table],
            "{table}: it cleans beside a stage"
        );
    }
    go.send(())?;
    let start = Instant::now();
    while setup.answering(true).await != Some(saved.clone()) {
        assert!(start.elapsed() < Duration::from_secs(30), "no calls");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let start = Instant::now();
    while setup.rows().await["revision"] > 2 {
        assert!(
            start.elapsed() < Duration::from_secs(40),
            "it never goes on"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    program.stop();
    running.await?;
    assert_eq!(setup.store.check(&setup.scope).await?, Vec::<String>::new());
    Ok(())
}

/// The same vectors under another name.
struct Other;

#[async_trait::async_trait]
impl EmbeddingProvider for Other {
    fn model(&self) -> &str {
        "other"
    }

    fn dimension(&self) -> usize {
        HashingEmbedding.dimension()
    }

    fn space(&self) -> SpaceId {
        SpaceId("other".into())
    }

    async fn embed_documents(&self, texts: &[&str]) -> cie_indexing::Result<Vec<Embedding>> {
        HashingEmbedding.embed_documents(texts).await
    }

    async fn embed_query(&self, text: &str) -> cie_indexing::Result<Embedding> {
        HashingEmbedding.embed_query(text).await
    }
}

#[tokio::test]
async fn an_old_model_goes_with_its_vectors() -> Test {
    let mut setup = Setup::new().await;
    let at = setup.code(true, "a").await;
    setup.settle().await;
    let (store, s) = (&setup.store, &setup.scope);
    let before = Everything::of(store, s, &at).await;
    let vectors = setup.rows().await["text_vector"];
    store.enable_model(s, &Other).await?;
    let indexer = Indexer {
        store,
        provider: &Guesses::default(),
        embedder: Some(&Other),
    };
    indexer.index(s, &at).await?;
    assert!(setup.rows().await["text_vector"] > vectors);
    let error = store.remove_model(s, &HashingEmbedding.space()).await;
    assert!(
        error
            .unwrap_err()
            .to_string()
            .contains("answers the questions")
    );
    store.remove_model(s, &Other.space()).await?;
    assert_eq!(setup.rows().await["text_vector"], vectors);
    assert_eq!(store.models(s).await?.len(), 1);
    assert!(store.remove_model(s, &Other.space()).await.is_err());
    assert_eq!(store.check(s).await?, Vec::<String>::new());
    assert!(Everything::of(store, s, &at).await == before);
    let space = HashingEmbedding.space();
    let finished = store.vector_result(s, &at, &space);
    assert!(finished.await?.is_some());
    Ok(())
}

#[tokio::test]
async fn the_file_stops_growing_and_can_become_smaller() -> Test {
    let mut setup = Setup::new().await;
    let tenant = setup.data.path().join(setup.scope.tenant_id.as_str());
    let file = tenant.join(format!("{}.db", setup.scope.project_id.as_str()));
    let mut sizes = Vec::new();
    for round in 0..4 {
        for number in 0..40 {
            let code = format!("// {round} {number}\n").repeat(3_000);
            setup.change(false, "src/lib.rs", &code).await;
        }
        setup.settle().await;
        setup.clean(&in_days(8)).await;
        let log = SyncStore::empty_log(&setup.store, &setup.scope, Duration::from_secs(5));
        assert!(log.await?.is_empty);
        sizes.push(std::fs::metadata(&file)?.len());
    }
    assert!(sizes[3] < sizes[0] * 11 / 10, "{sizes:?}");
    let at = setup.code(true, "last").await;
    setup.settle().await;
    let before = Everything::of(&setup.store, &setup.scope, &at).await;
    setup.store.compact(&setup.scope).await?;
    let small = std::fs::metadata(&file)?.len();
    assert!(small < sizes[3] / 2, "{small} {sizes:?}");
    assert!(Everything::of(&setup.store, &setup.scope, &at).await == before);
    assert_eq!(setup.store.check(&setup.scope).await?, Vec::<String>::new());
    let attempt = SyncStore::attempt(&setup.store, &setup.scope, &at, Stage::Syntax);
    assert!(attempt.await?.is_none());
    Ok(())
}
