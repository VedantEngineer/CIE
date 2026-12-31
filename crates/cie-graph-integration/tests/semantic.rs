//! Runs rust-analyzer on walkdir and scores every grade against the labels.
//! Skipped when rust-analyzer is missing, unless `CIE_REQUIRE_RUST_ANALYZER` is set.

mod common;

use cie_core::EvidenceGrade::{self, Declared, Inferred, Structural, Verified};
use cie_evidence::Permissions;
use cie_relationships::{ValidationOptions, validate_batch};
use cie_semantic::process::ProcessLimits;
use cie_semantic::provider::DEFAULT_TARGETS;
use cie_semantic::{ProjectFile, RustAnalyzerProvider, SemanticProvider};
use common::{Edge, all_signers, edges, project_from_dir};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Deserialize)]
struct Labels {
    calls_exhaustive_files: Vec<String>,
    relationships: Vec<Label>,
}

#[derive(Deserialize)]
struct Label {
    kind: String,
    source: String,
    target: String,
    expected_grade: Option<String>,
    cfg: Option<String>,
    snapshot: Option<String>,
}

/// Whether a default target satisfies a label's condition. This must not depend on
/// the platform the test runs on.
fn active(cfg: Option<&str>) -> bool {
    match cfg {
        None => true,
        Some("unix" | "windows" | "not(windows)") => true,
        Some("not(any(unix, windows))") => false,
        Some(other) => panic!("unknown cfg {other}"),
    }
}

type Pair = (String, String);

/// The labels name sections by hand; the source position says which ones they are.
fn documents_match_the_labels(edges: &[Edge], labels: &Labels) {
    let section = |name: &str| match name {
        "walkdir::docs::crate_overview" => "walkdir#docs",
        "walkdir::docs::into_iter_section" => "walkdir::IntoIter#docs",
        other => panic!("unknown section {other}"),
    };
    let expected: BTreeSet<Pair> = labels
        .relationships
        .iter()
        .filter(|l| l.kind == "DOCUMENTS")
        .map(|l| (section(&l.source).to_owned(), l.target.clone()))
        .collect();
    let declared = select(edges, "DOCUMENTS", Declared);
    let missing: Vec<_> = expected.difference(&declared).collect();
    println!(
        "DOCUMENTS (declared): {}/{} labels found, {} in total",
        expected.len() - missing.len(),
        expected.len(),
        declared.len()
    );
    assert!(missing.is_empty(), "{missing:?}");
}

fn select(edges: &[Edge], kind: &str, grade: EvidenceGrade) -> BTreeSet<Pair> {
    edges
        .iter()
        .filter(|(k, _, _, g)| k == kind && *g == grade)
        .map(|(_, s, t, _)| (s.clone(), t.clone()))
        .collect()
}

fn provider() -> Option<RustAnalyzerProvider> {
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    match RustAnalyzerProvider::detect(program, ProcessLimits::default()) {
        Ok(provider) => Some(provider),
        Err(error) => {
            let required = std::env::var_os("CIE_REQUIRE_RUST_ANALYZER").is_some();
            assert!(!required, "rust-analyzer is required: {error}");
            println!("skipped: rust-analyzer is not available ({error})");
            None
        }
    }
}

/// Indexing must not run code from the project. The build script and the macro
/// would each leave a file behind (ADR 0014).
#[test]
fn indexing_never_runs_project_code() {
    let Some(provider) = provider() else { return };
    let marks = tempfile::tempdir().expect("tempdir");
    let mark = |name: &str| marks.path().join(name);
    let write = |name: &str| format!("std::fs::write({:?}, \"\").unwrap();", mark(name));
    let build = format!("fn main() {{ {} }}", write("build"));
    let derive = format!(
        "use proc_macro::TokenStream;\n#[proc_macro_derive(Mark)]\n\
         pub fn mark(_: TokenStream) -> TokenStream {{ {} TokenStream::new() }}",
        write("macro")
    );
    let files = [
        (
            "Cargo.toml",
            "[package]\nname='p'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nm={path='m'}\n",
        ),
        ("build.rs", &build),
        (
            "src/lib.rs",
            "#[derive(m::Mark)]\npub struct S;\npub fn f() { g() }\nfn g() {}\n",
        ),
        (
            "m/Cargo.toml",
            "[package]\nname='m'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n",
        ),
        ("m/src/lib.rs", &derive),
    ]
    .map(|(path, text)| ProjectFile {
        path,
        bytes: text.as_bytes(),
    });
    let provider = provider.with_targets([DEFAULT_TARGETS[0]]);
    let input = provider.observe(&files, 0).expect("input").input;
    let index = provider.analyze(&input);
    let index = index.expect("index").remove(0);
    assert!(!mark("build").exists(), "the build script ran");
    assert!(!mark("macro").exists(), "the procedural macro ran");
    let symbols = index.documents.iter().flat_map(|d| &d.occurrences);
    let g = symbols.filter(|o| o.symbol.ends_with("g().")).count();
    assert_eq!(g, 2, "ordinary code is still resolved");
}

#[test]
fn walkdir_relationships_match_the_labels() {
    let Some(provider) = provider() else { return };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let labels = std::fs::read_to_string(root.join("ground_truth/relationships.json"));
    let labels: Labels = serde_json::from_str(&labels.expect("labels")).expect("parse");
    let project = project_from_dir(&root);
    assert!(project.gaps.is_empty(), "{:?}", project.gaps);

    let started = std::time::Instant::now();
    let input = provider
        .observe(&project.project_files(), 0)
        .expect("input")
        .input;
    let indexes = provider.analyze(&input).expect("index");
    let indexed = started.elapsed();
    let started = std::time::Instant::now();
    let run = || project.with_input(|i| cie_semantic::resolve(i, &indexes, &input.producer()));
    let out = run();
    let resolved = started.elapsed();
    assert_eq!(out, run(), "resolution must be deterministic");

    let batch = project.combined(&out);
    let known = BTreeMap::new();
    let (standard, signers) = (Permissions::standard(), all_signers(&input.producer()));
    let options = ValidationOptions::new(&project.revision, &known, &standard, &signers);
    let (batch, _) = validate_batch(&batch, &options).expect("valid batch");
    let edges = edges(&batch);

    println!("=== Phase 3 benchmark (walkdir 2.5.0) ===");
    println!(
        "producer={} index={indexed:?} resolve={resolved:?}",
        input.producer().version
    );
    println!("{:?}", out.stats);
    let mut counts: BTreeMap<(EvidenceGrade, &str), usize> = BTreeMap::new();
    for (kind, _, _, grade) in &edges {
        *counts.entry((*grade, kind)).or_default() += 1;
    }
    println!("counts={counts:?}");
    documents_match_the_labels(&edges, &labels);
    if std::env::var_os("CIE_DUMP").is_some() {
        for (kind, source, target, grade) in &edges {
            println!("edge {grade} {kind} {source} -> {target}");
        }
    }

    let labeled = |kind: &str, want_active: bool| -> BTreeSet<Pair> {
        labels
            .relationships
            .iter()
            .filter(|l| l.kind == kind && l.snapshot.is_none())
            .filter(|l| l.expected_grade.is_some())
            .filter(|l| active(l.cfg.as_deref()) == want_active)
            .map(|l| (l.source.clone(), l.target.clone()))
            .collect()
    };

    // CALLS are labeled completely for these files, so precision is exact there.
    let ids: BTreeSet<_> = project
        .sources
        .iter()
        .filter(|(_, path, ..)| labels.calls_exhaustive_files.contains(path))
        .map(|(id, ..)| id)
        .collect();
    let scored: BTreeSet<&str> = batch
        .entities
        .iter()
        .filter(|e| (e.location.as_ref()).is_some_and(|l| ids.contains(&l.artifact_id)))
        .map(|e| e.qualified_name.as_str())
        .collect();
    let in_scope = |set: BTreeSet<Pair>| -> BTreeSet<Pair> {
        set.into_iter()
            .filter(|(source, _)| scored.contains(source.as_str()))
            .collect()
    };
    let verified = in_scope(select(&edges, "CALLS", Verified));
    let expected = labeled("CALLS", true);
    println!(
        "Verified CALLS: {}/{} correct, {}/{} labels found",
        verified.intersection(&expected).count(),
        verified.len(),
        expected.intersection(&verified).count(),
        expected.len()
    );
    assert_eq!(verified, expected, "Verified CALLS must equal the labels");

    // Guesses stand for code the index does not cover: other platforms' labels.
    let inferred = in_scope(select(&edges, "CALLS", Inferred));
    let inactive = labeled("CALLS", false);
    println!(
        "Inferred CALLS: {}/{} correct, {}/{} labels found",
        inferred.intersection(&inactive).count(),
        inferred.len(),
        inactive.intersection(&inferred).count(),
        inactive.len()
    );
    for (source, target) in inferred.difference(&inactive) {
        println!("  wrong guess: {source} -> {target}");
    }
    for (source, target) in inactive.difference(&inferred) {
        println!("  not guessed: {source} -> {target}");
    }

    // CONTAINS is labeled completely for some files. A DEFINES edge states the same
    // ownership from the index, so the same labels judge it.
    #[derive(Deserialize)]
    struct EntityLabels {
        exhaustively_labeled_files: Vec<String>,
    }
    let text = std::fs::read_to_string(root.join("ground_truth/entities.json"));
    let files: EntityLabels = serde_json::from_str(&text.expect("labels")).expect("parse");
    let files: BTreeSet<_> = project
        .sources
        .iter()
        .filter(|(_, path, ..)| files.exhaustively_labeled_files.contains(path))
        .map(|(id, ..)| id)
        .collect();
    let owned: BTreeSet<&str> = batch
        .entities
        .iter()
        .filter(|e| (e.location.as_ref()).is_some_and(|l| files.contains(&l.artifact_id)))
        .map(|e| e.qualified_name.as_str())
        .collect();
    let contains = labeled("CONTAINS", true);
    for (kind, grade) in [("CONTAINS", Structural), ("DEFINES", Verified)] {
        let found: BTreeSet<Pair> = select(&edges, kind, grade)
            .into_iter()
            .filter(|(_, target)| owned.contains(target.as_str()))
            .collect();
        let wrong: Vec<_> = found.difference(&contains).collect();
        println!(
            "{kind} ({grade}): {}/{} correct",
            found.len() - wrong.len(),
            found.len()
        );
        assert!(!found.is_empty() && wrong.is_empty(), "{kind}: {wrong:?}");
    }
    // The labels cover every dependency of this package.
    let declared: BTreeSet<Pair> = select(&edges, "DEPENDS_ON", Declared)
        .into_iter()
        .filter(|(source, _)| source == "walkdir" || source.starts_with("Cargo.toml#"))
        .collect();
    assert_eq!(declared, labeled("DEPENDS_ON", true));
    println!("DEPENDS_ON (declared): {0}/{0} correct", declared.len());
    // The only trait implementation and override inside the project.
    for kind in ["IMPLEMENTS", "OVERRIDES"] {
        let found = select(&edges, kind, Verified);
        assert_eq!(found, labeled(kind, true), "{kind}");
        println!("{kind} (verified): {0}/{0} correct", found.len());
    }

    for (kind, grade) in [("DEFINES", Verified), ("TESTS", Inferred)] {
        let expected = labeled(kind, true);
        let found = select(&edges, kind, grade);
        let missing: Vec<_> = expected.difference(&found).collect();
        println!(
            "{kind} ({grade}): {} labels, missing {missing:?}",
            expected.len()
        );
        assert!(missing.is_empty(), "{kind}: {missing:?}");
    }
}
