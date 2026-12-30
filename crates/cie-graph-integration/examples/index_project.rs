//! Indexes a Rust project end to end and reports what was found, to try CIE on
//! real code. Needs rust-analyzer, and Docker or `TEST_DATABASE_URL`.
//!
//! `cargo run --release -p cie-graph-integration --example index_project -- <folder>
//! [entity whose impact to show]...`
//!
//! `CIE_DUMP=1` lists every relationship.
//! `CIE_SAMPLE=30` also prints that many verified and guessed calls to check by hand.

#[path = "../tests/common/mod.rs"]
mod common;

use cie_core::{EntityKey, EvidenceGrade, EvidenceRef, RelationshipKind};
use cie_graph::{Direction, GraphStore, PostgresGraphStore, TraversalLimits, TraversalRequest};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider, resolve};
use common::db::{EphemeralPg, ingest, scope};
use common::{Project, edges, registrations};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(
        args.next()
            .ok_or("usage: index_project <folder> [entity]...")?,
    );
    let subjects: Vec<String> = args.collect();
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    let provider = RustAnalyzerProvider::detect(program, ProcessLimits::default())?;
    let db = EphemeralPg::start().await?;
    let s = scope("index-project");
    let mut clock = Instant::now();
    let mut step = |name: &str| {
        println!("{name:<8} {:>8.1?}", clock.elapsed());
        clock = Instant::now();
    };

    let (revision, files) = ingest(&db, &s, &root).await?;
    step("ingest");
    let project = Project::at(s.clone(), revision.clone(), files);
    step("parse");
    let indexes = provider.index(&project.project_files())?;
    step("index");
    let out = project.with_input(|input| resolve(input, &indexes, &provider.id()));
    step("resolve");
    let batch = project.combined(&out.batch);
    let store = PostgresGraphStore::with_producers(db.pool.clone(), registrations(provider.id()));
    let rows = store.commit_extraction(&s, &revision, &batch).await?;
    let coverage = project.coverage(&out.stats);
    store.commit_coverage(&s, &revision, &coverage).await?;
    step("store");

    let lines: usize = project.sources.iter().map(|f| f.2.lines().count()).sum();
    let calls: usize = project.sources.iter().map(|f| f.3.calls.len()).sum();
    println!(
        "files={} rust_files={} rust_lines={lines}",
        project.files.len(),
        project.sources.len()
    );
    println!(
        "entities={} rows={}",
        batch.entities.len(),
        rows.total_new_rows()
    );
    let stats = cie_semantic::SemanticStats {
        unindexed_files: Vec::new(), // shown per package
        ..out.stats.clone()
    };
    println!("calls_in_source={calls} {stats:?}");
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
    if std::env::var_os("CIE_DUMP").is_some() {
        for path in &out.stats.unindexed_files {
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
    if std::env::var_os("CIE_DUMP").is_some() {
        for (kind, source, target, grade) in &edges {
            println!("edge {grade} {kind} {source} -> {target}");
        }
    }
    println!("problems={}", project.problems.len());
    for problem in &project.problems {
        println!("  {problem}");
    }

    let names: BTreeMap<&EntityKey, &str> = batch
        .entities
        .iter()
        .map(|e| (&e.key, e.qualified_name.as_str()))
        .collect();
    sample(&project, &out.batch, &names);

    for subject in subjects {
        let found: Vec<_> = batch
            .entities
            .iter()
            .filter(|e| e.qualified_name == subject)
            .collect();
        let Some(entity) = found.first() else {
            println!("no entity named {subject}");
            continue;
        };
        let request = TraversalRequest {
            start: vec![entity.key.clone()],
            direction: Direction::Incoming,
            kinds: vec![RelationshipKind::Calls],
            min_grade: EvidenceGrade::Verified,
            limits: TraversalLimits::default(),
            ..Default::default()
        };
        let started = Instant::now();
        let impact = store.traverse(&s, &revision, &request).await?;
        println!(
            "impact of {subject}: {} callers in {:.1?}",
            impact.nodes.len().saturating_sub(1),
            started.elapsed()
        );
        if !impact.is_complete() {
            println!(
                "  INCOMPLETE: limits reached {:?}, index coverage {:?}",
                impact.limits_hit, impact.coverage
            );
        }
        for node in impact.nodes.iter().skip(1) {
            println!("  {} {}", node.depth, names[&node.key]);
        }
    }
    Ok(())
}

/// Prints calls spread evenly over the project, each with its source line.
fn sample(
    project: &Project,
    batch: &cie_core::ExtractionBatch,
    names: &BTreeMap<&EntityKey, &str>,
) {
    let size = std::env::var("CIE_SAMPLE")
        .ok()
        .and_then(|n| n.parse().ok());
    let size: usize = size.unwrap_or(0);
    let evidence: BTreeMap<_, _> = batch.evidence.iter().map(|e| (&e.id, e)).collect();
    for wanted in [EvidenceGrade::Verified, EvidenceGrade::Inferred] {
        let calls: Vec<_> = batch
            .relationships
            .iter()
            .filter(|r| r.kind == RelationshipKind::Calls)
            .filter_map(|r| {
                let best = r
                    .evidence
                    .iter()
                    .map(|id| evidence[id])
                    .max_by_key(|e| e.static_grade)?;
                (best.static_grade == Some(wanted)).then_some((r, best))
            })
            .collect();
        let every = (calls.len() / size.max(1)).max(1);
        for (call, evidence) in calls.iter().step_by(every).take(size) {
            let (path, line) = match &evidence.reference {
                EvidenceRef::IndexRecord { locator } => {
                    let mut parts = locator.rsplitn(3, ':').skip(1);
                    let line = parts.next().and_then(|l| l.parse::<usize>().ok());
                    (
                        parts.next().unwrap_or_default().to_owned(),
                        line.unwrap_or(0),
                    )
                }
                EvidenceRef::SourceSpan { span } => {
                    let file = project.sources.iter().find(|f| f.0 == span.artifact_id);
                    let path = file.map(|f| f.1.clone()).unwrap_or_default();
                    (path, span.start_line as usize - 1)
                }
                _ => continue,
            };
            let file = project.sources.iter().find(|f| f.1 == path);
            let text = file.and_then(|f| f.2.lines().nth(line)).unwrap_or_default();
            println!(
                "{wanted} {} -> {}",
                names[&call.source], names[&call.target]
            );
            println!("    {path}:{} {}", line + 1, text.trim());
        }
    }
}
