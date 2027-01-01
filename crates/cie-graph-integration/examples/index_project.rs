//! Indexes a Rust project end to end and reports what was found, to try CIE on real code.
//! Needs rust-analyzer. The index stays in one file, so a second start answers at once.
//!
//! `cargo run --release -p cie-graph-integration --example index_project -- <folder>
//! [entity whose impact to show]...`
//!
//! `CIE_DATA=<folder>` says where the index is kept, else it is `target/cie-data`.
//! `CIE_WATCH=1` goes on: edit the project, and it says what changed and when names and
//! calls are up to date.
//! `CIE_COPY=<file>` writes a copy of the finished index, and `CIE_RESTORE=<file>` first puts
//! one back, for the same folder.
//! `CIE_CLEAN=preview` says what cleaning up would remove, and `CIE_CLEAN=1` removes it. With
//! `CIE_WATCH=1`, CIE does so by itself, at the start and once a day.
//! `CIE_DUMP=1` lists every relationship.
//! `CIE_SAMPLE=30` also prints that many verified and guessed calls to check by hand.

#[path = "../tests/common/mod.rs"]
mod common;

use cie_core::{
    EntityKey, Event, EventHistory, EvidenceGrade, EvidenceRef, ExtractionBatch, RelationshipKind,
    RevisionRef, Stage, StageEvent, TenantScope,
};
use cie_graph::{Direction, TraversalRequest, find_entities, traverse_levels};
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, RevisionStore, SourceConnector, SourceRef, accept_state,
    content_hash, read_folder,
};
use cie_retrieval::{Needed, Snapshots};
use cie_semantic::RustAnalyzerProvider;
use cie_semantic::process::ProcessLimits;
use cie_sqlite_store::SqliteStore;
use cie_sync::{Cleaner, Events, Keep, Runner, RunnerOptions, SyncStore};
use common::{edges, file::scope};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Files = BTreeMap<String, String>;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args.next();
    let root = PathBuf::from(root.ok_or("usage: index_project <folder> [entity]...")?);
    let root = std::fs::canonicalize(root)?;
    let subjects: Vec<String> = args.collect();
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    let provider = RustAnalyzerProvider::detect(program, ProcessLimits::default())?;
    let beside = || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cie-data");
    let data = std::env::var_os("CIE_DATA").map_or_else(beside, PathBuf::from);
    let store = SqliteStore::new(data);
    // Each folder is a project of its own.
    let s = scope(&format!("index-project {}", root.display()));

    if let Some(copy) = std::env::var_os("CIE_RESTORE") {
        store.restore(&s, Path::new(&copy)).await?;
        println!("restored {}", copy.display());
    }

    let mut clock = Instant::now();
    let mut step = |name: &str, note: String| {
        println!("{name:<8} {:>8.1?}  {note}", clock.elapsed());
        clock = Instant::now();
    };
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let source = SourceRef::LocalFilesystem {
        name: name.into_owned(),
        root,
        workspace_id: "index-project".into(),
    };
    let connector = LocalFilesystemConnector::default();
    let state = connector.collect(&s, &source).await?;
    step("read", format!("{} files", state.files.len()));
    let accepted = accept_state(&store, &s, &state, &IngestRules::default(), true).await?;
    let revision = accepted.revision_id;
    step("accept", format!("revision {revision}"));
    let options = RunnerOptions {
        report: Arc::new(|text| eprintln!("{text}")),
        ..RunnerOptions::default()
    };
    // Words and names are enough to try the graph, so there is no model.
    let (shared, provider) = (Arc::new(store.clone()), Arc::new(provider));
    let runner = Arc::new(Runner::new(shared, provider, None, s.clone(), options));
    if !runner.settle().await? {
        return Err("another program indexes this project".into());
    }
    for stage in [Stage::Syntax, Stage::Semantic] {
        if let Some(attempt) = store.attempt(&s, &revision, stage).await? {
            println!("the {} stage {}", stage.as_str(), attempt.state);
        }
    }
    step("index", format!("{} files parsed", runner.parsed_files()));
    if let Ok(clean) = std::env::var("CIE_CLEAN") {
        let started = Instant::now();
        let found = match clean == "preview" {
            true => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
                let keep = Keep {
                    now: now.as_millis() as i64,
                    saved: Keep::WEEK,
                    events: Keep::WEEK,
                };
                store.preview_cleaning(&s, &keep).await?
            }
            false => {
                let done = runner.clean().await?;
                done.ok_or("another program indexes this project")?
            }
        };
        println!(
            "clean {clean} in {:.1?}: {} old states, {} events, {} fact sets, {} entities, \
             {} texts, {} contents ({} kB)",
            started.elapsed(),
            found.revisions.len(),
            found.events,
            found.sets,
            found.entities,
            found.texts,
            found.contents,
            found.content_bytes / 1024
        );
    }
    if let Some(copy) = std::env::var_os("CIE_COPY") {
        store.copy(&s, Path::new(&copy)).await?;
        step("copy", copy.display().to_string());
    }
    if std::env::var_os("CIE_WATCH").is_some() {
        tokio::spawn(async move { runner.run().await });
        return watch(&store, &s, &source).await;
    }

    let snapshot = store.snapshot(&s, &revision).await?;
    let mut snapshot = snapshot.ok_or("the revision was just indexed")?;
    for subject in subjects {
        let started = Instant::now();
        let found = find_entities(&mut snapshot, &subject, 1).await?;
        let Some((_, entity)) = found.first().filter(|(_, e)| e.qualified_name == subject) else {
            println!("no entity named {subject}");
            continue;
        };
        let request = TraversalRequest {
            start: vec![entity.key.clone()],
            direction: Direction::Incoming,
            kinds: vec![RelationshipKind::Calls],
            min_grade: EvidenceGrade::Verified,
            ..Default::default()
        };
        let impact = traverse_levels(&mut snapshot, &request).await?;
        let keys: Vec<EntityKey> = impact.nodes.iter().map(|node| node.key.clone()).collect();
        let infos = cie_graph::GraphNames::entity_infos(&mut snapshot, &keys).await?;
        let names: BTreeMap<_, _> = infos.iter().map(|e| (&e.key, &e.qualified_name)).collect();
        println!(
            "impact of {subject}: {} callers in {:.1?}",
            impact.nodes.len().saturating_sub(1),
            started.elapsed()
        );
        if !impact.is_complete() {
            println!(
                "  INCOMPLETE: limits reached {:?}, index coverage {:?}, {} files not fully read",
                impact.limits_hit,
                impact.coverage,
                impact.reading.gaps.len()
            );
        }
        for node in impact.nodes.iter().skip(1) {
            println!("  {} {}", node.depth, names[&node.key]);
        }
    }

    let batch = snapshot.facts().await?;
    let dump = std::env::var_os("CIE_DUMP").is_some();
    println!("entities={}", batch.entities.len());
    for gap in &snapshot.syntax_result.coverage.gaps {
        let message = gap.message.as_deref().unwrap_or_default();
        println!("  not fully read: {} {:?} {message}", gap.path, gap.reason);
    }
    if let Some(coverage) = snapshot
        .semantic_result
        .as_ref()
        .and_then(|result| result.coverage.index.as_ref())
    {
        println!("unresolved_calls={}", coverage.unresolved_calls);
        for package in &coverage.packages {
            let note = match package.indexed_files {
                0 => "NOT INDEXED, only guesses: a separate project?",
                n if n < package.files => "partly indexed",
                _ => continue,
            };
            println!(
                "  package '{}': {} of {} Rust files indexed. {note}",
                package.directory, package.indexed_files, package.files
            );
        }
        for path in coverage.unindexed_files.iter().filter(|_| dump) {
            println!("unindexed {path}");
        }
    }
    let edges = edges(&batch);
    let mut counts: BTreeMap<(EvidenceGrade, &str), usize> = BTreeMap::new();
    for (kind, _, _, grade) in &edges {
        *counts.entry((*grade, kind)).or_default() += 1;
    }
    for ((grade, kind), count) in counts {
        println!("  {grade:<10} {kind:<12} {count}");
    }
    for (kind, source, target, grade) in edges.iter().filter(|_| dump) {
        println!("edge {grade} {kind} {source} -> {target}");
    }
    let size = std::env::var("CIE_SAMPLE").ok();
    if let Some(size) = size.and_then(|n| n.parse().ok()) {
        let files = rust_files(&store, &s, &revision).await?;
        sample(&files, &batch, size);
    }
    Ok(())
}

/// Reads the folder every second, as long as the program runs.
async fn watch(
    store: &SqliteStore,
    s: &TenantScope,
    source: &SourceRef,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("watching, end with Ctrl+C");
    let connector = LocalFilesystemConnector::default();
    let at = RevisionRef::Workspace {
        id: "index-project".into(),
    };
    let rules = IngestRules::default();
    let mut changed: Option<Instant> = None;
    let mut last = [String::new(), String::new()];
    let mut read = Instant::now();
    let mut position = store.event_position(s).await?;
    loop {
        if read.elapsed() > Duration::from_secs(1) {
            let accepted = read_folder(store, &connector, s, source, &at, &rules).await?;
            if accepted.moved {
                changed = Some(Instant::now());
                println!("saved: {}", accepted.revision_id);
            }
            read = Instant::now();
        }
        for (semantic, last) in [false, true].into_iter().zip(&mut last) {
            let needed = Needed {
                semantic,
                vectors: None,
            };
            let what = if semantic { "calls" } else { "names" };
            let now = match store.open(s, &at, &needed).await {
                Err(error) => error.to_string(),
                Ok(snapshot) => match snapshot.standing().newer {
                    None => "up to date".into(),
                    Some(newer) => {
                        let stage = newer.missing.as_str();
                        format!("from before, the {stage} stage {}", newer.state)
                    }
                },
            };
            if let (true, Some(changed)) = (now != *last, changed) {
                println!("  {:>6.1?} {what}: {now}", changed.elapsed());
            }
            *last = now;
        }
        let events = store.events_after(s, &position.generation, position.number, 100);
        match events.await? {
            EventHistory::Events(events) => {
                for event in events {
                    position.number = event.number();
                    if let Event::Stage(event) = event {
                        tell(&event);
                    }
                }
            }
            EventHistory::NotAvailable => {
                println!("  all may be different now");
                position = store.event_position(s).await?;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Says which entities are not what they were.
fn tell(event: &StageEvent) {
    let files = event.files.map(|files| format!("{files} files, "));
    println!(
        "  event {}, {}: {}{} entities changed",
        event.number,
        event.stage.as_str(),
        files.unwrap_or_default(),
        event.count
    );
    for changed in event.entities.iter().flatten().take(20) {
        let marks: Vec<&str> = changed.marks.iter().map(|mark| mark.as_str()).collect();
        let name = &changed.entity;
        println!(
            "    {} {} ({})",
            name.kind,
            name.qualified_name,
            marks.join(", ")
        );
    }
}

/// The text of each Rust file as it was indexed.
async fn rust_files(
    store: &SqliteStore,
    scope: &TenantScope,
    revision: &cie_core::RevisionId,
) -> Result<Files, Box<dyn std::error::Error>> {
    let listed = RevisionStore::files(store, scope, revision).await?;
    let mut out = Files::new();
    for file in listed.iter().flat_map(|listed| listed.files()) {
        if file.path.ends_with(".rs") {
            let bytes = store.content(scope, &file.content_hash).await?;
            debug_assert_eq!(content_hash(&bytes), file.content_hash);
            out.insert(file.path.clone(), String::from_utf8_lossy(&bytes).into());
        }
    }
    Ok(out)
}

/// Prints calls spread evenly over the project, each with its source line.
fn sample(files: &Files, batch: &ExtractionBatch, size: usize) {
    let entities = batch.entities.iter();
    let names: BTreeMap<_, _> = entities.map(|e| (&e.key, &e.qualified_name)).collect();
    let evidence: BTreeMap<_, _> = batch.evidence.iter().map(|e| (&e.id, e)).collect();
    for wanted in [EvidenceGrade::Verified, EvidenceGrade::Inferred] {
        let calls = batch.relationships.iter();
        let calls: Vec<_> = calls
            .filter(|r| r.kind == RelationshipKind::Calls)
            .filter_map(|r| {
                let all = r.evidence.iter().map(|id| evidence[id]);
                let best = all.max_by_key(|e| e.static_grade)?;
                (best.static_grade == Some(wanted)).then_some((r, best))
            })
            .collect();
        let every = (calls.len() / size.max(1)).max(1);
        for (call, evidence) in calls.iter().step_by(every).take(size) {
            // `path:line:column`, the line counted from zero
            let EvidenceRef::IndexRecord { locator } = &evidence.reference else {
                continue;
            };
            let mut parts = locator.rsplitn(3, ':').skip(1);
            let line = parts.next().and_then(|l| l.parse::<usize>().ok());
            let (line, path) = (line.unwrap_or(0), parts.next().unwrap_or_default());
            let text = files.get(path).and_then(|text| text.lines().nth(line));
            println!(
                "{wanted} {} -> {}",
                names[&call.source], names[&call.target]
            );
            println!(
                "    {path}:{} {}",
                line + 1,
                text.unwrap_or_default().trim()
            );
        }
    }
}
