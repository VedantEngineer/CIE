//! Indexes a Rust project end to end and reports what was found, to try CIE on real code.
//! Needs rust-analyzer. The index stays in one file, so a second start answers at once.
//!
//! `cargo run --release -p cie-graph-integration --example index_project -- <folder>
//! [entity whose impact to show]...`
//!
//! `CIE_DATA=<folder>` says where the index is kept, else it is `target/cie-data`.
//! `CIE_DUMP=1` lists every relationship.
//! `CIE_SAMPLE=30` also prints that many verified and guessed calls to check by hand.

#[path = "../tests/common/mod.rs"]
mod common;

use cie_core::{
    EntityKey, EvidenceGrade, EvidenceRef, ExtractionBatch, RelationshipKind, TenantScope,
};
use cie_graph::{Direction, TraversalRequest, find_entities, traverse_levels};
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, RevisionStore, SourceConnector, SourceRef, accept_state,
    content_hash,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use cie_sqlite_store::SqliteStore;
use cie_sync::Indexer;
use common::{edges, file::scope, registrations};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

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
    let trusted = registrations(provider.observe(&[], 0)?.input.producer());
    let indexer = Indexer {
        store: &store,
        provider: &provider,
        // Words and names are enough to try the graph.
        embedder: None,
        trusted: &trusted,
    };
    let report = indexer.index(&s, &revision).await?;
    let note = format!("syntax {:?}, semantic {:?}", report.syntax, report.semantic);
    step("index", note.to_lowercase());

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
