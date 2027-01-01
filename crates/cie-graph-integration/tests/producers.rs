//! Test 4 of the plan of Phase 5: whoever changes what CIE finds must raise a number, or
//! indexes made before would keep their old facts.
//!
//! After a number was raised, `CIE_UPDATE_GOLDEN=1` writes the new hashes. It refuses to do so
//! while the numbers are the old ones.

mod common;

use cie_core::{ExtractionBatch, Stage};
use cie_indexing::HashingEmbedding;
use cie_sqlite_store::SqliteStore;
use cie_sync::{Indexer, numbers, signers};
use common::file::{Everything, Guesses, accept, scope};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const STAGES: [Stage; 3] = [Stage::Syntax, Stage::Semantic, Stage::Vectors];

/// What each stage found in one project. The stand-in for rust-analyzer finds nothing itself.
async fn hashes(root: &Path) -> [String; 3] {
    let (data, s) = (tempfile::tempdir().unwrap(), scope("producers"));
    // A checkout on Windows may have other line ends than one on Linux.
    let tree = tempfile::tempdir().unwrap();
    copy(root, tree.path());
    let root = tree.path();
    let store = SqliteStore::new(data.path());
    let (revision, _) = accept(&store, &s, root).await.unwrap();
    let indexer = Indexer {
        store: &store,
        provider: &Guesses::default(),
        embedder: Some(&HashingEmbedding),
    };
    indexer.index(&s, &revision).await.unwrap();
    let all = Everything::of(&store, &s, &revision).await;
    store.close().await;

    let own = signers(Stage::Syntax, None);
    let own: BTreeSet<&str> = own.iter().map(|one| one.name.as_str()).collect();
    let (of_syntax, of_semantic) = split(&all.facts, |name| own.contains(name));
    let (syntax, semantic) = all.coverage.split_first().unwrap();
    [
        format!("{of_syntax:?} {:?} {:?} {syntax:?}", all.chunks, all.words),
        format!("{of_semantic:?} {semantic:?}"),
        format!("{:?}", all.vectors),
    ]
    .map(|text| blake3::hash(text.as_bytes()).to_hex()[..16].to_owned())
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let to = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &to);
        } else {
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(to, text.replace("\r\n", "\n")).unwrap();
        }
    }
}

/// Entities belong to the syntax stage, the rest to whoever showed it.
fn split(
    facts: &ExtractionBatch,
    is_syntax: impl Fn(&str) -> bool,
) -> (ExtractionBatch, ExtractionBatch) {
    let part = |wanted: bool| {
        let evidence = facts.evidence.iter();
        let evidence = evidence.filter(|one| is_syntax(&one.producer.name) == wanted);
        let evidence: Vec<_> = evidence.cloned().collect();
        let ids: BTreeSet<_> = evidence.iter().map(|one| one.id.clone()).collect();
        let mut out = facts.clone();
        for one in &mut out.relationships {
            one.evidence.retain(|id| ids.contains(id));
        }
        out.relationships.retain(|one| !one.evidence.is_empty());
        out.evidence = evidence;
        if !wanted {
            out.entities.clear();
        }
        out
    };
    (part(true), part(false))
}

#[tokio::test]
async fn whoever_changes_the_facts_raises_a_number() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
    let benchmark = folder.join("../../tests/benchmark");
    let mut projects = vec!["repo".to_owned(), "walkdir".to_owned()];
    projects.extend((1..=6).map(|state| format!("revisions/{state}")));

    let mut now: BTreeMap<String, String> = BTreeMap::new();
    for stage in STAGES {
        now.insert(format!("{} numbers", stage.as_str()), numbers(stage));
    }
    for project in projects {
        let found = hashes(&benchmark.join(&project)).await;
        for (stage, hash) in STAGES.iter().zip(found) {
            now.insert(format!("{} {project}", stage.as_str()), hash);
        }
    }

    let golden = folder.join("tests/producers.json");
    let before = std::fs::read_to_string(&golden).unwrap_or_else(|_| "{}".into());
    let before: BTreeMap<String, String> = serde_json::from_str(&before).unwrap();
    let is_other = |name: &String| before.get(name).is_some_and(|old| *old != now[name]);
    for stage in STAGES {
        let stage = stage.as_str();
        let mut changed: Vec<_> = now.keys().filter(|name| is_other(name)).collect();
        changed.retain(|name| name.starts_with(stage));
        let is_raised = is_other(&format!("{stage} numbers"));
        assert!(
            changed.is_empty() || is_raised,
            "other facts, but the same numbers: {changed:?}. Raise the number of what changed them"
        );
    }
    if std::env::var_os("CIE_UPDATE_GOLDEN").is_some() {
        let text = serde_json::to_string_pretty(&now).unwrap();
        std::fs::write(&golden, text + "\n").unwrap();
        return;
    }
    assert!(
        before == now,
        "after raising a number, run with CIE_UPDATE_GOLDEN=1"
    );
}
