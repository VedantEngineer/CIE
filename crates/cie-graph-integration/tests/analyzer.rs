//! Test 2 of the plan of Phase 5: with the real rust-analyzer, an index that followed the
//! changes holds what a new one holds.
//!
//! `CIE_STATES=<folder>` plays other states: each folder in it is one, in the order of their
//! names. `CIE_STATES_DATA=<folder>` keeps the indexes, so that a long run can be stopped and
//! go on later. `CIE_REPOSITORY=<Git repository>` lets the new indexes read the commits from
//! there and not the folders, whose names must then end with `-<commit>`.

mod common;

use cie_core::RevisionId;
use cie_indexing::HashingEmbedding;
use cie_ingestion::{GitConnector, IngestRules, SourceConnector, SourceRef, accept_state};
use cie_semantic::RustAnalyzerProvider;
use cie_semantic::process::ProcessLimits;
use cie_semantic::provider::DEFAULT_TARGETS;
use cie_sqlite_store::SqliteStore;
use cie_sync::{IndexReport, Indexer};
use common::file::{Everything, accept, scope};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

type Files = BTreeMap<String, String>;

fn rust_analyzer() -> Option<RustAnalyzerProvider> {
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

fn benchmark() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark")
}

fn read(root: &Path) -> Files {
    fn walk(root: &Path, folder: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                let text = std::fs::read_to_string(&path).unwrap();
                // A checkout on Windows may have other line ends.
                let text = text.replace("\r\n", "\n");
                out.insert(name.replace('\\', "/"), text);
            }
        }
    }
    let mut out = Files::new();
    walk(root, root, &mut out);
    out
}

/// Puts one state on the disk, accepts it and indexes it.
async fn index(
    provider: &RustAnalyzerProvider,
    store: &SqliteStore,
    root: &Path,
) -> (RevisionId, IndexReport) {
    let s = scope("analyzer");
    let (revision, _) = accept(store, &s, root).await.unwrap();
    (revision.clone(), stages(provider, store, &revision).await)
}

/// Reads the state from a Git repository, if there is one, and else from the folder.
async fn index_new(
    provider: &RustAnalyzerProvider,
    store: &SqliteStore,
    root: &Path,
) -> RevisionId {
    let Some(repository) = std::env::var_os("CIE_REPOSITORY") else {
        return index(provider, store, root).await.0;
    };
    let revision = accept_from_git(store, Path::new(&repository), root).await;
    stages(provider, store, &revision).await;
    revision
}

async fn accept_from_git(store: &SqliteStore, repository: &Path, root: &Path) -> RevisionId {
    let s = scope("analyzer");
    let name = root.file_name().unwrap().to_str().unwrap();
    let source = SourceRef::Git {
        name: "project".into(),
        path: repository.into(),
        rev: name.rsplit('-').next().unwrap().into(),
    };
    let state = GitConnector::default().collect(&s, &source).await.unwrap();
    let rules = IngestRules::default();
    let accepted = accept_state(store, &s, &state, &rules, true);
    accepted.await.unwrap().revision_id
}

async fn stages(
    provider: &RustAnalyzerProvider,
    store: &SqliteStore,
    revision: &RevisionId,
) -> IndexReport {
    let s = scope("analyzer");
    let indexer = Indexer {
        store,
        provider,
        embedder: Some(&HashingEmbedding),
    };
    let report = indexer.index(&s, revision).await.unwrap();
    assert_eq!(store.check(&s).await.unwrap(), Vec::<String>::new());
    report
}

/// A normal run looks at one platform. `CIE_LONG=1` looks at all three, and so do the states
/// with code for one platform only.
fn one_platform(provider: RustAnalyzerProvider) -> RustAnalyzerProvider {
    match std::env::var_os("CIE_LONG") {
        Some(_) => provider,
        None => provider.with_targets([DEFAULT_TARGETS[0]]),
    }
}

/// Goes through all states, forwards and backwards, and compares each with a new index.
/// One of them is also indexed twice from nothing.
async fn play(provider: &RustAnalyzerProvider, name: &str, states: &[PathBuf], data: &Path) {
    let s = scope("analyzer");
    let last = states.len() - 1;
    let twice = SqliteStore::new(data.join("twice"));
    let again = index_new(provider, &twice, &states[last]).await;
    let again = Everything::of(&twice, &s, &again).await;
    twice.close().await;

    let ways: [(&str, Vec<usize>); 2] = [
        ("forwards", (0..=last).collect()),
        ("backwards", (0..=last).rev().collect()),
    ];
    for (way, order) in ways {
        let store = SqliteStore::new(data.join(way));
        for at in order {
            let about = format!("{name}, {way}, {}", states[at].display());
            let start = Instant::now();
            let new = SqliteStore::new(data.join(format!("new-{at}")));
            let wanted = index_new(provider, &new, &states[at]).await;
            let needed = start.elapsed();
            let start = Instant::now();
            let (found, report) = index(provider, &store, &states[at]).await;
            println!(
                "{about}: new {needed:.1?}, followed {:.1?}, names {:?}, calls {:?}",
                start.elapsed(),
                report.syntax,
                report.semantic
            );
            assert_eq!(found, wanted, "{about}");
            let wanted = Everything::of(&new, &s, &wanted).await;
            new.close().await;
            if at == last {
                assert!(again == wanted, "{about}: two new indexes differ");
            }
            let found = Everything::of(&store, &s, &found).await;
            assert!(found == wanted, "{about}");
        }
        store.close().await;
    }
}

/// States that a test makes up.
async fn play_files(name: &str, states: &[Files]) {
    let Some(provider) = rust_analyzer().map(one_platform) else {
        return;
    };
    let (trees, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut roots = Vec::new();
    for (at, state) in states.iter().enumerate() {
        let root = trees.path().join(format!("{at}"));
        let files: Vec<_> = state
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        common::file::write(&root, &files).unwrap();
        roots.push(root);
    }
    play(&provider, name, &roots, data.path()).await;
}

fn folders(root: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(root).unwrap();
    let mut out: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    out.retain(|path| path.is_dir());
    out.sort();
    out
}

/// The text must be there, or the edit would do nothing.
fn edit(states: &mut Vec<Files>, path: &str, old: &str, new: &str) {
    let mut state = states.last().unwrap().clone();
    let text = state.get_mut(path).expect(path);
    assert!(text.contains(old), "{path}: {old}");
    *text = text.replacen(old, new, 1);
    states.push(state);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_state_of_the_small_package() {
    let states = folders(&benchmark().join("revisions"));
    assert_eq!(states.len(), 6);
    let data = tempfile::tempdir().unwrap();
    let Some(provider) = rust_analyzer() else {
        return;
    };
    play(&provider, "revisions", &states, data.path()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_of_the_smoke_test_package() {
    let mut states = vec![read(&benchmark().join("repo"))];
    let (greeting, util) = ("src/greeting.rs", "src/util.rs");
    edit(&mut states, greeting, "Hello, {name}!", "Good day, {name}!");
    edit(
        &mut states,
        util,
        "name: &str) -> String",
        "name: &str, _: u8) -> String",
    );
    edit(
        &mut states,
        greeting,
        "normalize_name(name)",
        "normalize_name(name, 1)",
    );
    play_files("repo", &states).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_of_walkdir() {
    let mut first = read(&benchmark().join("walkdir"));
    let inside = ["src/", "walkdir-list/", "Cargo.toml", "README.md"];
    first.retain(|path, _| inside.iter().any(|start| path.starts_with(start)));
    let mut states = vec![first];
    // A body, a header, a second function with a known name, a dependency.
    let dent = "src/dent.rs";
    edit(
        &mut states,
        dent,
        "&self.path\n    }",
        "self.path.as_path()\n    }",
    );
    edit(
        &mut states,
        dent,
        "pub fn depth(&self) -> usize",
        "pub fn depth(&self) -> u64",
    );
    edit(
        &mut states,
        "src/error.rs",
        "use std::",
        "pub(crate) fn device_num() {}\n\nuse std::",
    );
    edit(&mut states, "Cargo.toml", "same-file = \"1.0.1\"\n", "");
    play_files("walkdir", &states).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn renames_of_walkdir() {
    let renames = benchmark().join("walkdir/renames");
    for (case, lib) in [
        ("rename-1-tests", "#[cfg(test)]\nmod tests;\n"),
        (
            "rename-2-unix-metadata",
            "#[path = \"os/unix/mod.rs\"]\npub mod unix;\n",
        ),
    ] {
        let states = ["before", "after"].map(|side| {
            let mut state = read(&renames.join(case).join(side));
            let manifest =
                "[package]\nname = \"walkdir\"\nversion = \"2.5.0\"\nedition = \"2018\"\n";
            state.insert("Cargo.toml".into(), manifest.into());
            state.insert("src/lib.rs".into(), lib.into());
            state
        });
        play_files(case, &states).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn other_states_on_request() {
    let Some(states) = std::env::var_os("CIE_STATES") else {
        return;
    };
    let states = folders(Path::new(&states));
    let data = std::env::var_os("CIE_STATES_DATA").expect("CIE_STATES_DATA");
    let Some(provider) = rust_analyzer() else {
        return;
    };
    play(&provider, "states", &states, Path::new(&data)).await;
    println!("all {} states compared", states.len());
}

/// A commit has the same files, whether CIE reads it from Git or someone unpacked it.
#[tokio::test]
async fn commits_on_request() {
    let (Some(states), Some(repository)) = (
        std::env::var_os("CIE_STATES"),
        std::env::var_os("CIE_REPOSITORY"),
    ) else {
        return;
    };
    let data = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(data.path());
    let states = folders(Path::new(&states));
    for state in &states {
        let (unpacked, _) = accept(&store, &scope("analyzer"), state).await.unwrap();
        let read = accept_from_git(&store, Path::new(&repository), state).await;
        assert_eq!(read, unpacked, "{}", state.display());
    }
    println!("{} commits read from Git", states.len());
}
