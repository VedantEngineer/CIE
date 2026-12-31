//! Says what differs between two states of a Rust project, renames included.
//!
//! `cargo run --release -p cie-graph-integration --example compare_folders -- <older> <newer>`
//!
//! It needs no rust-analyzer: calls are only guessed by their names. Nothing is kept.

#[path = "../tests/common/mod.rs"]
mod common;

use cie_core::{EvidenceGrade, RevisionRef, Stage};
use cie_sqlite_store::SqliteStore;
use cie_sync::{ChangesRequest, Events, Indexer, Named, changes_between};
use common::file::{Guesses, accept, accept_commit, scope};
use std::path::PathBuf;
use std::time::Instant;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folders: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let [older, newer] = &folders[..] else {
        return Err("usage: compare_folders <older> <newer>".into());
    };
    let data = tempfile::tempdir()?;
    let (store, s) = (SqliteStore::new(data.path()), scope("compare-folders"));
    let indexer = Indexer {
        store: &store,
        provider: &Guesses::default(),
        embedder: None,
    };
    let mut sides = Vec::new();
    for (folder, sha) in [(older, "older"), (newer, "newer")] {
        let started = Instant::now();
        let id = accept_commit(&store, &s, folder, sha).await?;
        indexer.index(&s, &id).await?;
        println!("indexed {} in {:.1?}", folder.display(), started.elapsed());
        sides.push((id, Named::Reference(RevisionRef::Git { sha: sha.into() })));
    }
    let mut request = ChangesRequest::new(sides[0].1.clone(), sides[1].1.clone());
    request.min_grade = EvidenceGrade::Inferred;
    request.max_entries = ChangesRequest::MAX_ENTRIES;
    let started = Instant::now();
    let changes = changes_between(&store, &s, &request).await?;
    println!(
        "compared in {:.1?}, late: {:?}",
        started.elapsed(),
        changes.late
    );

    for file in changes.files.iter().flat_map(|files| &files.items) {
        let mark = match (&file.older, &file.newer) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        };
        println!("file {mark} {}", file.path);
    }
    for change in changes.entities.iter().flat_map(|all| &all.items) {
        let marks: Vec<&str> = change.marks.iter().map(|mark| mark.as_str()).collect();
        let (kind, name) = (&change.entity.kind, &change.entity.qualified_name);
        println!("{kind} {} {name}", marks.join("+"));
    }
    for rename in changes.renames.iter().flat_map(|all| &all.items) {
        let step = &rename.relationship.attrs["step"];
        let names = (&rename.older.qualified_name, &rename.newer.qualified_name);
        println!(
            "{} renamed {} -> {} ({step})",
            rename.newer.kind, names.0, names.1
        );
    }
    let relationships = changes.relationships.map_or(0, |all| all.total);
    println!("{relationships} relationships differ");

    // What a save costs its events: the workspace has the older state, then the newer one.
    for (folder, (id, _)) in [older, newer].into_iter().zip(&sides) {
        let started = Instant::now();
        assert_eq!(accept(&store, &s, folder).await?.0, *id);
        println!("workspace moved in {:.1?}", started.elapsed());
    }
    let at = store.event_position(&s).await?;
    if let cie_core::EventHistory::Events(events) =
        store.events_after(&s, &at.generation, 0, 100).await?
    {
        let staged = events.iter().filter_map(|event| match event {
            cie_core::Event::Stage(event) => Some(event),
            _ => None,
        });
        for event in staged.filter(|event| event.stage != Stage::Vectors) {
            let (number, stage) = (event.number, event.stage.as_str());
            let listed = event.entities.as_ref().map(Vec::len);
            println!(
                "event {number} {}: {stage} {} entities, listed {listed:?}",
                event.reference, event.count
            );
        }
    }
    Ok(())
}
