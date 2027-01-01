//! Measures CIE for the report of Phase 5. It gives numbers and no verdict.
//!
//! `cargo run --release -p cie-graph-integration --example measure -- <what> <data folder> ...`
//!
//! - `saves <data> <folder of states>`: each folder in it is one state, in the order of their
//!   names. Plays them as saves with the real rust-analyzer.
//! - `edits <data> <project>`: single edits without saving, with several pauses, also from
//!   another program.
//! - `typing <data> <project> <changes>`: many changes, then cleaning up.
//! - `questions <data> <project> <seconds>`: another program asks, while this one rests and
//!   while it writes and cleans up.
//! - `generated <data> <files>`: a project of so many files that this program makes up.
//! - `project <data> <project>`: a first index, a change and a save, with rust-analyzer.
//! - `several <data> <project> <project> ...`: memory with all of them open and asked at once.
//!
//! The data folder must be new. `CIE_EMBEDDING_MODEL=<folder>` uses that model and not the
//! stand-in, and `CIE_BENCH_RECORD=<file>` writes the numbers down.

#[path = "../tests/common/mod.rs"]
mod common;

use cie_core::{EntityKey, EvidenceGrade, RevisionId, RuntimeMode, TenantScope};
use cie_graph::Direction;
use cie_indexing::{EmbeddingProvider, HashingEmbedding};
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, SourceConnector, SourceRef, WorkspaceChange,
    accept_change, accept_state,
};
use cie_local_embeddings::{BGE_QUERY_PREFIX, LocalEmbedding};
use cie_retrieval::{
    ContextRequest, Needed, NeighborhoodRequest, Retriever, SearchSources, Snapshot as _,
    SubjectRequest,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::scip::Index;
use cie_semantic::{
    Observation, ProjectFile, RustAnalyzerProvider, SemanticError, SemanticInput, SemanticProvider,
};
use cie_sqlite_store::SqliteStore;
use cie_sync::{
    ChangesRequest, Cleaner, Keep, Named, Runner, RunnerOptions, SyncStore, changes_between,
};
use common::file::{Guesses, scope, workspace};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type AnyResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Files = BTreeMap<String, Vec<u8>>;

/// Notes how long the real work of the provider took.
struct Timed<P> {
    inner: P,
    runs: Mutex<Vec<Duration>>,
}

impl<P: SemanticProvider> SemanticProvider for Timed<P> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn observe(&self, project: &[ProjectFile], forced: u64) -> Result<Observation, SemanticError> {
        self.inner.observe(project, forced)
    }

    fn observe_again(&self, before: &Observation) -> Result<Observation, SemanticError> {
        self.inner.observe_again(before)
    }

    fn analyze(&self, input: &SemanticInput) -> Result<Vec<Index>, SemanticError> {
        let started = Instant::now();
        let found = self.inner.analyze(input);
        self.runs.lock().unwrap().push(started.elapsed());
        found
    }
}

fn ms(time: Duration) -> f64 {
    (time.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Median, 95th percentile and slowest, in milliseconds.
fn summary(times: &[Duration]) -> Value {
    let mut all = times.to_vec();
    all.sort();
    if all.is_empty() {
        return Value::Null;
    }
    let at = |share: f64| ms(all[((all.len() - 1) as f64 * share).round() as usize]);
    json!({ "count": all.len(), "median": at(0.5), "p95": at(0.95), "slowest": at(1.0) })
}

struct Bench {
    store: SqliteStore,
    scope: TenantScope,
    data: PathBuf,
    embedder: Arc<dyn EmbeddingProvider>,
    at: Option<RevisionId>,
    files: Files,
    notes: Vec<(String, Value)>,
}

impl Bench {
    fn new(data: &Path) -> AnyResult<Self> {
        let embedder: Arc<dyn EmbeddingProvider> = match std::env::var_os("CIE_EMBEDDING_MODEL") {
            Some(model) => Arc::new(LocalEmbedding::load(Path::new(&model), BGE_QUERY_PREFIX)?),
            None => Arc::new(HashingEmbedding),
        };
        let mut bench = Self {
            store: SqliteStore::new(data),
            scope: scope("measure"),
            data: data.into(),
            embedder,
            at: None,
            files: Files::new(),
            notes: Vec::new(),
        };
        let model = bench.embedder.model().to_owned();
        bench.note("model", json!(model));
        Ok(bench)
    }

    fn note(&mut self, name: &str, value: Value) {
        println!("{name}: {value}");
        self.notes.push((name.into(), value));
    }

    fn runner<P: SemanticProvider + 'static>(
        &self,
        provider: &Arc<P>,
        options: RunnerOptions,
    ) -> Arc<Runner<SqliteStore>> {
        let (store, embedder) = (Arc::new(self.store.clone()), self.embedder.clone());
        let scope = self.scope.clone();
        let options = RunnerOptions {
            report: Arc::new(|text| eprintln!("{text}")),
            ..options
        };
        let runner = Runner::new(store, provider.clone(), Some(embedder), scope, options);
        Arc::new(runner)
    }

    /// The first state of the workspace.
    async fn open(&mut self, files: Files) -> AnyResult<Duration> {
        let tree = tempfile::tempdir()?;
        for (path, bytes) in &files {
            let path = tree.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, bytes)?;
        }
        let source = source(tree.path());
        let connector = LocalFilesystemConnector::default();
        let state = connector.collect(&self.scope, &source).await?;
        let started = Instant::now();
        let rules = IngestRules::default();
        let accepted = accept_state(&self.store, &self.scope, &state, &rules, true).await?;
        let needed = started.elapsed();
        self.at = Some(accepted.revision_id);
        self.files = files;
        Ok(needed)
    }

    /// Hands in what is different in `files`, as an editor does.
    async fn change(&mut self, saved: bool, files: Files) -> AnyResult<Duration> {
        let store = self.store.clone();
        self.change_on(&store, saved, files).await
    }

    async fn change_on(
        &mut self,
        store: &SqliteStore,
        saved: bool,
        files: Files,
    ) -> AnyResult<Duration> {
        let changed = files.iter();
        let changed = changed.filter(|(path, bytes)| self.files.get(*path) != Some(bytes));
        let change = WorkspaceChange {
            workspace: workspace(),
            follows: self.at.clone().ok_or("no state yet")?,
            saved,
            changed: changed.map(|(p, b)| (p.clone(), b.clone())).collect(),
            removed: self
                .files
                .keys()
                .filter(|path| !files.contains_key(*path))
                .cloned()
                .collect(),
        };
        let started = Instant::now();
        let accepted = accept_change(store, &self.scope, &change, &IngestRules::default()).await?;
        let needed = started.elapsed();
        self.at = Some(accepted.revision_id);
        self.files = files;
        Ok(needed)
    }

    /// Adds a function to one of the Rust files.
    fn edited(&self, number: usize) -> Files {
        let mut files = self.files.clone();
        let is_code = |path: &&String| path.contains("src/") && path.ends_with(".rs");
        let paths: Vec<String> = files.keys().filter(is_code).cloned().collect();
        let text = files.get_mut(&paths[(number * 7) % paths.len()]).unwrap();
        let code = format!("\n/// Number {number}.\npub fn measured_{number}() {{}}\n");
        text.extend_from_slice(code.as_bytes());
        files
    }

    /// Whether the newest state answers questions about names, or also about calls or meaning.
    async fn is_ready(&self, semantic: bool, vectors: bool) -> AnyResult<bool> {
        let vectors = vectors.then(|| self.embedder.space());
        let needed = Needed { semantic, vectors };
        let store = &self.store;
        let found = store.answering(&self.scope, &workspace(), &needed).await?;
        Ok(found.is_some_and(|found| Some(found.revision()) == self.at.as_ref()))
    }

    /// Waits for names, vectors and, after a save, calls.
    async fn stages(&self, started: Instant, calls: bool) -> AnyResult<[Option<Duration>; 3]> {
        let mut out = [None; 3];
        let limit = Duration::from_secs(1_800);
        loop {
            for (at, (semantic, vectors)) in [(false, false), (false, true), (true, false)]
                .into_iter()
                .enumerate()
            {
                let is_wanted = at == 0 || calls;
                if is_wanted && out[at].is_none() && self.is_ready(semantic, vectors).await? {
                    out[at] = Some(started.elapsed());
                }
            }
            if out[0].is_some() && (!calls || out.iter().all(Option::is_some)) {
                return Ok(out);
            }
            if started.elapsed() > limit {
                return Err(format!("not finished: {out:?}").into());
            }
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
    }

    fn file(&self) -> PathBuf {
        let tenant = self.data.join(self.scope.tenant_id.as_str());
        tenant.join(format!("{}.db", self.scope.project_id.as_str()))
    }

    /// Size of the project file once the newest writes have moved into it, in kB.
    async fn size(&self) -> AnyResult<u64> {
        let log = self.store.empty_log(&self.scope, Duration::from_secs(20));
        if !log.await?.is_empty {
            eprintln!("the log is not empty");
        }
        Ok(std::fs::metadata(self.file())?.len() / 1024)
    }

    async fn sql(&self, sql: &'static str) -> AnyResult<i64> {
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(self.file());
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        let found: Option<i64> = sqlx::query_scalar(sql).fetch_one(&mut connection).await?;
        connection.close().await?;
        Ok(found.unwrap_or(0))
    }

    async fn rows(&self) -> AnyResult<Value> {
        Ok(json!({
            "revisions": self.sql("SELECT count(*) FROM revision").await?,
            "fact_sets": self.sql("SELECT count(*) FROM fact_set").await?,
            "entities": self.sql("SELECT count(*) FROM entity").await?,
            "relationships": self.sql("SELECT count(*) FROM set_relationship").await?,
            "texts": self.sql("SELECT count(*) FROM text").await?,
            "contents": self.sql("SELECT count(*) FROM content").await?,
        }))
    }

    /// What is stored, in kB. Tables have some more, and their indexes come on top.
    async fn shares(&self) -> AnyResult<Value> {
        Ok(json!({
            "contents": self.sql("SELECT sum(length(bytes)) / 1024 FROM content").await?,
            "vectors": self.sql("SELECT sum(length(vector)) / 1024 FROM text_vector").await?,
            "word_rows": self.sql("SELECT count(*) FROM text_word").await?,
            "file_list_rows": self.sql("SELECT count(*) FROM manifest").await?,
            "set_list_rows": self.sql("SELECT count(*) FROM result_set").await?,
            "free": self.sql(
                "SELECT freelist_count * page_size / 1024 FROM pragma_freelist_count, \
                 pragma_page_size"
            ).await?,
        }))
    }

    fn write_down(&mut self, what: &str) -> AnyResult {
        let (now, highest) = common::memory::memory().unwrap_or_default();
        self.note("memory_mb", json!({ "at_end": now, "highest": highest }));
        if let Some(path) = std::env::var_os("CIE_BENCH_RECORD") {
            let mut record = common::benchmark::surroundings();
            record["what"] = json!(what);
            record["results"] = Value::Object(self.notes.iter().cloned().collect());
            std::fs::write(path, serde_json::to_string_pretty(&record)? + "\n")?;
        }
        Ok(())
    }
}

fn source(root: &Path) -> SourceRef {
    SourceRef::LocalFilesystem {
        name: "measured".into(),
        root: root.into(),
        workspace_id: "project".into(),
    }
}

async fn read(root: &Path) -> AnyResult<Files> {
    let connector = LocalFilesystemConnector::default();
    let state = connector.collect(&scope("measure"), &source(root)).await?;
    let files = state.files.into_iter().map(|file| (file.path, file.bytes));
    Ok(files.collect())
}

fn rust_analyzer() -> AnyResult<Arc<Timed<RustAnalyzerProvider>>> {
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    Ok(Arc::new(Timed {
        inner: RustAnalyzerProvider::detect(program, ProcessLimits::default())?,
        runs: Mutex::default(),
    }))
}

fn keep(days: u64) -> Keep {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    Keep {
        now: (now + Duration::from_secs(days * 24 * 60 * 60)).as_millis() as i64,
        saved: Keep::WEEK,
        events: Keep::WEEK,
    }
}

/// Runs the stages beside the measurement.
struct Running {
    runner: Arc<Runner<SqliteStore>>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    fn start(runner: Arc<Runner<SqliteStore>>) -> Self {
        let task = tokio::spawn({
            let runner = runner.clone();
            async move { runner.run().await }
        });
        Self { runner, task }
    }

    async fn end(self) {
        self.runner.stop();
        self.task.await.expect("the runner does not panic");
    }
}

async fn saves(bench: &mut Bench, states: &Path) -> AnyResult {
    let entries = std::fs::read_dir(states)?;
    let mut folders: Vec<PathBuf> = entries
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    folders.sort();
    let provider = rust_analyzer()?;
    let accept = bench.open(read(&folders[0]).await?).await?;
    let started = Instant::now();
    let running = Running::start(bench.runner(&provider, RunnerOptions::default()));
    let times = bench.stages(started, true).await?;
    let first = times.map(|time| time.map(ms));
    bench.note(
        "first_index",
        json!({ "accept": ms(accept), "ready": first }),
    );
    let (size, rows) = (bench.size().await?, bench.rows().await?);
    bench.note("first_size_kb", json!(size));
    bench.note("first_rows", rows);

    let mut all: [Vec<Duration>; 6] = Default::default();
    let (mut each, mut skipped) = (Vec::new(), 0);
    for folder in &folders[1..] {
        let files = read(folder).await?;
        if files == bench.files {
            continue;
        }
        let (sets, texts) = (
            bench.sql("SELECT max(set_no) FROM fact_set").await?,
            bench.sql("SELECT max(text_no) FROM text").await?,
        );
        provider.runs.lock().unwrap().clear();
        let started = Instant::now();
        let accept = bench.change(true, files).await?;
        running.runner.wake();
        let [names, vectors, calls] = bench.stages(started, true).await?.map(Option::unwrap);
        let analyzer = provider.runs.lock().unwrap().first().copied();
        for (list, time) in all.iter_mut().zip([accept, names, vectors]) {
            list.push(time);
        }
        match analyzer {
            None => {
                skipped += 1;
                all[5].push(calls);
            }
            Some(analyzer) => {
                all[3].push(calls);
                all[4].push(analyzer);
            }
        }
        let new_sets = bench.sql("SELECT max(set_no) FROM fact_set").await? - sets;
        let new_texts = bench.sql("SELECT max(text_no) FROM text").await? - texts;
        let name = folder.file_name().unwrap().to_string_lossy();
        let size = bench.size().await?;
        let line = json!({
            "state": name, "accept": ms(accept), "names": ms(names), "vectors": ms(vectors),
            "calls": ms(calls), "rust_analyzer": analyzer.map(ms), "new_sets": new_sets,
            "new_texts": new_texts, "size_kb": size,
        });
        println!("{line}");
        each.push(line);
    }
    running.end().await;
    let names = [
        "accept",
        "names",
        "vectors",
        "calls_with_rust_analyzer",
        "rust_analyzer_alone",
        "calls_taken_over",
    ];
    for (name, times) in names.into_iter().zip(&all) {
        bench.note(name, summary(times));
    }
    bench.note("runs_of_rust_analyzer_saved", json!(skipped));
    bench.note("saves", json!(each));
    sizes(bench).await
}

/// The size now, after cleaning up eight days later, and after making the file smaller.
async fn sizes(bench: &mut Bench) -> AnyResult {
    let (size, rows, shares) = (
        bench.size().await?,
        bench.rows().await?,
        bench.shares().await?,
    );
    bench.note("size_kb", json!(size));
    bench.note("rows", rows);
    bench.note("shares", shares);
    let started = Instant::now();
    let expected = bench.store.preview_cleaning(&bench.scope, &keep(8)).await?;
    bench.note("preview_ms", json!(ms(started.elapsed())));
    let lead = bench.store.lead(&bench.scope).await?;
    let lead = lead.ok_or("another program runs the stages")?;
    let started = Instant::now();
    let never = AtomicBool::new(false);
    let store = &bench.store;
    let done = store.clean(&bench.scope, &keep(8), &lead, &never).await?;
    let needed = started.elapsed();
    drop(lead);
    if done != expected {
        return Err("the preview was wrong".into());
    }
    let found = json!({
        "ms": ms(needed), "revisions": done.revisions.len(), "sets": done.sets,
        "texts": done.texts, "contents": done.contents,
    });
    bench.note("cleaning", found);
    let (size, rows) = (bench.size().await?, bench.rows().await?);
    bench.note("size_after_cleaning_kb", json!(size));
    bench.note("rows_after_cleaning", rows);
    let started = Instant::now();
    bench.store.compact(&bench.scope).await?;
    bench.note("compact_ms", json!(ms(started.elapsed())));
    let size = bench.size().await?;
    bench.note("size_after_compact_kb", json!(size));
    let found = bench.store.check(&bench.scope).await?;
    if !found.is_empty() {
        return Err(format!("the file is damaged: {found:?}").into());
    }
    Ok(())
}

async fn edits(bench: &mut Bench, project: &Path) -> AnyResult {
    let files = read(project).await?;
    let accept = bench.open(files).await?;
    bench.note("first_accept_ms", json!(ms(accept)));
    let provider = Arc::new(Guesses::default());
    bench
        .runner(&provider, RunnerOptions::default())
        .settle()
        .await?;
    let mut number = 0;
    let other = SqliteStore::new(&bench.data);
    for (quiet, poll, is_other) in [
        (0, 250, false),
        (100, 250, false),
        (300, 250, false),
        (1_000, 250, false),
        (300, 50, true),
        (300, 250, true),
        (300, 1_000, true),
    ] {
        let options = RunnerOptions {
            quiet: Duration::from_millis(quiet),
            poll: Duration::from_millis(poll),
            ..RunnerOptions::default()
        };
        let running = Running::start(bench.runner(&provider, options));
        // So that the start itself and its cleaning are not measured.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (mut accepted, mut names) = (Vec::new(), Vec::new());
        for _ in 0..15 {
            number += 1;
            let files = bench.edited(number);
            let started = Instant::now();
            if is_other {
                accepted.push(bench.change_on(&other, false, files).await?);
            } else {
                accepted.push(bench.change(false, files).await?);
                running.runner.wake();
            }
            names.extend(bench.stages(started, false).await?[0]);
            // Not always at the same moment of the poll.
            tokio::time::sleep(Duration::from_millis(40 + number as u64 * 37 % 200)).await;
        }
        running.end().await;
        let by = if is_other {
            "other program"
        } else {
            "same program"
        };
        let name = format!("{by}, pause {quiet} ms, looks every {poll} ms");
        let value = json!({ "accept": summary(&accepted), "names": summary(&names) });
        bench.note(&name, value);
    }
    Ok(())
}

async fn typing(bench: &mut Bench, project: &Path, changes: usize) -> AnyResult {
    bench.open(read(project).await?).await?;
    let provider = Arc::new(Guesses::default());
    let runner = bench.runner(&provider, RunnerOptions::default());
    runner.settle().await?;
    let size = bench.size().await?;
    bench.note("first_size_kb", json!(size));
    let (mut accepted, mut stages) = (Vec::new(), Vec::new());
    for number in 0..changes {
        let files = bench.edited(number);
        accepted.push(bench.change(number % 10 == 9, files).await?);
        let started = Instant::now();
        runner.settle().await?;
        stages.push(started.elapsed());
    }
    let quarter = changes.div_ceil(4);
    for (name, times) in [("accept", &accepted), ("all_stages", &stages)] {
        bench.note(&format!("{name}_first_quarter"), summary(&times[..quarter]));
        let last = summary(&times[changes - quarter..]);
        bench.note(&format!("{name}_last_quarter"), last);
    }
    bench.note(
        "runs_of_the_stand_in",
        json!(provider.runs.load(Ordering::Relaxed)),
    );
    compare(bench).await?;
    sizes(bench).await
}

/// The base against the newest state.
async fn compare(bench: &mut Bench) -> AnyResult {
    let at = workspace();
    let moves = cie_ingestion::RevisionStore::moves(&bench.store, &bench.scope, &at);
    let first = moves.await?[0].revision_id.clone();
    let last = bench.at.clone().unwrap();
    for (name, grade) in [
        ("compare_ms", EvidenceGrade::QUERY_DEFAULT),
        ("compare_with_renames_ms", EvidenceGrade::Inferred),
    ] {
        let named = [&first, &last].map(|id| Named::Revision(id.clone()));
        let [older, newer] = named;
        let mut request = ChangesRequest::new(older, newer);
        request.min_grade = grade;
        request.timeout = ChangesRequest::MAX_TIMEOUT;
        let mut times = Vec::new();
        for _ in 0..5 {
            let started = Instant::now();
            changes_between(&bench.store, &bench.scope, &request).await?;
            times.push(started.elapsed());
        }
        bench.note(name, summary(&times));
    }
    Ok(())
}

/// Every type of question in turn.
struct Asker {
    retriever: Retriever,
    scope: TenantScope,
    /// The ones with the most and with few incoming calls.
    subjects: Vec<(&'static str, EntityKey)>,
    name: String,
}

impl Asker {
    async fn new(bench: &Bench) -> AnyResult<Self> {
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(bench.file());
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        let sql = "SELECT lower(hex(e.key)), e.qualified_name FROM entity e \
                   JOIN set_relationship r ON r.target_no = e.entity_no \
                   JOIN kind k USING (kind_no) WHERE k.name = 'CALLS' \
                   GROUP BY e.entity_no ORDER BY count(*) DESC, e.key";
        let found: Vec<(String, String)> = sqlx::query_as(sql).fetch_all(&mut connection).await?;
        connection.close().await?;
        let most = found.first().ok_or("no calls")?;
        let middle = &found[found.len() / 2];
        Ok(Self {
            retriever: Retriever {
                snapshots: Arc::new(bench.store.clone()),
                embedder: Some(bench.embedder.clone()),
            },
            scope: bench.scope.clone(),
            subjects: vec![
                ("most called", EntityKey::from_raw(most.0.clone())),
                ("seldom called", EntityKey::from_raw(middle.0.clone())),
            ],
            name: most.1.clone(),
        })
    }

    async fn ask(&self, until: Instant) -> AnyResult<BTreeMap<String, Vec<Duration>>> {
        let (s, at, retriever) = (&self.scope, workspace(), &self.retriever);
        let mut out: BTreeMap<String, Vec<Duration>> = BTreeMap::new();
        // As someone types it who does not remember it well.
        let similar = self.name.replacen('a', "", 1).to_lowercase();
        while Instant::now() < until {
            for (name, text) in [("name", &self.name), ("similar name", &similar)] {
                let started = Instant::now();
                retriever.symbol_lookup(s, &at, text, 20).await?;
                out.entry(name.into()).or_default().push(started.elapsed());
            }
            let started = Instant::now();
            retriever.path_lookup(s, &at, "lib.rs", 20).await?;
            out.entry("path".into())
                .or_default()
                .push(started.elapsed());
            for (name, words) in [("search by words", true), ("search by vectors", false)] {
                let mut request = ContextRequest::new("where are the files of a project read");
                request.sources = SearchSources {
                    sparse: words,
                    dense: !words,
                    name: false,
                    graph: false,
                };
                let started = Instant::now();
                retriever.context_for_task(s, &at, &request).await?;
                out.entry(name.into()).or_default().push(started.elapsed());
            }
            for (name, subject) in &self.subjects {
                let mut request = SubjectRequest::new(subject.clone());
                request.min_grade = EvidenceGrade::Inferred;
                let started = Instant::now();
                retriever.impact_of(s, &at, &request).await?;
                let list = out.entry(format!("callers, {name}")).or_default();
                list.push(started.elapsed());
                let request = NeighborhoodRequest {
                    subject: request,
                    kinds: Vec::new(),
                    direction: Direction::Both,
                    runtime: RuntimeMode::default(),
                };
                let started = Instant::now();
                retriever.neighborhood(s, &at, &request).await?;
                let list = out.entry(format!("neighbours, {name}")).or_default();
                list.push(started.elapsed());
            }
        }
        Ok(out)
    }
}

/// Another program asks. Returns what it measured.
fn another_program(data: &Path, seconds: u64) -> AnyResult<tokio::process::Child> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command.args(["ask", &data.to_string_lossy(), &seconds.to_string()]);
    command.env_remove("CIE_BENCH_RECORD");
    Ok(command.stdout(std::process::Stdio::piped()).spawn()?)
}

async fn answers_of(child: tokio::process::Child) -> AnyResult<Value> {
    let output = child.wait_with_output().await?;
    let text = String::from_utf8(output.stdout)?;
    let line = text.lines().find_map(|line| line.strip_prefix("asked: "));
    Ok(serde_json::from_str(
        line.ok_or("the other program failed")?,
    )?)
}

async fn questions(bench: &mut Bench, project: &Path, seconds: u64) -> AnyResult {
    bench.open(read(project).await?).await?;
    let provider = Arc::new(Guesses::default());
    bench
        .runner(&provider, RunnerOptions::default())
        .settle()
        .await?;
    let alone = answers_of(another_program(&bench.data, seconds)?).await?;
    bench.note("asked_alone", alone);

    let options = RunnerOptions {
        quiet: Duration::from_millis(50),
        keep_saved: Duration::ZERO,
        clean_every: Duration::from_secs(1),
        ..RunnerOptions::default()
    };
    let running = Running::start(bench.runner(&provider, options));
    let child = another_program(&bench.data, seconds)?;
    let end = Instant::now() + Duration::from_secs(seconds + 2);
    let (mut accepted, mut number) = (Vec::new(), 0);
    while Instant::now() < end {
        number += 1;
        let files = bench.edited(number);
        accepted.push(bench.change(number.is_multiple_of(5), files).await?);
        running.runner.wake();
        // Cleaning up needs a moment without changes.
        let pause = if number.is_multiple_of(20) {
            4_000
        } else {
            100
        };
        tokio::time::sleep(Duration::from_millis(pause)).await;
    }
    let beside = answers_of(child).await?;
    running.end().await;
    bench.note("asked_beside_writing", beside);
    bench.note("writer_beside_questions", summary(&accepted));
    let left = bench.sql("SELECT count(*) FROM revision").await?;
    bench.note("revisions_left", json!(left));
    Ok(())
}

async fn generated(bench: &mut Bench, count: usize) -> AnyResult {
    let mut files = Files::new();
    let manifest = "[package]\nname = \"generated\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    files.insert("Cargo.toml".into(), manifest.into());
    let mut lib = String::new();
    for folder in 0..count.div_ceil(100) {
        lib += &format!("pub mod d{folder};\n");
        let mut modules = String::new();
        for file in (folder * 100)..((folder + 1) * 100).min(count) {
            modules += &format!("pub mod f{file};\n");
            let other = (file * 7_919 + 1) % count;
            let code = format!(
                "//! File {file}.\n\nuse crate::d{}::f{other}::work_{other};\n\n\
                 /// Does the work of file {file} and then that of file {other}.\n\
                 pub fn work_{file}(value: u64) -> u64 {{\n    helper_{file}(value) + \
                 work_{other}(value)\n}}\n\n\
                 fn helper_{file}(value: u64) -> u64 {{\n    value * {file}\n}}\n\n\
                 pub struct State{file} {{\n    pub value: u64,\n}}\n\n\
                 impl State{file} {{\n    pub fn next(&self) -> u64 {{\n        \
                 helper_{file}(self.value)\n    }}\n}}\n",
                other / 100
            );
            files.insert(format!("src/d{folder}/f{file}.rs"), code.into());
        }
        files.insert(format!("src/d{folder}/mod.rs"), modules.into());
    }
    files.insert("src/lib.rs".into(), lib.into());
    let accept = bench.open(files).await?;
    bench.note("first_accept_ms", json!(ms(accept)));
    let provider = Arc::new(Guesses::default());
    let runner = bench.runner(&provider, RunnerOptions::default());
    let started = Instant::now();
    runner.settle().await?;
    bench.note("first_stages_ms", json!(ms(started.elapsed())));
    let (size, rows) = (bench.size().await?, bench.rows().await?);
    bench.note("first_size_kb", json!(size));
    bench.note("first_rows", rows);

    // One small change, with names only and with all stages.
    let (mut accepted, mut names, mut all) = (Vec::new(), Vec::new(), Vec::new());
    for number in 0..10 {
        let saved = number % 2 == 1;
        let files = bench.edited(number);
        accepted.push(bench.change(saved, files).await?);
        let started = Instant::now();
        runner.settle().await?;
        if saved { &mut all } else { &mut names }.push(started.elapsed());
    }
    bench.note("accept_with_few_states", summary(&accepted));
    bench.note("names", summary(&names));
    bench.note("all_stages", summary(&all));
    let size = bench.size().await?;
    bench.note("size_after_10_changes_kb", json!(size));
    // Several hundred more states, then the same again.
    for number in 10..300 {
        let files = bench.edited(number);
        bench.change(false, files).await?;
    }
    let mut accepted = Vec::new();
    for number in 300..310 {
        let files = bench.edited(number);
        accepted.push(bench.change(true, files).await?);
    }
    bench.note("accept_with_300_states", summary(&accepted));
    let started = Instant::now();
    runner.settle().await?;
    bench.note(
        "all_stages_with_300_states_ms",
        json!(ms(started.elapsed())),
    );
    compare(bench).await?;
    ask(bench, 15).await?;
    sizes(bench).await
}

async fn ask(bench: &mut Bench, seconds: u64) -> AnyResult {
    let asker = Asker::new(bench).await?;
    let times = asker.ask(Instant::now() + Duration::from_secs(seconds));
    let times = times.await?;
    let found = times
        .iter()
        .map(|(name, times)| (name.clone(), summary(times)));
    bench.note("asked", Value::Object(found.collect()));
    Ok(())
}

async fn project(bench: &mut Bench, root: &Path) -> AnyResult {
    let files = read(root).await?;
    let code = files.iter().filter(|(path, _)| path.ends_with(".rs"));
    let lines = code
        .clone()
        .map(|(_, b)| b.iter().filter(|b| **b == b'\n').count());
    let size =
        json!({ "files": files.len(), "rust_files": code.count(), "lines": lines.sum::<usize>() });
    bench.note("project", size);
    let accept = bench.open(files).await?;
    let provider = rust_analyzer()?;
    let started = Instant::now();
    let running = Running::start(bench.runner(&provider, RunnerOptions::default()));
    let ready = bench.stages(started, true).await?.map(|time| time.map(ms));
    let analyzer = provider.runs.lock().unwrap().drain(..).map(ms).next();
    let first = json!({
        "accept": ms(accept), "names_vectors_calls": ready, "rust_analyzer": analyzer,
    });
    bench.note("first_index", first);
    let (size, rows) = (bench.size().await?, bench.rows().await?);
    bench.note("first_size_kb", json!(size));
    bench.note("first_rows", rows);
    let (mut accepted, mut names) = (Vec::new(), Vec::new());
    for number in 0..10 {
        let files = bench.edited(number);
        let started = Instant::now();
        accepted.push(bench.change(false, files).await?);
        running.runner.wake();
        names.extend(bench.stages(started, false).await?[0]);
    }
    bench.note("accept", summary(&accepted));
    bench.note("names_after_typing", summary(&names));
    for number in 10..13 {
        let files = bench.edited(number);
        let started = Instant::now();
        bench.change(true, files).await?;
        running.runner.wake();
        let ready = bench.stages(started, true).await?.map(|time| time.map(ms));
        let analyzer = provider.runs.lock().unwrap().drain(..).map(ms).next();
        let value = json!({ "names_vectors_calls": ready, "rust_analyzer": analyzer });
        bench.note(&format!("save_{}", number - 9), value);
    }
    running.end().await;
    compare(bench).await?;
    ask(bench, 20).await?;
    sizes(bench).await
}

async fn several(bench: &mut Bench, projects: &[String]) -> AnyResult {
    let mut askers = Vec::new();
    for (number, root) in projects.iter().enumerate() {
        bench.scope = scope(&format!("measure-{number}"));
        bench.open(read(Path::new(root)).await?).await?;
        let provider = Arc::new(Guesses::default());
        let runner = bench.runner(&provider, RunnerOptions::default());
        runner.settle().await?;
        drop(runner);
        askers.push(Asker::new(bench).await?);
        let (now, highest) = common::memory::memory().unwrap_or_default();
        let value = json!({ "after_indexing": now, "highest": highest });
        bench.note(&format!("open_{}", number + 1), value);
    }
    let until = Instant::now() + Duration::from_secs(20);
    let ask = |asker: Asker| tokio::spawn(async move { asker.ask(until).await });
    let asked: Vec<_> = askers.into_iter().map(ask).collect();
    for (number, times) in asked.into_iter().enumerate() {
        let times = times.await??;
        let found = times.iter().map(|(name, all)| (name.clone(), summary(all)));
        bench.note(
            &format!("asked_{}", number + 1),
            Value::Object(found.collect()),
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> AnyResult {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "see the first lines of this file for what can be measured";
    let (what, data) = (args.first().ok_or(usage)?, args.get(1).ok_or(usage)?);
    let mut bench = Bench::new(Path::new(data))?;
    if what != "ask" && bench.file().exists() {
        return Err(format!("{data} is not new").into());
    }
    let third = || args.get(2).ok_or(usage);
    let number = |at: usize| -> AnyResult<u64> { Ok(args.get(at).ok_or(usage)?.parse()?) };
    match what.as_str() {
        "saves" => saves(&mut bench, Path::new(third()?)).await?,
        "edits" => edits(&mut bench, Path::new(third()?)).await?,
        "typing" => typing(&mut bench, Path::new(third()?), number(3)? as usize).await?,
        "questions" => questions(&mut bench, Path::new(third()?), number(3)?).await?,
        "generated" => generated(&mut bench, number(2)? as usize).await?,
        "project" => project(&mut bench, Path::new(third()?)).await?,
        "several" => several(&mut bench, &args[2..]).await?,
        "ask" => {
            ask(&mut bench, number(2)?).await?;
            let (_, found) = bench.notes.last().expect("just noted");
            println!("asked: {found}");
            return Ok(());
        }
        _ => return Err(usage.into()),
    }
    bench.write_down(&args.join(" "))
}
