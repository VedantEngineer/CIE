//! Keeps a project indexed while its files change (ADR 0021, section 8).

use crate::desk::{Desk, Ended, Step};
use crate::index::{EmbeddingOutcome, Indexer, Prepared, SyncError, is_settled, syntax_input};
use crate::memory::Memory;
use crate::store::{Cleaned, Cleaner, Keep, Lead, Settings, StageInput, SyncStore, Watch};
use cie_core::{RevisionId, Stage, StageState, TenantScope};
use cie_indexing::EmbeddingProvider;
use cie_ingestion::{RevisionStore, content_hash};
use cie_semantic::SemanticProvider;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, mpsc};

/// Above this size no stage starts before the log is empty (ADR 0022, section 3).
const FULL_LOG: u64 = 256 * 1024 * 1024;
const WAIT_FOR_LOG: Duration = Duration::from_secs(1);
/// Longer than any question may take.
const WAIT_FOR_FULL_LOG: Duration = Duration::from_secs(35);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// After a stage came in between, cleaning up goes on when nothing is due after this time.
const CLEAN_AGAIN: Duration = Duration::from_secs(5);
/// Revisions whose files stay parsed in memory for their later stages.
const PREPARED: usize = 3;

type Report = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct RunnerOptions {
    /// Stages start when no change has come for this long,
    pub quiet: Duration,
    /// but at most this long after the first one.
    pub longest: Duration,
    /// How often the project file is asked whether other programs have changed it.
    pub poll: Duration,
    /// How often it tries to take over from another program that runs the stages.
    pub retry: Duration,
    /// rust-analyzer needs much memory, so all runners of a program share this one turn.
    pub turn: Arc<Semaphore>,
    /// How long saved states stay after a workspace has left them.
    pub keep_saved: Duration,
    /// `run` cleans up at its start and then this often, whenever no stage is due.
    pub clean_every: Duration,
    /// Told what went wrong outside the stages. What goes wrong in one is in its state.
    pub report: Report,
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self {
            quiet: Duration::from_millis(300),
            longest: Duration::from_secs(2),
            poll: Duration::from_millis(250),
            retry: Duration::from_secs(3),
            turn: Arc::new(Semaphore::new(1)),
            keep_saved: Keep::WEEK,
            clean_every: Duration::from_secs(24 * 60 * 60),
            report: Arc::new(|_| {}),
        }
    }
}

/// Runs the stages of one project in the background, one of each kind at a time.
pub struct Runner<S> {
    work: Arc<Work<S>>,
    options: RunnerOptions,
    wake: Notify,
}

/// Everything a stage needs in its own thread.
struct Work<S> {
    scope: TenantScope,
    store: Arc<S>,
    provider: Arc<dyn SemanticProvider>,
    embedder: Option<Arc<dyn EmbeddingProvider>>,
    memory: Memory,
    /// The one used last stands at the end.
    prepared: Mutex<Vec<Arc<Prepared>>>,
    stopped: AtomicBool,
}

type Message = (Step, Result<Ended, SyncError>);

/// When the log is emptied next.
struct LogTimer {
    /// Something was written since it was empty.
    is_due: bool,
    next: Instant,
    pause: Duration,
    /// Since when it could not be emptied.
    since: Option<Instant>,
}

/// Cleans up beside the loop, but never beside a stage.
struct Cleaning {
    next: Instant,
    task: Option<tokio::task::JoinHandle<Result<Cleaned, SyncError>>>,
    stop: Arc<AtomicBool>,
}

impl Cleaning {
    /// Waits for the end of its present step.
    async fn stop(&mut self, report: &Report) {
        self.stop.store(true, Ordering::SeqCst);
        if self.task.is_some() {
            let is_finished = self.join(report).await;
            if !is_finished {
                self.next = Instant::now() + CLEAN_AGAIN;
            }
        }
    }

    async fn join(&mut self, report: &Report) -> bool {
        let Some(task) = self.task.take() else {
            return true;
        };
        match task.await {
            Ok(Ok(done)) => return done.is_finished,
            Ok(Err(error)) => report(&format!("cleaning up failed: {error}")),
            Err(error) => report(&format!("cleaning up failed: {error}")),
        }
        true
    }
}

impl<S: SyncStore + RevisionStore + Cleaner + 'static> Runner<S> {
    pub fn new(
        store: Arc<S>,
        provider: Arc<dyn SemanticProvider>,
        embedder: Option<Arc<dyn EmbeddingProvider>>,
        scope: TenantScope,
        options: RunnerOptions,
    ) -> Self {
        Self {
            work: Arc::new(Work {
                scope,
                store,
                provider,
                embedder,
                memory: Memory::default(),
                prepared: Mutex::new(Vec::new()),
                stopped: AtomicBool::new(false),
            }),
            options,
            wake: Notify::new(),
        }
    }

    /// Files that were parsed so far, without those that were known already.
    pub fn parsed_files(&self) -> u64 {
        self.work.memory.parsed()
    }

    /// Saves the wait for the next look at the project file, after a change by this program.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Lets `run` end. A stage that is running stores nothing any more, and is tried again
    /// by whoever runs the stages next.
    pub fn stop(&self) {
        self.work.stopped.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    fn is_stopped(&self) -> bool {
        self.work.stopped.load(Ordering::SeqCst)
    }

    /// Runs until `stop`. If another program runs the stages, it waits until that one ends.
    pub async fn run(&self) {
        while !self.is_stopped() {
            match self.work.store.lead(&self.work.scope).await {
                Ok(Some(lead)) => {
                    if let Err(error) = self.lead(Arc::new(lead), false).await {
                        (self.options.report)(&format!("the stages were interrupted: {error}"));
                    }
                }
                Ok(None) => {}
                Err(error) => (self.options.report)(&format!("no stage can run: {error}")),
            }
            if !self.is_stopped() {
                let _ = tokio::time::timeout(self.options.retry, self.wake.notified()).await;
            }
        }
    }

    /// Runs everything that is due now, without pauses, and returns when nothing is left.
    /// False if another program runs the stages.
    pub async fn settle(&self) -> Result<bool, SyncError> {
        let Some(lead) = self.work.store.lead(&self.work.scope).await? else {
            return Ok(false);
        };
        self.lead(Arc::new(lead), true).await?;
        Ok(true)
    }

    fn keep(&self) -> Keep {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        Keep {
            now: now.map_or(0, |now| now.as_millis() as i64),
            saved: self.options.keep_saved,
            events: Keep::WEEK,
        }
    }

    /// Cleans up at once. `None` if another program runs the stages; that one also cleans up.
    pub async fn clean(&self) -> Result<Option<Cleaned>, SyncError> {
        let (store, scope) = (&self.work.store, &self.work.scope);
        let Some(lead) = store.lead(scope).await? else {
            return Ok(None);
        };
        store.recover(scope).await?;
        let keep = self.keep();
        let done = store.clean(scope, &keep, &lead, &self.work.stopped);
        Ok(Some(done.await?))
    }

    fn start_cleaning(&self, cleaning: &mut Cleaning, lead: Arc<Lead>) {
        let (work, keep) = (self.work.clone(), self.keep());
        let stop = Arc::new(AtomicBool::new(false));
        cleaning.stop = stop.clone();
        cleaning.next = Instant::now() + self.options.clean_every;
        cleaning.task = Some(tokio::spawn(async move {
            let done = work.store.clean(&work.scope, &keep, &lead, &stop);
            Ok(done.await?)
        }));
    }

    async fn lead(&self, lead: Arc<Lead>, only_once: bool) -> Result<(), SyncError> {
        let (work, options) = (&self.work, &self.options);
        work.store.recover(&work.scope).await?;
        let mut watch = work.store.watch(&work.scope).await?;
        let mut desk = match only_once {
            true => Desk::new(Duration::ZERO, Duration::ZERO),
            false => Desk::new(options.quiet, options.longest),
        };
        let (sender, mut ended) = mpsc::unbounded_channel();
        let mut cleaning = Cleaning {
            next: Instant::now(),
            task: None,
            stop: Arc::default(),
        };
        let done = self
            .loop_until_stopped(
                &mut cleaning,
                &mut desk,
                &mut *watch,
                &lead,
                (&sender, &mut ended),
                only_once,
            )
            .await;
        cleaning.stop(&options.report).await;
        // Not before the threads are told, so that none of them begins another stage.
        if done.is_err() || self.is_stopped() {
            work.store.release(&work.scope).await?;
        }
        // The threads of an interrupted turn keep the lock until they end.
        done
    }

    async fn loop_until_stopped(
        &self,
        cleaning: &mut Cleaning,
        desk: &mut Desk,
        watch: &mut dyn Watch,
        lead: &Arc<Lead>,
        (sender, ended): (
            &mpsc::UnboundedSender<Message>,
            &mut mpsc::UnboundedReceiver<Message>,
        ),
        only_once: bool,
    ) -> Result<(), SyncError> {
        let (work, options) = (&self.work, &self.options);
        let mut log = LogTimer {
            is_due: true,
            next: Instant::now(),
            pause: WAIT_FOR_LOG,
            since: None,
        };
        let mut news = true;
        while !self.is_stopped() {
            if watch.changed().await? || std::mem::take(&mut news) {
                desk.update(work.store.due(&work.scope).await?, Instant::now());
                log.is_due = true;
            }
            if self.empty_log(desk, &mut log).await? {
                while let Some((step, revision)) = desk.next(Instant::now()) {
                    cleaning.stop(&options.report).await;
                    self.start(step, revision, lead.clone(), sender.clone());
                }
            }
            if only_once && !desk.is_busy() {
                // Something may have come in since the last look.
                if watch.changed().await? {
                    news = true;
                    continue;
                }
                return Ok(());
            }
            let now = Instant::now();
            if cleaning
                .task
                .as_ref()
                .is_some_and(|task| task.is_finished())
            {
                cleaning.join(&options.report).await;
            }
            let is_idle = !desk.is_busy() && desk.wakes_at(now).is_none();
            if is_idle && !only_once && cleaning.task.is_none() && now >= cleaning.next {
                self.start_cleaning(cleaning, lead.clone());
            }
            let pause = desk.wakes_at(now).map_or(options.poll, |end| end - now);
            tokio::select! {
                message = ended.recv() => {
                    let (step, result) = message.expect("this function holds a sender");
                    // The step has noted what failed, unless the project file itself does not
                    // answer. Then every stage waits.
                    desk.ended(step, result?);
                    news = true;
                }
                () = self.wake.notified() => {}
                () = tokio::time::sleep(pause.min(options.poll)) => {}
            }
        }
        Ok(())
    }

    /// Whether stages may start now.
    async fn empty_log(&self, desk: &Desk, log: &mut LogTimer) -> Result<bool, SyncError> {
        let (store, scope) = (&self.work.store, &self.work.scope);
        if !log.is_due {
            return Ok(true);
        }
        let is_full = store.empty_log(scope, Duration::ZERO).await?.bytes > FULL_LOG;
        if desk.is_busy() {
            return Ok(!is_full);
        }
        if Instant::now() < log.next {
            // After it could not be emptied, stages go on rather than never.
            return Ok(true);
        }
        let wait = if is_full {
            WAIT_FOR_FULL_LOG
        } else {
            WAIT_FOR_LOG
        };
        let found = store.empty_log(scope, wait).await?;
        if found.is_empty {
            log.is_due = false;
            log.pause = WAIT_FOR_LOG;
            log.since = None;
        } else {
            let since = *log.since.get_or_insert_with(Instant::now);
            if is_full {
                let size = found.bytes / (1024 * 1024);
                let age = since.elapsed().as_secs();
                let text = format!(
                    "the newest writes ({size} MB) cannot be moved into the project file for {age} s"
                );
                (self.options.report)(&text);
                log.pause = LONGEST_RETRY;
            }
            log.next = Instant::now() + log.pause;
            log.pause = (log.pause * 2).min(LONGEST_RETRY);
        }
        Ok(true)
    }

    /// In a thread of its own, because parsing and rust-analyzer would block all others.
    fn start(
        &self,
        step: Step,
        revision: RevisionId,
        lead: Arc<Lead>,
        sender: mpsc::UnboundedSender<Message>,
    ) {
        let (work, turn) = (self.work.clone(), self.options.turn.clone());
        let runtime = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let run = || runtime.block_on(work.run(step, &revision, &turn));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            let result = result.unwrap_or_else(|_| {
                let reason = "it panicked, which is an error in CIE";
                let noted = work.note_panic(step, &revision, reason);
                runtime.block_on(noted).map(|()| Ended::default())
            });
            // Nobody listens any more if the runner was stopped.
            let _ = sender.send((step, result));
            drop(lead);
        });
    }
}

/// Names everything that an attempt depends on. The same is not tried again after it failed.
fn attempt_input(input: Option<&StageInput>, settings: &Settings, stage: Stage) -> String {
    let permissions = settings.permissions.fingerprint(stage).unwrap_or_default();
    let (numbers, hash) = input.map_or(("", ""), |input| (&input.numbers, &input.hash));
    content_hash([&permissions, numbers, hash].join("\0").as_bytes())
}

fn stage_of(step: Step) -> Stage {
    match step {
        Step::Syntax => Stage::Syntax,
        Step::Vectors => Stage::Vectors,
        Step::Look | Step::Analyze => Stage::Semantic,
    }
}

impl<S: SyncStore + RevisionStore> Work<S> {
    fn indexer(&self) -> Indexer<'_, S> {
        Indexer {
            store: &self.store,
            provider: &*self.provider,
            embedder: self.embedder.as_deref(),
        }
    }

    async fn note(
        &self,
        step: Step,
        revision: &RevisionId,
        input: Option<&str>,
        reason: &str,
    ) -> Result<(), SyncError> {
        let stage = stage_of(step);
        let noted = self.store.fail(&self.scope, revision, stage, input, reason);
        Ok(noted.await?)
    }

    /// Keeps the input that `begin` has noted, or the same would run again and again.
    async fn note_panic(
        &self,
        step: Step,
        revision: &RevisionId,
        reason: &str,
    ) -> Result<(), SyncError> {
        let last = self.store.attempt(&self.scope, revision, stage_of(step));
        let input = last.await?.and_then(|last| last.input);
        self.note(step, revision, input.as_deref(), reason).await
    }

    async fn run(
        &self,
        step: Step,
        revision: &RevisionId,
        turn: &Semaphore,
    ) -> Result<Ended, SyncError> {
        // Read before everything else, because whoever changes them wants this run to know.
        let settings = self.store.settings(&self.scope).await?;
        let syntax = self.found_by_syntax(revision).await?;
        let mut input = None;
        let done = match step {
            Step::Syntax => self.syntax(revision, &settings, &mut input).await,
            Step::Vectors => self.vectors(revision, &settings, &mut input).await,
            Step::Look => self.look(revision, &settings, &mut input).await,
            Step::Analyze => {
                let _turn = turn.acquire().await.expect("nobody closes it");
                self.analyze(revision, &settings, &mut input).await
            }
        };
        match done {
            Ok(ended) => Ok(ended),
            Err(_) if self.is_stopped() => Ok(Ended::default()),
            Err(_) if step != Step::Syntax && self.found_by_syntax(revision).await? != syntax => {
                self.store
                    .finish(&self.scope, revision, stage_of(step))
                    .await?;
                Ok(Ended {
                    again: true,
                    ..Ended::default()
                })
            }
            Err(error) => {
                let input = input.as_deref();
                self.note(step, revision, input, &error.to_string()).await?;
                Ok(Ended::default())
            }
        }
    }

    /// What the later stages are built on.
    async fn found_by_syntax(
        &self,
        revision: &RevisionId,
    ) -> Result<Option<(Option<String>, Option<String>)>, SyncError> {
        let syntax = self.store.result(&self.scope, revision, Stage::Syntax);
        Ok(syntax.await?.map(|syntax| (syntax.code, syntax.texts)))
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Whether to go on. Not if the same has failed before.
    async fn begin(
        &self,
        revision: &RevisionId,
        stage: Stage,
        input: &str,
    ) -> Result<bool, SyncError> {
        if self.is_stopped() || self.has_failed(revision, stage, input).await? {
            return Ok(false);
        }
        self.store
            .begin(&self.scope, revision, stage, input)
            .await?;
        Ok(true)
    }

    async fn has_failed(
        &self,
        revision: &RevisionId,
        stage: Stage,
        input: &str,
    ) -> Result<bool, SyncError> {
        let last = self.store.attempt(&self.scope, revision, stage).await?;
        Ok(last.is_some_and(|last| {
            matches!(last.state, StageState::Failed { .. }) && last.input.as_deref() == Some(input)
        }))
    }

    /// The files of the revision as the syntax stage reads them.
    async fn prepared(
        &self,
        revision: &RevisionId,
        settings: &Settings,
    ) -> Result<Arc<Prepared>, SyncError> {
        let indexer = self.indexer();
        let scope = &self.scope;
        let known = {
            let mut all = self
                .prepared
                .lock()
                .expect("nothing panics while it holds this");
            let at = all.iter().position(|one| one.project.revision == *revision);
            at.map(|at| {
                let one = all.remove(at);
                all.push(one.clone());
                one
            })
        };
        let result = self.store.result(scope, revision, Stage::Syntax).await?;
        if let Some(known) = known
            && result.as_ref().is_some_and(|result| known.fits(result))
        {
            return Ok(known);
        }
        let permissions = &settings.permissions;
        let settled = indexer.settled_syntax(scope, revision, permissions).await?;
        let files = indexer.files(scope, revision).await?;
        let prepared = indexer
            .prepare(scope, revision, files, settled.is_some(), &self.memory)
            .await?;
        let prepared = Arc::new(prepared);
        let mut all = self
            .prepared
            .lock()
            .expect("nothing panics while it holds this");
        all.retain(|one| one.project.revision != *revision);
        all.push(prepared.clone());
        if all.len() > PREPARED {
            all.remove(0);
        }
        Ok(prepared)
    }

    async fn syntax(
        &self,
        revision: &RevisionId,
        settings: &Settings,
        input: &mut Option<String>,
    ) -> Result<Ended, SyncError> {
        let (scope, stage) = (&self.scope, Stage::Syntax);
        let indexer = self.indexer();
        let stage_input = syntax_input(revision);
        let input = input.insert(attempt_input(Some(&stage_input), settings, stage));
        let settled = indexer.settled_syntax(scope, revision, &settings.permissions);
        if settled.await?.is_some() {
            self.store.finish(scope, revision, stage).await?;
            return Ok(Ended::default());
        }
        if !self.begin(revision, stage, input).await? {
            return Ok(Ended::default());
        }
        crate::index::require(&settings.permissions, stage, None)?;
        let prepared = self.prepared(revision, settings).await?;
        if self.is_stopped() {
            return Ok(Ended::default());
        }
        indexer.publish_syntax(&prepared, settings).await?;
        Ok(Ended {
            new_syntax: true,
            ..Ended::default()
        })
    }

    async fn vectors(
        &self,
        revision: &RevisionId,
        settings: &Settings,
        input: &mut Option<String>,
    ) -> Result<Ended, SyncError> {
        let (scope, stage) = (&self.scope, Stage::Vectors);
        let indexer = self.indexer();
        let syntax = self.store.result(scope, revision, Stage::Syntax).await?;
        let texts = syntax.and_then(|syntax| syntax.texts);
        let present = indexer.present_vectors(scope, revision, texts.as_deref());
        if present.await?.is_some() {
            self.store.finish(scope, revision, stage).await?;
            return Ok(Ended::default());
        }
        let space = self.embedder.as_ref().map(|embedder| embedder.space().0);
        let stage_input = StageInput {
            numbers: crate::index::numbers(stage),
            hash: [space.unwrap_or_default(), texts.unwrap_or_default()].join("\0"),
        };
        let input = input.insert(attempt_input(Some(&stage_input), settings, stage));
        if !self.begin(revision, stage, input).await? {
            return Ok(Ended::default());
        }
        let prepared = self.prepared(revision, settings).await?;
        let done = indexer.publish_vectors(&prepared).await?;
        if let EmbeddingOutcome::Failed { reason, .. } = done {
            self.note(Step::Vectors, revision, Some(input), &reason)
                .await?;
        }
        Ok(Ended::default())
    }

    async fn look(
        &self,
        revision: &RevisionId,
        settings: &Settings,
        input: &mut Option<String>,
    ) -> Result<Ended, SyncError> {
        let (scope, stage) = (&self.scope, Stage::Semantic);
        let indexer = self.indexer();
        let no_input = input.insert(attempt_input(None, settings, stage));
        if self.has_failed(revision, stage, no_input).await? {
            return Ok(Ended::default());
        }
        indexer.require_semantic(&settings.permissions)?;
        let Some(syntax) = self.store.result(scope, revision, Stage::Syntax).await? else {
            return Ok(Ended::default());
        };
        let (files, _) = indexer.files(scope, revision).await?;
        let before = indexer.observe(&files, settings)?;
        let stage_input = StageInput::of(stage, &before.input);
        let result = self.store.result(scope, revision, stage).await?;
        let result = result.filter(|result| result.fits(&syntax));
        let is_same = |same: &crate::store::StageResult| same.input == stage_input;
        let same = result.as_ref().is_some_and(is_same);
        if result.is_some() {
            self.store.mark_outdated(scope, revision, !same).await?;
        }
        let settled = |result| is_settled(result, &settings.permissions, stage);
        if same && result.as_ref().is_some_and(settled) {
            self.store.finish(scope, revision, stage).await?;
            return Ok(Ended::default());
        }
        if syntax.is_final
            && let Some(code) = &syntax.code
            && indexer
                .take_over(scope, revision, &stage_input, code)
                .await?
        {
            return Ok(Ended::default());
        }
        let input = input.insert(attempt_input(Some(&stage_input), settings, stage));
        Ok(Ended {
            needs_run: !self.has_failed(revision, stage, input).await?,
            ..Ended::default()
        })
    }

    async fn analyze(
        &self,
        revision: &RevisionId,
        settings: &Settings,
        input: &mut Option<String>,
    ) -> Result<Ended, SyncError> {
        let stage = Stage::Semantic;
        let indexer = self.indexer();
        indexer.require_semantic(&settings.permissions)?;
        let prepared = self.prepared(revision, settings).await?;
        let project = &prepared.project;
        // It may have waited for its turn, so everything is looked up again.
        let before = self
            .provider
            .observe(&project.project_files(), settings.forced_runs)?;
        let stage_input = StageInput::of(stage, &before.input);
        let input = input.insert(attempt_input(Some(&stage_input), settings, stage));
        if !self.begin(revision, stage, input).await? {
            return Ok(Ended::default());
        }
        let found = indexer.analyze(&prepared, &before, settings)?;
        if !self.is_stopped() {
            indexer.publish(project, found, settings).await?;
        }
        Ok(Ended::default())
    }
}
