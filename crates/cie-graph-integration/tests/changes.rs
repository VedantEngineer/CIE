//! What changed between two revisions, renames and events (plan of Phase 5, test 10).

mod common;

use cie_core::{
    ChangeList, Changes, EntityChange, EntityKind, Event, EventHistory, EvidenceGrade, Mark,
    RevisionId, RevisionRef, RuntimeMode, Stage, StageEvent, StageState, TenantScope,
};
use cie_evidence::Permissions;
use cie_indexing::{Embedding, EmbeddingProvider, HashingEmbedding, SpaceId};
use cie_ingestion::RevisionStore;
use cie_sqlite_store::SqliteStore;
use cie_sync::{
    ChangesError, ChangesRequest, EmbeddingOutcome, Events, Indexer, Named, ProjectSettings,
    Runner, RunnerOptions, SyncStore, changes_between,
};
use common::changes::{Reader, check_changes, moved_modules, rename_case};
use common::file::{Guesses, accept, accept_commit, scope, workspace, write};
use sqlx::Connection;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

type Test = Result<(), Box<dyn std::error::Error>>;
type Tree<'a> = &'a [(&'a str, &'a str)];

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";

struct Setup {
    store: SqliteStore,
    scope: TenantScope,
    provider: Arc<Guesses>,
    data: tempfile::TempDir,
}

fn git(sha: &str) -> RevisionRef {
    RevisionRef::Git { sha: sha.into() }
}

impl Setup {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        Self {
            store: SqliteStore::new(data.path()),
            scope: scope("changes"),
            provider: Arc::default(),
            data,
        }
    }

    fn tree(files: Tree) -> tempfile::TempDir {
        let tree = tempfile::tempdir().unwrap();
        write(tree.path(), files).unwrap();
        if !tree.path().join("Cargo.toml").exists() {
            write(tree.path(), &[("Cargo.toml", MANIFEST)]).unwrap();
        }
        tree
    }

    async fn index(&self, revision: &RevisionId) {
        let indexer = Indexer {
            store: &self.store,
            provider: self.provider.as_ref(),
            embedder: Some(&HashingEmbedding),
        };
        indexer.index(&self.scope, revision).await.unwrap();
    }

    async fn commit(&self, sha: &str, files: Tree<'_>) -> RevisionId {
        let tree = Self::tree(files);
        let id = accept_commit(&self.store, &self.scope, tree.path(), sha).await;
        let id = id.unwrap();
        self.index(&id).await;
        id
    }

    /// Saves the files as the workspace, without any stage.
    async fn save(&self, files: Tree<'_>) -> RevisionId {
        let tree = Self::tree(files);
        let accepted = accept(&self.store, &self.scope, tree.path()).await;
        accepted.unwrap().0
    }

    async fn settle(&self) {
        let runner = Runner::new(
            Arc::new(self.store.clone()),
            self.provider.clone(),
            Some(Arc::new(HashingEmbedding)),
            self.scope.clone(),
            RunnerOptions::default(),
        );
        assert!(Arc::new(runner).settle().await.unwrap());
    }

    async fn ask(&self, request: &ChangesRequest) -> Result<Changes, ChangesError> {
        changes_between(&self.store, &self.scope, request).await
    }

    /// Two states, also compared in the other direction.
    async fn compare(&self, older: Tree<'_>, newer: Tree<'_>) -> Changes {
        let (a, b) = (self.commit("a", older).await, self.commit("b", newer).await);
        check_changes(&self.store, &self.scope, &b, &a, "backwards").await;
        check_changes(&self.store, &self.scope, &a, &b, "forwards").await
    }

    /// `number` counts those that the caller has seen.
    async fn events(&self, number: &mut u64) -> Vec<StageEvent> {
        let at = self.store.event_position(&self.scope).await.unwrap();
        let events = self
            .store
            .events_after(&self.scope, &at.generation, *number, 100);
        let EventHistory::Events(events) = events.await.unwrap() else {
            panic!("events are missing");
        };
        *number = at.number;
        let staged = events.into_iter().map(|event| match event {
            Event::Stage(event) => event,
            Event::Deployment(event) => panic!("{event:?}"),
        });
        staged.collect()
    }

    async fn check(&self) {
        let found = self.store.check(&self.scope).await.unwrap();
        assert_eq!(found, Vec::<String>::new());
    }

    async fn sql(&self, sql: &'static str) {
        self.store.close().await;
        let s = &self.scope;
        let mut found = Vec::new();
        let mut folders = vec![self.data.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => folders.push(path),
                    false => found.push(path),
                }
            }
        }
        let name = format!("{}.db", s.project_id.as_str());
        let file = found.iter().find(|path| path.ends_with(&name)).unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(file);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

fn between(older: &str, newer: &str) -> ChangesRequest {
    let side = |name: &str| Named::Reference(name.parse().unwrap());
    ChangesRequest::new(side(older), side(newer))
}

/// `older > newer (step)`, sorted by the newer one.
fn pairs(changes: &Changes) -> Vec<String> {
    let renames = &changes.renames.as_ref().expect("asked for").items;
    let pair = |r: &cie_core::Rename| {
        let step = r.relationship.attrs["step"].as_str().unwrap();
        let count = match r.relationship.attrs.get("items") {
            Some(items) => format!(" {items}/{}", r.relationship.attrs["of"]),
            None => String::new(),
        };
        let names = (&r.older.qualified_name, &r.newer.qualified_name);
        format!("{} > {} ({step}{count})", names.0, names.1)
    };
    renames.iter().map(pair).collect()
}

fn marks(changes: &Changes) -> Vec<(&str, &[Mark])> {
    fn one(change: &EntityChange) -> (&str, &[Mark]) {
        (&change.entity.qualified_name, &change.marks)
    }
    let all = &changes.entities.as_ref().expect("asked for").items;
    all.iter().map(one).collect()
}

#[tokio::test]
async fn every_mark_and_no_mark_for_shifted_lines() -> Test {
    let setup = Setup::new();
    let older = [
        (
            "src/lib.rs",
            "pub mod a;\npub const N: u8 = 1;\npub fn same() {}\npub fn body() { same(); }\n\
             pub fn header(\n    one: u8,\n    two: u8,\n) {}\npub fn gone() { 7; }\n\
             pub struct S { pub a: u8 }\n",
        ),
        ("src/a.rs", "pub fn inner() { 1; }\n"),
        (
            "README.md",
            "# Demo\n\nText.\n\n## Use\n\nSee `demo::same`.\n",
        ),
    ];
    let newer = [
        (
            "src/lib.rs",
            "pub mod a;\n// More.\n\npub const N: u8 = 2;\npub fn same() { /* nothing */ }\n\
             pub fn body() { same(); same(); }\npub fn header(\n    one: u8,\n    two: u16,\n) {}\n\
             pub fn new() { 8; }\npub struct S { pub a: u16 }\n",
        ),
        ("src/a/mod.rs", "pub fn inner() { 1; }\n"),
        ("README.md", "# Demo\n\nText.\n\n## Use\n\nSee nothing.\n"),
    ];
    let changes = setup.compare(&older, &newer).await;
    use Mark::{Added, Body, Moved, Removed, Signature};
    let expected: [(&str, &[Mark]); 7] = [
        ("README.md#Demo > Use", &[Body]),
        ("demo::S", &[Body]),
        ("demo::a::inner", &[Moved]),
        ("demo::body", &[Body]),
        ("demo::gone", &[Removed]),
        ("demo::header", &[Signature]),
        ("demo::new", &[Added]),
    ];
    let found = marks(&changes);
    let names: Vec<_> = found.iter().map(|(name, _)| *name).collect();
    assert_eq!(found[1..], expected[1..], "{names:?}");
    assert!(found[0].0.starts_with("README.md#"));
    assert_eq!(found[0].1, [Body]);
    assert_eq!(pairs(&changes), Vec::<String>::new());
    let files = &changes.files.as_ref().unwrap().items;
    let paths: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        paths,
        ["README.md", "src/a.rs", "src/a/mod.rs", "src/lib.rs"]
    );
    // Without a change it can be recognised.
    let hash = |state: &Option<cie_core::FileState>| state.as_ref().map(|s| s.content_hash.clone());
    assert_eq!(hash(&files[1].older), hash(&files[2].newer));
    // The link of the document is gone.
    let relationships = &changes.relationships.as_ref().unwrap().items;
    let gone = relationships.iter().filter(|r| r.newer.is_none());
    let gone: Vec<_> = gone
        .map(|r| (r.kind.as_str(), r.target.qualified_name.as_str()))
        .collect();
    assert_eq!(
        gone,
        [("CONTAINS", "demo::gone"), ("DOCUMENTS", "demo::same")]
    );

    // The same revision twice: empty, and it says so.
    let same = setup.ask(&between("git:a", "git:a")).await?;
    assert!(same.same_revision && !changes.same_revision);
    assert_eq!(marks(&same), []);
    setup.check().await;
    Ok(())
}

/// One of the two files goes on saying what the other one no longer says.
#[tokio::test]
async fn a_relationship_that_two_files_show_is_not_gone_with_one() {
    let library = ("src/lib.rs", "pub mod one;\nuse crate::one::a;\n");
    let one = ("src/one.rs", "pub fn a() {}\n");
    let main = "mod one;\nuse crate::one::a;\nfn main() {}\n";
    let older = [library, one, ("src/main.rs", main)];
    let newer = [library, one, ("src/main.rs", "fn main() {}\n")];
    let setup = Setup::new();
    let changes = setup.compare(&older, &newer).await;
    let twice = setup.commit("a", &older).await;
    let found = common::file::Everything::of(&setup.store, &setup.scope, &twice).await;
    let shown = found.facts.relationships.iter();
    let shown: Vec<_> = shown.filter(|r| r.evidence.len() == 2).collect();
    assert!(!shown.is_empty(), "the case is not what it should be");
    let gone = changes.relationships.unwrap().items;
    assert!(
        shown.iter().all(|r| gone.iter().all(|c| c.id != r.id)),
        "{gone:#?}"
    );
}

const SHAPES: &str = "\
pub struct Circle { pub r: u8 }
impl Circle {
    pub fn new() -> Self { Self::default() }
    pub fn area(&self) -> u8 { self.r }
}
pub struct Square { pub a: u8 }
impl Square {
    pub fn new() -> Self { Self::default() }
}
pub fn round(a: u8) -> u8 {
    let rest = a % 10;
    if rest < 5 { a - rest } else { a - rest + 10 }
}
";

#[tokio::test]
async fn the_example_of_the_design() -> Test {
    let setup = Setup::new();
    let geometry = SHAPES
        .replace("{ self.r }", "{ self.r * self.r * 3 }")
        .replace("round", "round_mm");
    let changes = setup
        .compare(
            &[
                ("src/lib.rs", "pub mod shapes;\n"),
                ("src/shapes.rs", SHAPES),
            ],
            &[
                ("src/lib.rs", "pub mod geometry;\n"),
                ("src/geometry.rs", &geometry),
            ],
        )
        .await;
    let expected = [
        "demo::shapes > demo::geometry (same_contents 2/3)",
        "demo::shapes::Circle > demo::geometry::Circle (same_code)",
        "demo::shapes::Circle::area > demo::geometry::Circle::area (same_surroundings)",
        "demo::shapes::Circle::new > demo::geometry::Circle::new (same_surroundings)",
        "demo::shapes::Square > demo::geometry::Square (same_code)",
        "demo::shapes::Square::new > demo::geometry::Square::new (same_surroundings)",
        "demo::shapes::round > demo::geometry::round_mm (same_surroundings)",
    ];
    assert_eq!(pairs(&changes), expected);
    // Each stands in place of "removed" and "added".
    assert_eq!(marks(&changes), []);
    let rename = &changes.renames.as_ref().unwrap().items[0];
    let (kind, evidence) = (&rename.relationship.kind, &rename.evidence);
    assert_eq!(kind.as_str(), "SUPERSEDES");
    assert_eq!(rename.relationship.source, rename.newer.key);
    assert_eq!(evidence.static_grade, Some(EvidenceGrade::Inferred));
    assert_eq!(evidence.producer.to_string(), "cie-renames@2");
    assert_eq!(evidence.revision, changes.newer.revision);
    assert_eq!(evidence.id, evidence.derived_id());

    // Nobody asked for guesses.
    let sure = setup.ask(&between("git:a", "git:b")).await?;
    assert_eq!(sure.renames, None);
    let marks = marks(&sure);
    assert_eq!(marks.len(), 14);
    assert!(marks.iter().all(|(_, marks)| marks.len() == 1));
    Ok(())
}

#[tokio::test]
async fn pairs_that_are_and_are_not_renames() {
    let two = "pub mod a;\npub mod b;\n";
    let nothing: &[&str] = &[];
    let long = "pub fn f() { 1; }\n";
    let cases: [(&str, Tree, Tree, &[&str]); 9] = [
        (
            "a renamed function",
            &[("src/lib.rs", "pub fn old() { 5; }\n")],
            &[("src/lib.rs", "pub fn new() { 5; }\n")],
            &["demo::old > demo::new (same_surroundings)"],
        ),
        (
            "renamed and edited",
            &[("src/lib.rs", "pub fn old() { 5; }\n")],
            &[("src/lib.rs", "pub fn new() { 6; }\n")],
            nothing,
        ),
        (
            "two equal candidates",
            &[("src/lib.rs", "pub fn x() { 5; }\npub fn y() { 5; }\n")],
            &[("src/lib.rs", "pub fn p() { 5; }\npub fn q() { 5; }\n")],
            nothing,
        ),
        (
            "moved to another module",
            &[("src/lib.rs", two), ("src/a.rs", long), ("src/b.rs", "")],
            &[("src/lib.rs", two), ("src/a.rs", ""), ("src/b.rs", long)],
            &["demo::a::f > demo::b::f (same_code)"],
        ),
        (
            "unrelated modules of one name",
            &[
                ("src/lib.rs", two),
                ("src/a.rs", "pub mod util {\n    pub fn one() { 1; }\n}\n"),
                ("src/b.rs", ""),
            ],
            &[
                ("src/lib.rs", two),
                ("src/a.rs", ""),
                ("src/b.rs", "pub mod util {\n    pub fn two() { 2; }\n}\n"),
            ],
            nothing,
        ),
        (
            // The name is in use again, for what is left.
            "a module whose name goes on",
            &[
                ("src/lib.rs", "pub mod a;\n"),
                (
                    "src/a.rs",
                    "pub fn w() { 1; }\npub fn x() { 2; }\npub fn y() { 3; }\npub fn z() { 4; }\n",
                ),
            ],
            &[
                ("src/lib.rs", "pub mod a;\n"),
                ("src/a.rs", "pub mod deep;\npub fn z() { 4; }\n"),
                (
                    "src/a/deep.rs",
                    "pub fn w() { 1; }\npub fn x() { 2; }\npub fn y() { 30; }\n",
                ),
            ],
            // Half of a module is not more than half.
            &[
                "demo::a::w > demo::a::deep::w (same_code)",
                "demo::a::x > demo::a::deep::x (same_code)",
            ],
        ),
        (
            "more than half of a module",
            &[
                ("src/lib.rs", "pub mod a;\n"),
                (
                    "src/a.rs",
                    "pub fn w() { 1; }\npub fn x() { 2; }\npub fn y() { 3; }\npub fn z() { 4; }\n",
                ),
            ],
            &[
                ("src/lib.rs", "pub mod a;\n"),
                ("src/a.rs", "pub mod deep;\npub fn z() { 4; }\n"),
                (
                    "src/a/deep.rs",
                    "pub fn w() { 1; }\npub fn x() { 2; }\npub fn y() { 3; }\n",
                ),
            ],
            &[
                "demo::a > demo::a::deep (same_contents 3/4)",
                "demo::a::w > demo::a::deep::w (same_code)",
                "demo::a::x > demo::a::deep::x (same_code)",
                "demo::a::y > demo::a::deep::y (same_code)",
            ],
        ),
        (
            "two modules into one",
            &[
                ("src/lib.rs", two),
                ("src/a.rs", "pub fn x() { 1; }\n"),
                ("src/b.rs", "pub fn y() { 2; }\n"),
            ],
            &[
                ("src/lib.rs", "pub mod c;\n"),
                ("src/c.rs", "pub fn x() { 1; }\npub fn y() { 2; }\n"),
            ],
            &[
                "demo::a::x > demo::c::x (same_code)",
                "demo::b::y > demo::c::y (same_code)",
            ],
        ),
        (
            "another package name",
            &[("src/lib.rs", "pub fn f() { 1; }\npub fn g(a: u8) {}\n")],
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"other\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", "pub fn f() { 1; }\npub fn g(a: u16) {}\n"),
            ],
            // One of two items is not more than half.
            &["demo::f > other::f (same_code)"],
        ),
    ];
    for (name, older, newer, expected) in cases {
        // Written short above, but long enough to be recognised.
        let more = "; let a = 1; let b = a + 2; let c = b * a; drop((a, b, c)); }";
        let long = [older, newer].map(|side| -> Vec<(&str, String)> {
            let files = side.iter();
            files
                .map(|(path, text)| (*path, text.replace("; }", more)))
                .collect()
        });
        let [older, newer] = long.each_ref().map(|side| -> Vec<(&str, &str)> {
            side.iter()
                .map(|(path, text)| (*path, text.as_str()))
                .collect()
        });
        let changes = Setup::new().compare(&older, &newer).await;
        assert_eq!(pairs(&changes), expected, "{name}");
    }
}

/// Short bodies are the same in many places, so what is around them decides.
#[tokio::test]
async fn a_short_body_alone_is_no_rename() {
    let two = "pub mod a;\npub mod b;\n";
    let nothing: &[&str] = &[];
    let long = "pub fn long(a: u8) -> u8 {\n    let b = a + 1;\n    let c = b * a;\n    \
                if b < c { b } else { c - b }\n}\n";
    let shorts = "pub fn x() -> u8 { 1 }\npub fn y() -> u8 { 2 }\n";
    let with_long = format!("{long}{shorts}");
    let cases: [(&str, Tree, Tree, &[&str]); 7] = [
        (
            // As in syn 3: two types that have nothing to do with each other.
            "the same method of unrelated types",
            &[
                ("src/lib.rs", two),
                (
                    "src/a.rs",
                    "pub enum Old { A }\nimpl Clone for Old {\n    fn clone(&self) -> Self { *self }\n}\n",
                ),
                ("src/b.rs", ""),
            ],
            &[
                ("src/lib.rs", two),
                ("src/a.rs", ""),
                (
                    "src/b.rs",
                    "pub enum New { B, C }\nimpl Clone for New {\n    fn clone(&self) -> Self { *self }\n}\n",
                ),
            ],
            nothing,
        ),
        (
            // As in rand 0.10.
            "another method in the same place",
            &[(
                "src/lib.rs",
                "pub struct S { pub a: u8 }\nimpl S {\n    pub fn any(self) -> Self { self }\n}\n",
            )],
            &[(
                "src/lib.rs",
                "pub struct S { pub a: u8 }\nimpl S {\n    pub fn all(self) -> Self { self }\n}\n",
            )],
            nothing,
        ),
        (
            "another trait",
            &[
                ("src/lib.rs", two),
                (
                    "src/a.rs",
                    "pub struct S;\nimpl Debug for S {\n    fn fmt(&self) -> u8 { self.0 }\n}\n",
                ),
                ("src/b.rs", ""),
            ],
            &[
                ("src/lib.rs", two),
                ("src/a.rs", "pub struct S;\n"),
                (
                    "src/b.rs",
                    "impl Display for S {\n    fn fmt(&self) -> u8 { self.0 }\n}\n",
                ),
            ],
            nothing,
        ),
        (
            "a type that was edited while it moved",
            &[
                ("src/lib.rs", two),
                (
                    "src/a.rs",
                    "pub struct S { pub n: u8 }\nimpl S {\n    pub fn n(&self) -> u8 { self.n }\n}\n",
                ),
                ("src/b.rs", ""),
            ],
            &[
                ("src/lib.rs", two),
                ("src/a.rs", ""),
                (
                    "src/b.rs",
                    "pub struct S { pub n: u8, pub m: u8 }\nimpl S {\n    pub fn n(&self) -> u8 { self.n }\n}\n",
                ),
            ],
            &[
                "demo::a::S > demo::b::S (same_contents 1/1)",
                "demo::a::S::n > demo::b::S::n (same_code)",
            ],
        ),
        (
            "functions that moved alone",
            &[("src/lib.rs", two), ("src/a.rs", shorts), ("src/b.rs", "")],
            &[("src/lib.rs", two), ("src/a.rs", ""), ("src/b.rs", shorts)],
            nothing,
        ),
        (
            "a module that holds nothing else",
            &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", shorts)],
            &[("src/lib.rs", "pub mod c;\n"), ("src/c.rs", shorts)],
            nothing,
        ),
        (
            "a module that is recognised by something longer",
            &[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", &with_long)],
            &[("src/lib.rs", "pub mod c;\n"), ("src/c.rs", &with_long)],
            &[
                "demo::a > demo::c (same_contents 3/3)",
                "demo::a::long > demo::c::long (same_code)",
                "demo::a::x > demo::c::x (same_surroundings)",
                "demo::a::y > demo::c::y (same_surroundings)",
            ],
        ),
    ];
    for (name, older, newer, expected) in cases {
        let changes = Setup::new().compare(older, newer).await;
        assert_eq!(pairs(&changes), expected, "{name}");
    }
}

/// The three labelled renames of walkdir, and the questions q10 and q11 of the benchmark.
#[tokio::test]
async fn the_labelled_renames_of_walkdir() {
    for (question, wanted) in [
        ("q10", vec![("walkdir::tests", "walkdir::tests::old", 56)]),
        (
            "q11",
            vec![
                (
                    "walkdir::os::unix::metadata",
                    "walkdir::os::unix::metadata::common",
                    47,
                ),
                (
                    "walkdir::os::unix::metadata::linux",
                    "walkdir::os::unix::metadata::statx",
                    3,
                ),
            ],
        ),
    ] {
        let changes = rename_case(question).await;
        let all = &changes.renames.as_ref().unwrap().items;
        for (older, newer, functions) in &wanted {
            let is_it = |r: &&cie_core::Rename| {
                r.older.qualified_name == *older && r.newer.qualified_name == *newer
            };
            assert_eq!(all.iter().filter(is_it).count(), 1, "{older}");
            let inside = all.iter().filter(|r| {
                let name = r.older.qualified_name.strip_prefix(older);
                let name = name.filter(|name| name.starts_with("::"));
                let is_function = matches!(r.older.kind, EntityKind::Function | EntityKind::Test);
                is_function && name.is_some_and(|n| r.newer.qualified_name == format!("{newer}{n}"))
            });
            assert_eq!(
                inside.count(),
                *functions,
                "{older}: {:#?}",
                pairs(&changes)
            );
        }
        let modules = moved_modules(&changes);
        assert_eq!(modules.len(), 2 * wanted.len(), "{modules:?}");
        for (older, newer, _) in wanted {
            assert!(modules.contains(&older.into()) && modules.contains(&newer.into()));
        }
    }
}

#[tokio::test]
async fn calls_that_were_not_compared_are_not_removed() -> Test {
    let setup = Setup::new();
    let older = [("src/lib.rs", "pub fn a() {}\npub fn b() { a(); }\n")];
    let newer = [("src/lib.rs", "pub fn a() {}\npub fn b() { 1; }\n")];
    let first = setup.commit("a", &older).await;
    let second = setup.save(&newer).await;
    // Its syntax stage is not finished.
    let named = |id: &RevisionId| Named::Revision(id.clone());
    let request = ChangesRequest::new(named(&first), named(&second));
    let error = setup.ask(&request).await.unwrap_err();
    assert!(
        matches!(&error, ChangesError::NotReady { side, state: StageState::Waiting }
                 if *side == named(&second)),
        "{error}"
    );
    let error = setup.ask(&between("git:a", "workspace:project")).await;
    assert!(matches!(error, Err(ChangesError::NotReady { .. })));
    let error = setup.ask(&between("git:zzz", "git:a")).await.unwrap_err();
    assert_eq!(error.to_string(), "git:zzz is unknown or no longer kept");

    // The run for calls fails.
    *setup.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    setup.settle().await;
    let mut request = between("git:a", "workspace:project");
    request.min_grade = EvidenceGrade::Inferred;
    let changes = setup.ask(&request).await?;
    assert!(!changes.semantic_compared);
    assert_eq!(changes.older.missing_semantic, None);
    let missing = &changes.newer.missing_semantic;
    assert!(matches!(missing, Some(StageState::Failed { .. })));
    let calls = |changes: &Changes| {
        let all = changes.relationships.as_ref().unwrap().items.iter();
        all.filter(|r| r.kind.as_str() == "CALLS").count()
    };
    assert_eq!(calls(&changes), 0);
    setup.index(&second).await;
    let changes = setup.ask(&request).await?;
    assert!(changes.semantic_compared);
    assert_eq!(calls(&changes), 1);
    // The call was a guess.
    request.min_grade = EvidenceGrade::Structural;
    assert_eq!(calls(&setup.ask(&request).await?), 0);
    request.min_grade = EvidenceGrade::Inferred;
    request.runtime = RuntimeMode::Only;
    assert_eq!(calls(&setup.ask(&request).await?), 0);
    Ok(())
}

#[tokio::test]
async fn long_lists_are_cut_and_go_on() -> Test {
    let setup = Setup::new();
    let code = |from: usize| -> String {
        let one = |n| format!("pub fn f{n:02}() {{ {n}; }}\n");
        (from..from + 25).map(one).collect()
    };
    setup.commit("a", &[("src/lib.rs", &code(0))]).await;
    let last = setup.commit("b", &[("src/lib.rs", &code(20))]).await;
    let mut request = between("git:a", "git:b");
    let all = setup.ask(&request).await?.entities.unwrap();
    assert_eq!((all.items.len(), all.total, &all.next), (40, 40, &None));

    request.max_entries = 15;
    let mut found = Vec::new();
    let mut answer = setup.ask(&request).await?;
    assert!(answer.files.is_some());
    let cursor = answer.entities.as_ref().unwrap().next.clone();
    loop {
        let part = answer.entities.unwrap();
        assert_eq!(part.total, 40);
        found.extend(part.items);
        let Some(next) = part.next else { break };
        request.resume = Some(next);
        answer = setup.ask(&request).await?;
        assert_eq!((&answer.files, &answer.relationships), (&None, &None));
        assert!(answer.late.is_empty());
    }
    assert_eq!(found, all.items);
    // It belongs to this question, and to these results.
    request.resume = cursor;
    let mut other = request.clone();
    other.min_grade = EvidenceGrade::Verified;
    assert!(matches!(
        setup.ask(&other).await,
        Err(ChangesError::Replaced)
    ));
    let settings = SyncStore::settings(&setup.store, &setup.scope).await?;
    setup.store.force_run(&setup.scope, settings.number).await?;
    setup.index(&last).await;
    assert!(matches!(
        setup.ask(&request).await,
        Err(ChangesError::Replaced)
    ));

    // No time at all: nothing is given by halves.
    let mut request = between("git:a", "git:b");
    request.timeout = Duration::ZERO;
    request.min_grade = EvidenceGrade::Inferred;
    let late = setup.ask(&request).await?;
    use ChangeList::{Entities, Files, Relationships, Renames};
    assert_eq!(late.late, [Files, Entities, Relationships, Renames]);
    assert_eq!(
        (late.files, late.entities, late.renames),
        (None, None, None)
    );
    Ok(())
}

/// Stage, before, after and the names of the entities.
type Short = (Stage, Option<RevisionId>, Option<RevisionId>, Vec<String>);

fn short(events: &[StageEvent], reference: &RevisionRef) -> Vec<Short> {
    let own = events.iter().filter(|event| event.reference == *reference);
    let names = |event: &StageEvent| {
        let all = event.entities.iter().flatten();
        all.map(|e| e.entity.qualified_name.clone()).collect()
    };
    own.map(|e| (e.stage, e.before.clone(), e.after.clone(), names(e)))
        .collect()
}

/// Every case in the table of events of ADR 0023.
#[tokio::test]
async fn events_tell_what_answers() -> Test {
    use Stage::{Semantic, Syntax, Vectors};
    let setup = Setup::new();
    let (store, s, at) = (&setup.store, &setup.scope, workspace());
    let (mut seen, mut reader) = (0, Reader::default());
    let some = |id: &RevisionId| Some(id.clone());
    let one = [("src/lib.rs", "pub fn a() {}\npub fn b() { a(); }\n")];

    // First index. Accepting says nothing.
    let r1 = setup.save(&one).await;
    assert_eq!(setup.events(&mut seen).await, []);
    setup.settle().await;
    let events = setup.events(&mut seen).await;
    let found = short(&events, &at);
    let stages: Vec<_> = found
        .iter()
        .map(|e| (e.0, e.1.clone(), e.2.clone()))
        .collect();
    assert_eq!(stages.len(), 3);
    for stage in [Syntax, Semantic, Vectors] {
        assert!(stages.contains(&(stage, None, some(&r1))));
    }
    let syntax = events.iter().find(|e| e.stage == Syntax).unwrap();
    assert_eq!(
        (syntax.files, syntax.count),
        (Some(2), syntax.entities.as_ref().unwrap().len() as u64)
    );

    // A changed function.
    let two = [("src/lib.rs", "pub fn a() { 2; }\npub fn b() { a(); }\n")];
    let r2 = setup.save(&two).await;
    assert_eq!(setup.events(&mut seen).await, []);
    setup.settle().await;
    let found = short(&setup.events(&mut seen).await, &at);
    let names = |all: &[&str]| all.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    assert_eq!(found.len(), 3);
    assert_eq!(
        found[0],
        (Syntax, some(&r1), some(&r2), names(&["demo::a"]))
    );
    assert!(found.contains(&(Semantic, some(&r1), some(&r2), vec![])));
    assert!(found.contains(&(Vectors, some(&r1), some(&r2), vec![])));
    reader.follow(store, s, "after two").await;

    // Only a document: calls hold for the new revision too.
    let three = [two[0], ("NOTES.txt", "x"), ("README.md", "# New\n")];
    let r3 = setup.save(&three).await;
    setup.settle().await;
    let found = short(&setup.events(&mut seen).await, &at);
    assert!(found.contains(&(Semantic, some(&r2), some(&r3), vec![])));

    // Undo: at once.
    assert_eq!(setup.save(&two).await, r2);
    let found = short(&setup.events(&mut seen).await, &at);
    let stages: Vec<_> = found
        .iter()
        .map(|e| (e.0, e.1.clone(), e.2.clone()))
        .collect();
    let expected = [Syntax, Semantic, Vectors].map(|stage| (stage, some(&r3), some(&r2)));
    assert_eq!(stages, expected);
    reader.follow(store, s, "after an undo").await;

    // A constant belongs to no entity, but the event counts the file.
    let text = "pub const C: u8 = 1;\npub fn a() { 2; }\npub fn b() { a(); }\n";
    setup.save(&[("src/lib.rs", text)]).await;
    setup.settle().await;
    let events = setup.events(&mut seen).await;
    let syntax = events.iter().find(|e| e.stage == Syntax).unwrap();
    assert_eq!((syntax.files, syntax.count), (Some(1), 0));

    // A late result for calls, after the workspace went back.
    setup.save(&two).await;
    setup.events(&mut seen).await;
    let late = [("src/lib.rs", "pub fn late() {}\n")];
    let r4 = setup.save(&late).await;
    setup.save(&two).await;
    setup.index(&r4).await;
    assert_eq!(setup.events(&mut seen).await, [], "r2 goes on answering");

    // A forced run that finds the same.
    let settings = SyncStore::settings(store, s).await?;
    store.force_run(s, settings.number).await?;
    setup.settle().await;
    assert_eq!(setup.events(&mut seen).await, []);

    // A new base brings what the commit has.
    let commit = setup.commit("c", &one).await;
    assert_eq!(commit, r1);
    let own = setup.events(&mut seen).await;
    assert_eq!(short(&own, &git("c")).len(), 3);
    assert_eq!(short(&own, &at), []);
    store.open_workspace(s, &at, &git("c")).await?;
    let found = short(&setup.events(&mut seen).await, &at);
    assert_eq!(found.len(), 3);
    assert_eq!(
        found[0],
        (Syntax, some(&r2), some(&r1), names(&["demo::a"]))
    );

    // A withdrawn permission, and its return.
    let settings = SyncStore::settings(store, s).await?;
    let all = settings.permissions.all().iter();
    let fewer = all.filter(|one| one.producer() != "rust-analyzer").cloned();
    let fewer = Permissions::new(fewer.collect::<Vec<_>>())?;
    let settings = store.set_permissions(s, settings.number, fewer).await?;
    let found = setup.events(&mut seen).await;
    assert_eq!(found.len(), 2, "the workspace and the commit");
    assert!(
        found
            .iter()
            .all(|e| e.stage == Semantic && e.after.is_none())
    );
    store
        .set_permissions(s, settings.number, Permissions::standard())
        .await?;
    let found = setup.events(&mut seen).await;
    assert!(
        found
            .iter()
            .all(|e| e.stage == Semantic && e.before.is_none())
    );
    reader.follow(store, s, "after permissions").await;

    // Another model.
    let other = OtherModel;
    store.enable_model(s, &other).await?;
    store.activate_model(s, &other.space()).await?;
    let found = setup.events(&mut seen).await;
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .all(|e| e.stage == Vectors && e.after.is_none())
    );
    let indexer = Indexer {
        store,
        provider: setup.provider.as_ref(),
        embedder: Some(&other),
    };
    let report = indexer.index(s, &r1).await?;
    assert!(matches!(report.vectors, EmbeddingOutcome::Complete { .. }));
    assert_eq!(setup.events(&mut seen).await.len(), 2);
    store.activate_model(s, &HashingEmbedding.space()).await?;
    let found = setup.events(&mut seen).await;
    let same = |e: &StageEvent| e.stage == Vectors && e.before == some(&r1) && e.after == some(&r1);
    assert!(found.len() == 2 && found.iter().all(same), "{found:?}");

    // Closed.
    store.close_workspace(s, &at).await?;
    let found = short(&setup.events(&mut seen).await, &at);
    assert_eq!(found.len(), 3);
    assert!(found.iter().all(|e| e.1 == some(&r1) && e.2.is_none()));
    reader.follow(store, s, "after closing").await;
    setup.check().await;
    Ok(())
}

/// Stages that finish at an unusual time, and a repeated run with another outcome.
#[tokio::test]
async fn events_of_late_and_repeated_results() -> Test {
    use Stage::{Semantic, Syntax, Vectors};
    let setup = Setup::new();
    let (store, s, at) = (&setup.store, &setup.scope, workspace());
    let mut seen = 0;
    let code = |more: &str| format!("pub fn a() {{}}\npub fn b() {{ a(); }}\n{more}");
    let r1 = setup.save(&[("src/lib.rs", &code(""))]).await;
    setup.settle().await;
    setup.events(&mut seen).await;
    let some = |id: &RevisionId| Some(id.clone());

    // Calls fail for r2 and r3, so r1 goes on answering for them.
    let mut later = Vec::new();
    for more in ["pub fn c() { a(); }\n", "pub fn d() { a(); }\n"] {
        *setup.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
        let id = setup.save(&[("src/lib.rs", &code(more))]).await;
        setup.settle().await;
        let found = short(&setup.events(&mut seen).await, &at);
        assert!(found.iter().all(|e| e.0 != Semantic && e.2 == some(&id)));
        assert_eq!(found.len(), 2);
        later.push(id);
    }
    let [r2, r3] = &later[..] else { unreachable!() };
    // The late result for r2: the workspace is at r3.
    setup.index(r2).await;
    let found = short(&setup.events(&mut seen).await, &at);
    let names = ["demo::a", "demo::c"].map(str::to_owned).to_vec();
    assert_eq!(found, [(Semantic, some(&r1), some(r2), names)]);

    // Back to r1: calls had answered from r2, the others from r3.
    assert_eq!(setup.save(&[("src/lib.rs", &code(""))]).await, r1);
    let found = short(&setup.events(&mut seen).await, &at);
    let stages: Vec<_> = found.iter().map(|e| (e.0, e.1.clone())).collect();
    let expected = [
        (Syntax, some(r3)),
        (Semantic, some(r2)),
        (Vectors, some(r3)),
    ];
    assert_eq!(stages, expected);

    // A stage that had answered from r1 all the time has no event.
    *setup.provider.during.lock().unwrap() = Some(Box::new(|_| panic!("on purpose")));
    setup
        .save(&[("src/lib.rs", &code("pub fn e() {}\n"))])
        .await;
    setup.settle().await;
    setup.events(&mut seen).await;
    setup.save(&[("src/lib.rs", &code(""))]).await;
    let found = short(&setup.events(&mut seen).await, &at);
    assert_eq!(
        found.iter().map(|e| e.0).collect::<Vec<_>>(),
        [Syntax, Vectors]
    );

    // The same revision without its call.
    let facts = common::file::Facts {
        syntax: store.snapshot(s, &r1).await?.unwrap().facts().await?,
        only_semantic: true,
        ..Default::default()
    };
    common::file::publish(store, s, &r1, facts).await?;
    let events = setup.events(&mut seen).await;
    let names = ["demo::a", "demo::b"].map(str::to_owned).to_vec();
    assert_eq!(
        short(&events, &at),
        [(Semantic, some(&r1), some(&r1), names)]
    );
    let marks = events[0].entities.as_ref().unwrap();
    assert!(marks.iter().all(|e| e.marks == [Mark::Relationships]));
    setup.check().await;
    Ok(())
}

struct OtherModel;

#[async_trait::async_trait]
impl EmbeddingProvider for OtherModel {
    fn model(&self) -> &str {
        "other"
    }

    fn dimension(&self) -> usize {
        HashingEmbedding.dimension()
    }

    fn space(&self) -> SpaceId {
        SpaceId("other".into())
    }

    async fn embed_documents(&self, texts: &[&str]) -> cie_indexing::Result<Vec<Embedding>> {
        HashingEmbedding.embed_documents(texts).await
    }

    async fn embed_query(&self, text: &str) -> cie_indexing::Result<Embedding> {
        HashingEmbedding.embed_query(text).await
    }
}

#[tokio::test]
async fn a_reader_notices_that_history_is_gone() -> Test {
    let setup = Setup::new();
    let (store, s) = (&setup.store, &setup.scope);
    setup.save(&[("src/lib.rs", "pub fn a() {}\n")]).await;
    setup.settle().await;
    setup.save(&[("src/lib.rs", "pub fn b() {}\n")]).await;
    setup.settle().await;
    let at = store.event_position(s).await?;
    assert_eq!((at.number, at.answers.len()), (6, 3));
    let after = async |generation: &str, number| {
        let events = store
            .events_after(s, generation, number, 100)
            .await
            .unwrap();
        match events {
            EventHistory::Events(events) => Some(events.len()),
            EventHistory::NotAvailable => None,
        }
    };
    assert_eq!(after(&at.generation, 6).await, Some(0));
    assert_eq!(after(&at.generation, 4).await, Some(2));
    assert_eq!(after(&at.generation, 7).await, None);
    assert_eq!(after("other", 6).await, None);

    // The oldest are gone, or all of them. Numbers are not used again.
    setup.sql("DELETE FROM event WHERE number <= 2").await;
    assert_eq!(after(&at.generation, 1).await, None);
    assert_eq!(after(&at.generation, 2).await, Some(4));
    setup.sql("DELETE FROM event").await;
    assert_eq!(after(&at.generation, 5).await, None);
    assert_eq!(after(&at.generation, 6).await, Some(0));
    setup.save(&[("src/lib.rs", "pub fn c() {}\n")]).await;
    setup.settle().await;
    assert_eq!(after(&at.generation, 6).await, Some(3));
    setup.check().await;

    // Another CIE takes over: its results are others, so events begin anew, also for a reader
    // who had read everything.
    setup
        .sql("UPDATE project SET numbers = '[\"1\",\"1\",\"1\"]'")
        .await;
    setup.settle().await;
    assert_eq!(after(&at.generation, 9).await, None);
    let now = store.event_position(s).await?;
    assert_ne!(now.generation, at.generation);
    assert_eq!((now.number, now.answers.len()), (0, 3));
    setup.check().await;
    Ok(())
}

#[tokio::test]
async fn an_event_can_be_too_long_to_list() -> Test {
    let setup = Setup::new();
    let one = |n| format!("pub fn f{n}() {{}}\n");
    let code: BTreeMap<String, String> = (0..8)
        .map(|file| {
            let code = (0..1_300).map(|n| one(file * 10_000 + n)).collect();
            (format!("src/m{file}.rs"), code)
        })
        .collect();
    let library: String = (0..8).map(|n| format!("pub mod m{n};\n")).collect();
    let mut files: Vec<(&str, &str)> = vec![("src/lib.rs", &library)];
    files.extend(code.iter().map(|(p, t)| (p.as_str(), t.as_str())));
    setup.save(&files).await;
    setup.settle().await;
    let events = setup.events(&mut 0).await;
    let syntax = events.iter().find(|e| e.stage == Stage::Syntax).unwrap();
    assert!(syntax.count > 10_400);
    assert_eq!(syntax.entities, None);
    Ok(())
}
