//! Decides which stage runs next (ADR 0021, section 8). Knows neither files nor facts, only
//! what the project file says is due, and the clock.

use crate::store::{Due, WorkspaceDue};
use cie_core::{RevisionId, Stage};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Each can run beside the others, but only once at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Syntax,
    Vectors,
    /// Whether the calls are up to date or can be taken over. Takes no time to speak of.
    Look,
    /// The semantic stage itself.
    Analyze,
}

const STEPS: [Step; 4] = [Step::Syntax, Step::Vectors, Step::Look, Step::Analyze];

fn step_of(stage: Stage) -> Step {
    match stage {
        Stage::Syntax => Step::Syntax,
        Stage::Semantic => Step::Look,
        Stage::Vectors => Step::Vectors,
    }
}

/// How a step ended, as far as it matters for the next one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ended {
    /// There is a new syntax result, so the later stages are looked at again.
    pub new_syntax: bool,
    /// The look found that rust-analyzer must run.
    pub needs_run: bool,
    /// What it was built on has changed meanwhile, so it runs once more.
    pub again: bool,
}

struct Seen {
    number: u64,
    saved: Option<RevisionId>,
    last_change: Instant,
    /// The first change that no run has taken yet.
    first_change: Option<Instant>,
    /// Since when rust-analyzer could work, but the saved state has no names yet.
    held_up: Option<Instant>,
}

pub struct Desk {
    /// Stages start when no change has come for this long,
    quiet: Duration,
    /// but at most this long after the first one.
    longest: Duration,
    due: Due,
    seen: BTreeMap<String, Seen>,
    settings: Option<i64>,
    requested: BTreeSet<(RevisionId, Stage)>,
    /// What needs no other look until something changes.
    done: BTreeSet<(Step, RevisionId)>,
    needs_run: BTreeSet<RevisionId>,
    running: BTreeMap<Step, RevisionId>,
    /// Steps that run with something that has changed since.
    overtaken: BTreeSet<Step>,
}

impl Desk {
    pub fn new(quiet: Duration, longest: Duration) -> Self {
        Self {
            quiet,
            longest,
            due: Due::default(),
            seen: BTreeMap::new(),
            settings: None,
            requested: BTreeSet::new(),
            done: BTreeSet::new(),
            needs_run: BTreeSet::new(),
            running: BTreeMap::new(),
            overtaken: BTreeSet::new(),
        }
    }

    fn forget(&mut self, step: Step, revision: &RevisionId) {
        self.done.remove(&(step, revision.clone()));
        if step == Step::Look {
            self.needs_run.remove(revision);
        }
        if self.running.get(&step) == Some(revision) {
            self.overtaken.insert(step);
        }
    }

    /// Takes in what the project file says now.
    pub fn update(&mut self, due: Due, now: Instant) {
        if self.settings.replace(due.settings) != Some(due.settings) {
            self.done.clear();
            self.needs_run.clear();
            self.overtaken = self.running.keys().copied().collect();
        }
        for workspace in &due.workspaces {
            let name = workspace.reference.clone();
            let seen = self.seen.entry(name).or_insert_with(|| Seen {
                number: 0,
                saved: None,
                last_change: now,
                first_change: None,
                held_up: None,
            });
            if seen.number == workspace.number {
                continue;
            }
            seen.number = workspace.number;
            seen.last_change = now;
            seen.first_change.get_or_insert(now);
            let newly_saved = seen.saved != workspace.saved;
            seen.saved = workspace.saved.clone();
            // Whatever has changed on the computer is noticed at the latest now.
            if let Some(answering) = workspace.answers_calls.as_ref().filter(|_| newly_saved) {
                self.forget(Step::Look, answering);
            }
            for step in STEPS {
                self.forget(step, &workspace.newest);
                if let Some(saved) = workspace.saved.as_ref().filter(|_| newly_saved) {
                    self.forget(step, saved);
                }
            }
        }
        let open = |name: &String| due.workspaces.iter().any(|w| w.reference == *name);
        self.seen.retain(|name, _| open(name));
        let requested = due.requested.iter();
        let requested = requested.map(|one| (one.revision.clone(), one.stage));
        let requested: BTreeSet<_> = requested.collect();
        for (revision, stage) in requested.difference(&self.requested.clone()) {
            // What runs now is what was asked for.
            if self.running.get(&step_of(*stage)) != Some(revision) {
                self.forget(step_of(*stage), revision);
            }
        }
        self.requested = requested;
        self.due = due;
        let known = self.known();
        self.done.retain(|(_, revision)| known.contains(revision));
        self.needs_run.retain(|revision| known.contains(revision));
    }

    /// Every revision that a step may still be asked for.
    fn known(&self) -> BTreeSet<RevisionId> {
        let mut out: BTreeSet<RevisionId> = self.running.values().cloned().collect();
        for w in &self.due.workspaces {
            out.insert(w.newest.clone());
            let others = [&w.saved, &w.ready_saved, &w.answers_calls];
            out.extend(others.into_iter().flatten().cloned());
        }
        out.extend(self.due.requested.iter().map(|one| one.revision.clone()));
        out
    }

    /// When the pause of a workspace is over. `None` if it has nothing new.
    fn pause_ends(&self, workspace: &WorkspaceDue) -> Option<Instant> {
        let seen = self.seen.get(&workspace.reference)?;
        let first = seen.first_change?;
        Some((seen.last_change + self.quiet).min(first + self.longest))
    }

    /// Longer than names ever need after a pause.
    fn patience(&self) -> Duration {
        self.longest * 2 + Duration::from_secs(1)
    }

    fn is_done(&self, step: Step, revision: &RevisionId) -> bool {
        self.done.contains(&(step, revision.clone()))
    }

    fn has_names(&self, revision: &RevisionId) -> bool {
        self.due.ready.contains(revision) && self.is_done(Step::Syntax, revision)
    }

    /// Revisions for the later stages, the most urgent first.
    fn for_later_stages(&mut self, now: Instant) -> Vec<RevisionId> {
        let mut out = Vec::new();
        let free = !self.running.contains_key(&Step::Analyze);
        let patience = self.patience();
        for w in self.due.workspaces.clone() {
            let Some(saved) = &w.saved else { continue };
            let has_names = self.has_names(saved);
            let Some(seen) = self.seen.get_mut(&w.reference) else {
                continue;
            };
            if has_names || !free {
                seen.held_up = None;
            }
            if has_names {
                out.push(saved.clone());
            } else if free && let Some(older) = w.ready_saved {
                // Someone saves so often that names never catch up. Without this, calls would
                // not either.
                let since = *seen.held_up.get_or_insert(now);
                if now >= since + patience {
                    out.push(older);
                }
            }
        }
        out.extend(self.commits().filter(|commit| self.has_names(commit)));
        out
    }

    fn commits(&self) -> impl Iterator<Item = RevisionId> + '_ {
        let commits = self.due.requested.iter().filter(|one| one.of_a_commit);
        commits.map(|one| one.revision.clone())
    }

    /// The next step that can start now. It counts as running until `ended`.
    pub fn next(&mut self, now: Instant) -> Option<(Step, RevisionId)> {
        let mut settled = Vec::new();
        for w in self.due.workspaces.clone() {
            if self.pause_ends(&w).is_some_and(|end| now < end) {
                continue;
            }
            if let Some(seen) = self.seen.get_mut(&w.reference) {
                seen.first_change = None;
            }
            settled.push(w);
        }
        let mut found = None;
        if !self.running.contains_key(&Step::Syntax) {
            let saved = settled.iter().filter_map(|w| w.saved.clone());
            let all = saved.chain(settled.iter().map(|w| w.newest.clone()));
            let mut all = all.chain(self.commits());
            let is_free = |revision: &RevisionId| !self.running.values().any(|r| r == revision);
            let next = all.find(|r| !self.is_done(Step::Syntax, r) && is_free(r));
            found = next.map(|revision| (Step::Syntax, revision));
        }
        if found.is_none() {
            let later = self.for_later_stages(now);
            let answering = self.due.workspaces.iter();
            let answering = answering.filter_map(|w| w.answers_calls.clone());
            let all: Vec<RevisionId> = later.iter().cloned().chain(answering).collect();
            let free = |step: &Step| !self.running.contains_key(step);
            found = [Step::Vectors, Step::Look, Step::Analyze]
                .into_iter()
                .filter(free)
                .find_map(|step| {
                    let mut candidates = if step == Step::Look { &all } else { &later }.iter();
                    let next = candidates.find(|revision| match step {
                        Step::Analyze => self.needs_run.contains(*revision),
                        _ => !self.is_done(step, revision),
                    });
                    next.map(|revision| (step, revision.clone()))
                });
        }
        if let Some((step, revision)) = &found {
            self.running.insert(*step, revision.clone());
        }
        found
    }

    pub fn ended(&mut self, step: Step, ended: Ended) {
        let Some(revision) = self.running.remove(&step) else {
            return;
        };
        if step == Step::Analyze {
            self.needs_run.remove(&revision);
            // It took its time, so the computer may have changed for the others.
            let others = self.due.workspaces.iter();
            let others: Vec<_> = others.filter_map(|w| w.answers_calls.clone()).collect();
            for other in others.iter().filter(|other| **other != revision) {
                self.forget(Step::Look, other);
            }
        }
        if ended.new_syntax {
            self.forget(Step::Vectors, &revision);
            self.forget(Step::Look, &revision);
        }
        if self.overtaken.remove(&step) {
            return;
        }
        if ended.again {
            if step == Step::Analyze {
                self.needs_run.insert(revision);
            }
            return;
        }
        if ended.needs_run {
            self.needs_run.insert(revision.clone());
        }
        self.done.insert((step, revision));
    }

    #[cfg(test)]
    fn is_waiting(&self) -> bool {
        self.due
            .workspaces
            .iter()
            .any(|w| self.pause_ends(w).is_some())
    }

    /// When `next` may give something although nothing has happened.
    pub fn wakes_at(&self, now: Instant) -> Option<Instant> {
        let pauses = self
            .due
            .workspaces
            .iter()
            .filter_map(|w| self.pause_ends(w));
        let held_up = self.seen.values().filter_map(|seen| seen.held_up);
        let all = pauses.chain(held_up.map(|since| since + self.patience()));
        all.filter(|end| *end > now).min()
    }

    pub fn is_busy(&self) -> bool {
        !self.running.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Requested;

    fn id(name: &str) -> RevisionId {
        RevisionId::from_raw(name)
    }

    /// A project file as the desk sees it. Every step that ends leaves a result.
    struct Bench {
        desk: Desk,
        due: Due,
        start: Instant,
        ms: u64,
        /// These have calls already, so a look finds nothing to do.
        with_calls: BTreeSet<RevisionId>,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                desk: Desk::new(Duration::from_millis(300), Duration::from_secs(2)),
                due: Due::default(),
                start: Instant::now(),
                ms: 0,
                with_calls: BTreeSet::new(),
            }
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.ms)
        }

        fn change(&mut self, reference: &str, revision: &str, saved: bool) {
            let since = self.ms as i64;
            let all = &mut self.due.workspaces;
            let at = all.iter().position(|w| w.reference == reference);
            let at = at.unwrap_or_else(|| {
                all.push(WorkspaceDue {
                    reference: reference.into(),
                    number: 0,
                    newest: id(revision),
                    saved: None,
                    ready_saved: None,
                    answers_calls: None,
                    waiting_since: since,
                });
                all.len() - 1
            });
            all[at].number += 1;
            all[at].newest = id(revision);
            if saved {
                all[at].saved = Some(id(revision));
            }
            self.desk.update(self.due.clone(), self.now());
        }

        /// Everything that starts now.
        fn starts(&mut self) -> Vec<(Step, String)> {
            let mut out = Vec::new();
            while let Some((step, revision)) = self.desk.next(self.now()) {
                out.push((step, revision.to_string()));
            }
            out
        }

        fn end(&mut self, step: Step) {
            let revision = self.desk.running[&step].clone();
            let mut ended = Ended::default();
            match step {
                Step::Syntax => {
                    ended.new_syntax = self.due.ready.insert(revision.clone());
                    for w in &mut self.due.workspaces {
                        if w.saved.as_ref() == Some(&revision) {
                            w.ready_saved = Some(revision.clone());
                        }
                    }
                }
                Step::Look => ended.needs_run = !self.with_calls.contains(&revision),
                Step::Analyze => drop(self.with_calls.insert(revision)),
                Step::Vectors => {}
            }
            self.desk.ended(step, ended);
            self.desk.update(self.due.clone(), self.now());
        }
    }

    fn step(step: Step, revision: &str) -> (Step, String) {
        (step, revision.into())
    }

    #[test]
    fn stages_wait_for_a_pause_but_not_forever() {
        let mut bench = Bench::new();
        bench.change("w", "a", false);
        bench.ms = 299;
        assert_eq!(bench.starts(), []);
        assert_eq!(
            bench.desk.wakes_at(bench.now()),
            Some(bench.start + Duration::from_millis(300))
        );
        bench.ms = 300;
        assert_eq!(bench.starts(), [step(Step::Syntax, "a")]);
        bench.end(Step::Syntax);
        assert_eq!(bench.starts(), [], "unsaved typing starts nothing else");

        // Typing without a pause: the run begins 2 s after the first change it has not seen.
        for at in 0..20 {
            bench.ms = 1_000 + at * 100;
            bench.change("w", &format!("b{at}"), false);
            assert_eq!(bench.starts(), [], "{at}");
        }
        bench.ms = 3_000;
        assert_eq!(bench.starts(), [step(Step::Syntax, "b19")]);
    }

    #[test]
    fn save_and_type_on_within_a_second() {
        let mut bench = Bench::new();
        bench.change("w", "saved", true);
        bench.ms = 200;
        bench.change("w", "typed", false);
        bench.ms = 500;
        assert_eq!(bench.starts(), [step(Step::Syntax, "saved")]);
        bench.end(Step::Syntax);
        let next = [Step::Syntax, Step::Vectors, Step::Look];
        let wanted = ["typed", "saved", "saved"];
        let wanted: Vec<_> = next
            .into_iter()
            .zip(wanted)
            .map(|(s, r)| step(s, r))
            .collect();
        assert_eq!(bench.starts(), wanted);
        bench.end(Step::Look);
        assert_eq!(bench.starts(), [step(Step::Analyze, "saved")]);

        // The started run is finished, whatever comes. Then the newest saved state is next, and
        // the one in between gets no calls.
        bench.end(Step::Syntax);
        bench.end(Step::Vectors);
        for (ms, revision) in [(1_000, "second"), (2_000, "third")] {
            bench.ms = ms;
            bench.change("w", revision, true);
            bench.ms = ms + 300;
            assert_eq!(bench.starts(), [step(Step::Syntax, revision)]);
            bench.end(Step::Syntax);
            bench.starts();
            bench.end(Step::Vectors);
            bench.end(Step::Look);
            assert_eq!(bench.starts(), []);
        }
        bench.end(Step::Analyze);
        assert_eq!(bench.starts(), [step(Step::Analyze, "third")]);
        bench.end(Step::Analyze);
        assert_eq!(bench.starts(), []);
        assert!(!bench.desk.is_busy() && !bench.desk.is_waiting());
    }

    #[test]
    fn workspaces_come_before_commits_and_the_longest_wait_first() {
        let mut bench = Bench::new();
        let ask = |bench: &mut Bench, commit: &str| {
            for stage in [Stage::Syntax, Stage::Semantic, Stage::Vectors] {
                bench.due.requested.push(Requested {
                    revision: id(commit),
                    stage,
                    of_a_commit: true,
                });
            }
            bench.desk.update(bench.due.clone(), bench.now());
        };
        ask(&mut bench, "commit");
        assert_eq!(bench.starts(), [step(Step::Syntax, "commit")]);
        bench.end(Step::Syntax);
        bench.starts();
        bench.end(Step::Look);
        bench.end(Step::Vectors);
        assert_eq!(bench.starts(), [step(Step::Analyze, "commit")]);
        ask(&mut bench, "another");
        bench.change("w1", "one", true);
        bench.ms = 10;
        bench.change("w2", "two", true);
        bench.ms = 400;
        for revision in ["one", "two", "another"] {
            assert_eq!(bench.starts()[0], step(Step::Syntax, revision));
            bench.end(Step::Syntax);
            bench.starts();
            // `starts` has already begun the next syntax stage, if there is one.
            for later in [Step::Look, Step::Vectors] {
                bench.end(later);
            }
            if bench.desk.running.contains_key(&Step::Syntax) {
                let revision = bench.desk.running.remove(&Step::Syntax).unwrap();
                bench.desk.done.remove(&(Step::Syntax, revision));
            }
        }
        for revision in ["one", "two", "another"] {
            bench.end(Step::Analyze);
            assert_eq!(bench.starts(), [step(Step::Analyze, revision)]);
        }
    }

    #[test]
    fn a_change_of_the_settings_overtakes_what_runs() {
        let mut bench = Bench::new();
        bench.change("w", "a", true);
        bench.ms = 300;
        bench.starts();
        bench.due.settings += 1;
        bench.desk.update(bench.due.clone(), bench.now());
        bench.end(Step::Syntax);
        assert_eq!(
            bench.starts(),
            [step(Step::Syntax, "a")],
            "with the new settings"
        );
        bench.end(Step::Syntax);
        assert_eq!(bench.starts().len(), 2);
    }

    #[test]
    fn saving_all_the_time_does_not_keep_calls_away() {
        let mut bench = Bench::new();
        bench.change("w", "s0", true);
        bench.ms = 300;
        bench.starts();
        bench.end(Step::Syntax);
        bench.with_calls.insert(id("s0"));
        bench.starts();
        bench.end(Step::Look);
        bench.end(Step::Vectors);
        // Names always end just after the next save.
        let mut analyzed = None;
        for at in 1..200 {
            bench.ms += 100;
            bench.change("w", &format!("s{at}"), true);
            for (step, revision) in bench.starts() {
                if step == Step::Analyze {
                    analyzed.get_or_insert((bench.ms, revision));
                }
            }
            for step in [Step::Syntax, Step::Look, Step::Vectors] {
                if bench.desk.running.contains_key(&step) {
                    bench.end(step);
                }
            }
        }
        let (ms, _) = analyzed.expect("calls became due");
        assert!(ms < 15_000, "{ms}");
    }
}
