//! A second way to compare two revisions, slow and simple, and a reader of events.

use super::file::{Guesses, accept_commit, scope};
use cie_core::{
    Answering, Changes, EntityKey, EntityKind, Event, EventHistory, EvidenceGrade, Mark,
    Relationship, RevisionId, RevisionRef, Stage, TenantScope,
};
use cie_ingestion::RevisionStore;
use cie_ingestion::ids::artifact_id;
use cie_sqlite_store::SqliteStore;
use cie_sync::{ChangesRequest, Events, Indexer, Named, changes_between};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Everything of one revision, by names.
struct Whole {
    files: BTreeMap<String, String>,
    /// Path, header and body.
    entities: BTreeMap<EntityKey, [Option<String>; 3]>,
    kinds: BTreeMap<EntityKey, String>,
    relationships: BTreeMap<String, (EvidenceGrade, Relationship)>,
}

impl Whole {
    async fn of(store: &SqliteStore, s: &TenantScope, revision: &RevisionId) -> Self {
        let listed = RevisionStore::files(store, s, revision).await.unwrap();
        let mut paths = BTreeMap::new();
        let mut files = BTreeMap::new();
        for file in listed.unwrap().files() {
            let id = artifact_id(&s.project_id, &file.path, &file.content_hash);
            paths.insert(id, file.path.clone());
            files.insert(file.path.clone(), format!("{file:?}"));
        }
        let mut snapshot = store.snapshot(s, revision).await.unwrap().unwrap();
        let facts = snapshot.facts().await.unwrap();
        let grades: BTreeMap<_, _> = facts
            .evidence
            .iter()
            .map(|e| (&e.id, e.static_grade.unwrap()))
            .collect();
        let relationships = facts.relationships.iter().map(|r| {
            let grade = r.evidence.iter().map(|id| grades[id]).max().unwrap();
            (r.id.to_string(), (grade, r.clone()))
        });
        let mut entities = BTreeMap::new();
        let mut kinds = BTreeMap::new();
        for entity in &facts.entities {
            let place = entity.location.as_ref();
            let path = place.map(|place| paths[&place.artifact_id].clone());
            let about = [path, entity.signature.clone(), entity.content_hash.clone()];
            entities.insert(entity.key.clone(), about);
            kinds.insert(entity.key.clone(), entity.kind.to_string());
        }
        Self {
            relationships: relationships.collect(),
            files,
            entities,
            kinds,
        }
    }
}

fn differ<K: Ord + Clone, V: PartialEq>(
    older: &BTreeMap<K, V>,
    newer: &BTreeMap<K, V>,
) -> BTreeSet<K> {
    let keys = older.keys().chain(newer.keys());
    keys.filter(|key| older.get(key) != newer.get(key))
        .cloned()
        .collect()
}

/// Compares the answer of `ChangesBetween` with what stands in both revisions, renames aside.
pub async fn check_changes(
    store: &SqliteStore,
    s: &TenantScope,
    older: &RevisionId,
    newer: &RevisionId,
    about: &str,
) -> Changes {
    let sides = [older, newer].map(|id| Named::Revision(id.clone()));
    let [first, second] = sides;
    let mut request = ChangesRequest::new(first, second);
    request.min_grade = EvidenceGrade::Inferred;
    request.max_entries = ChangesRequest::MAX_ENTRIES;
    request.timeout = ChangesRequest::MAX_TIMEOUT;
    let found = changes_between(store, s, &request).await.unwrap();
    assert!(found.late.is_empty(), "{about}");
    let (old, new) = (
        Whole::of(store, s, older).await,
        Whole::of(store, s, newer).await,
    );

    let files = found.files.as_ref().unwrap();
    let paths: BTreeSet<String> = files.items.iter().map(|f| f.path.clone()).collect();
    assert_eq!(paths, differ(&old.files, &new.files), "{about}");
    for file in &files.items {
        let is_there = (file.older.is_some(), file.newer.is_some());
        let expected = [&old, &new].map(|side| side.files.contains_key(&file.path));
        assert_eq!(is_there, expected.into(), "{about}");
    }

    let mut expected: BTreeMap<EntityKey, Vec<Mark>> = BTreeMap::new();
    for key in differ(&old.entities, &new.entities) {
        let marks = match (old.entities.get(&key), new.entities.get(&key)) {
            (None, _) => vec![Mark::Added],
            (_, None) => vec![Mark::Removed],
            (Some(old), Some(new)) => {
                let marks = [Mark::Moved, Mark::Signature, Mark::Body];
                let marks = marks.into_iter().zip(old.iter().zip(new));
                marks.filter(|(_, (a, b))| a != b).map(|m| m.0).collect()
            }
        };
        let kind = new.kinds.get(&key).or(old.kinds.get(&key)).unwrap();
        let only_there = ["module", "package", "package_version", "repository"];
        let is_plain = only_there.contains(&kind.as_str());
        if marks == [Mark::Added] || marks == [Mark::Removed] || !is_plain {
            expected.insert(key, marks);
        }
    }
    let changes = found.entities.as_ref().unwrap().items.iter();
    let mut entities: BTreeMap<_, _> = changes
        .map(|change| (change.entity.key.clone(), change.marks.clone()))
        .collect();
    for rename in &found.renames.as_ref().unwrap().items {
        // It stands in place of the two.
        let there = entities.insert(rename.newer.key.clone(), vec![Mark::Added]);
        assert_eq!(there, None, "{about}");
        if !new.entities.contains_key(&rename.older.key) {
            let there = entities.insert(rename.older.key.clone(), vec![Mark::Removed]);
            assert_eq!(there, None, "{about}");
        }
    }
    assert_eq!(entities, expected, "{about}");

    let calls = found.semantic_compared;
    let state = |side: &Whole| -> BTreeMap<String, String> {
        let all = side.relationships.iter();
        let all = all.filter(|(_, (_, r))| calls || r.kind.stage() == Some(Stage::Syntax));
        all.map(|(id, (grade, r))| (id.clone(), format!("{grade} {:?}", r.attrs)))
            .collect()
    };
    let changes = &found.relationships.as_ref().unwrap().items;
    let ids: BTreeSet<String> = changes.iter().map(|c| c.id.to_string()).collect();
    assert_eq!(ids, differ(&state(&old), &state(&new)), "{about}");
    for change in changes {
        let is_there = [&change.older, &change.newer].map(Option::is_some);
        let id = change.id.to_string();
        let expected = [&old, &new].map(|side| side.relationships.contains_key(&id));
        assert_eq!(is_there, expected, "{about}");
    }
    found
}

/// Knows the project only from its events.
#[derive(Default)]
pub struct Reader {
    generation: String,
    number: u64,
    answers: BTreeMap<(String, Stage), RevisionId>,
    /// Entities of each reference.
    entities: BTreeMap<String, BTreeSet<EntityKey>>,
    pub seen: usize,
    /// What each deployment reference stands for.
    running: BTreeMap<String, String>,
}

fn table(answers: Vec<Answering>) -> BTreeMap<(String, Stage), RevisionId> {
    let row = |a: Answering| ((a.reference.to_string(), a.stage), a.revision);
    answers.into_iter().map(row).collect()
}

impl Reader {
    pub async fn follow(&mut self, store: &SqliteStore, s: &TenantScope, about: &str) {
        if self.generation.is_empty() {
            // Projects of tests are read from their first event on.
            self.generation = store.event_position(s).await.unwrap().generation;
        }
        loop {
            let events = store
                .events_after(s, &self.generation, self.number, 7)
                .await;
            let EventHistory::Events(events) = events.unwrap() else {
                panic!("{about}: events are missing");
            };
            if events.is_empty() {
                break;
            }
            for event in events {
                assert_eq!(event.number(), self.number + 1, "{about}");
                self.number = event.number();
                self.seen += 1;
                let event = match event {
                    Event::Stage(event) => event,
                    Event::Deployment(event) => {
                        let name = event.reference.to_string();
                        let before = match event.after {
                            Some(after) => self.running.insert(name, after),
                            None => self.running.remove(&name),
                        };
                        assert_eq!(before, event.before, "{about}");
                        continue;
                    }
                };
                let name = event.reference.to_string();
                let key = (name.clone(), event.stage);
                let before = match event.after {
                    Some(after) => self.answers.insert(key, after),
                    None => self.answers.remove(&key),
                };
                assert_eq!(before, event.before, "{about}");
                let changed = event.entities.unwrap();
                assert_eq!(changed.len() as u64, event.count);
                let entities = self.entities.entry(name).or_default();
                for one in changed {
                    let key = one.entity.key;
                    if event.stage != Stage::Syntax {
                        assert_eq!(one.marks, [Mark::Relationships], "{about}");
                    } else if one.marks.contains(&Mark::Added) {
                        assert!(entities.insert(key), "{about}");
                    } else if one.marks.contains(&Mark::Removed) {
                        assert!(entities.remove(&key), "{about}");
                    } else {
                        assert!(entities.contains(&key), "{about}");
                    }
                }
            }
        }
        let now = store.event_position(s).await.unwrap();
        assert_eq!(
            (&now.generation, now.number),
            (&self.generation, self.number)
        );
        assert_eq!(self.answers, table(now.answers), "{about}");
        let running = now.running.into_iter();
        let running = running.map(|now| (now.reference.to_string(), now.commit));
        assert_eq!(self.running, running.collect(), "{about}");
        for ((name, stage), revision) in &self.answers {
            if *stage == Stage::Syntax {
                let snapshot = store.snapshot(s, revision).await.unwrap();
                let facts = snapshot.unwrap().facts().await.unwrap();
                let keys: BTreeSet<_> = facts.entities.into_iter().map(|e| e.key).collect();
                assert_eq!(self.entities[name], keys, "{about}: {name}");
            }
        }
    }
}

/// What changed in the labelled rename that a question of the benchmark is about.
pub async fn rename_case(question: &str) -> Changes {
    let (case, library) = match question {
        "q10" => ("rename-1-tests", "#[cfg(test)]\nmod tests;\n"),
        "q11" => ("rename-2-unix-metadata", "mod os {\n    mod unix;\n}\n"),
        other => panic!("{other} is about no rename"),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = root
        .join("../../tests/benchmark/walkdir/renames")
        .join(case);
    let data = tempfile::tempdir().unwrap();
    let (store, s) = (SqliteStore::new(data.path()), scope(case));
    let mut sides = Vec::new();
    for side in ["before", "after"] {
        // The labelled folders hold only the files that moved, so the rest is added here.
        let tree = tempfile::tempdir().unwrap();
        super::copy(&root.join(side), tree.path()).unwrap();
        let manifest = "[package]\nname = \"walkdir\"\nversion = \"0.1.0\"\n";
        std::fs::write(tree.path().join("Cargo.toml"), manifest).unwrap();
        std::fs::write(tree.path().join("src/lib.rs"), library).unwrap();
        let id = accept_commit(&store, &s, tree.path(), side).await.unwrap();
        let indexer = Indexer {
            store: &store,
            provider: &Guesses::default(),
            embedder: None,
        };
        indexer.index(&s, &id).await.unwrap();
        sides.push(Named::Reference(RevisionRef::Git { sha: side.into() }));
    }
    let [older, newer] = sides.try_into().unwrap();
    let mut request = ChangesRequest::new(older, newer);
    request.min_grade = EvidenceGrade::Inferred;
    request.timeout = ChangesRequest::MAX_TIMEOUT;
    changes_between(&store, &s, &request).await.unwrap()
}

/// The names of both ends of each renamed module, which is what a file is in Rust.
pub fn moved_modules(changes: &Changes) -> Vec<String> {
    let renames = changes.renames.iter().flat_map(|renames| &renames.items);
    let modules = renames.filter(|rename| rename.newer.kind == EntityKind::Module);
    let ends = modules.flat_map(|rename| [&rename.newer, &rename.older]);
    ends.map(|end| end.qualified_name.clone()).collect()
}
