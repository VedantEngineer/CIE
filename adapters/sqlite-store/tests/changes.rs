//! Changes from an editor: what is accepted, and what is refused so that nobody's work is lost
//! (ADR 0021, section 7).

use cie_core::{ProjectId, RevisionId, RevisionRef, TenantId, TenantScope};
use cie_ingestion::{
    Accepted, ChangeSet, IngestRules, IngestionError, LocalFilesystemConnector, RevisionStore,
    SourceConnector, SourceKind, SourceRef, WorkspaceChange, accept_change, accept_state,
    read_folder,
};
use cie_sqlite_store::SqliteStore;
use std::sync::Mutex;

type Test = Result<(), Box<dyn std::error::Error>>;

fn workspace(id: &str) -> RevisionRef {
    RevisionRef::Workspace { id: id.into() }
}

struct Bench {
    _data: tempfile::TempDir,
    tree: tempfile::TempDir,
    store: SqliteStore,
    scope: TenantScope,
    rules: IngestRules,
}

impl Bench {
    fn new(files: &[(&str, &str)]) -> Self {
        let data = tempfile::tempdir().unwrap();
        let hash = |name: &str| blake3::hash(name.as_bytes());
        let bench = Self {
            store: SqliteStore::new(data.path()),
            _data: data,
            tree: tempfile::tempdir().unwrap(),
            scope: TenantScope::new(
                TenantId::from_hash(hash("t")),
                ProjectId::from_hash(hash("p")),
            ),
            rules: IngestRules::default(),
        };
        for (path, text) in files {
            bench.write(path, text);
        }
        bench
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.tree.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn source(&self, id: &str) -> SourceRef {
        SourceRef::LocalFilesystem {
            name: "repository".into(),
            root: self.tree.path().to_path_buf(),
            workspace_id: id.into(),
        }
    }

    async fn read(&self, id: &str) -> cie_ingestion::Result<Accepted> {
        let connector = LocalFilesystemConnector::new(self.rules.clone());
        let (source, at) = (self.source(id), workspace(id));
        read_folder(
            &self.store,
            &connector,
            &self.scope,
            &source,
            &at,
            &self.rules,
        )
        .await
    }

    async fn send(
        &self,
        follows: &RevisionId,
        saved: bool,
        changed: &[(&str, &str)],
        removed: &[&str],
    ) -> cie_ingestion::Result<Accepted> {
        let bytes = |text: &str| text.as_bytes().to_vec();
        let changed = changed.iter();
        let change = WorkspaceChange {
            workspace: workspace("editor"),
            follows: follows.clone(),
            saved,
            changed: changed.map(|(p, t)| ((*p).to_owned(), bytes(t))).collect(),
            removed: removed.iter().map(|path| (*path).to_owned()).collect(),
        };
        accept_change(&self.store, &self.scope, &change, &self.rules).await
    }

    /// `path=content` of each file, then `path!reason` of each that was skipped.
    async fn listed(&self, revision: &RevisionId) -> Vec<String> {
        let files = RevisionStore::files(&self.store, &self.scope, revision).await;
        let files = files.unwrap().unwrap();
        let mut out = Vec::new();
        for file in files.files() {
            let bytes = self.store.content(&self.scope, &file.content_hash).await;
            let text = String::from_utf8(bytes.unwrap()).unwrap();
            out.push(format!("{}={text}", file.path));
        }
        let skipped = files.skipped().iter();
        out.extend(skipped.map(|file| format!("{}!{}", file.path, file.reason.as_str())));
        out
    }

    async fn saved_marks(&self) -> Vec<bool> {
        let moves = self.store.moves(&self.scope, &workspace("editor")).await;
        moves.unwrap().iter().map(|one| one.saved).collect()
    }
}

fn moved_on(result: cie_ingestion::Result<Accepted>) -> Option<RevisionId> {
    match result {
        Err(IngestionError::MovedOn { current }) => current,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn a_change_set_gives_the_same_revision_as_reading_everything() -> Test {
    let bench = Bench::new(&[("a.rs", "1"), ("b.rs", "2"), ("c.rs", "3")]);
    let first = bench.read("editor").await?.revision_id;
    let changed = [("a.rs", "new"), ("src/d.rs", "4")];
    let sent = bench.send(&first, false, &changed, &["b.rs"]).await?;
    assert!(sent.created && sent.moved);
    let wanted = ["a.rs=new", "c.rs=3", "src/d.rs=4"];
    assert_eq!(bench.listed(&sent.revision_id).await, wanted);

    for (path, text) in changed {
        bench.write(path, text);
    }
    std::fs::remove_file(bench.tree.path().join("b.rs"))?;
    let read = bench.read("editor").await?;
    assert_eq!(read.revision_id, sent.revision_id);
    // The same files, but now they are saved, and that is noted.
    assert!(!read.created && read.moved);
    assert_eq!(bench.saved_marks().await, [true, false, true]);
    assert!(bench.store.check(&bench.scope).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lost_reply_and_a_second_sender() -> Test {
    let bench = Bench::new(&[("a.rs", "1"), ("b.rs", "2")]);
    let first = bench.read("editor").await?.revision_id;
    let second = bench.send(&first, false, &[("a.rs", "x")], &[]).await?;
    // The reply got lost, so the editor sends the same again.
    let again = bench.send(&first, false, &[("a.rs", "x")], &[]).await?;
    assert_eq!(again.revision_id, second.revision_id);
    assert!(!again.created && !again.moved);
    // The same content is now saved. The mark must not get lost.
    let saved = bench.send(&first, true, &[("a.rs", "x")], &[]).await?;
    assert!(!saved.created && saved.moved);
    let once_more = bench.send(&first, false, &[("a.rs", "x")], &[]).await?;
    assert!(!once_more.moved, "what is saved stays saved");
    assert_eq!(bench.saved_marks().await, [true, false, true]);

    // Another sender does not know of this change.
    let other = bench.send(&first, true, &[("b.rs", "y")], &[]).await;
    assert_eq!(moved_on(other), Some(second.revision_id.clone()));
    let wanted = ["a.rs=x", "b.rs=2"];
    assert_eq!(bench.listed(&second.revision_id).await, wanted);
    let sent = bench.send(&second.revision_id, true, &[("b.rs", "y")], &[]);
    assert_eq!(
        bench.listed(&sent.await?.revision_id).await,
        ["a.rs=x", "b.rs=y"]
    );

    let unknown = RevisionId::from_raw("0".repeat(64));
    assert!(moved_on(bench.send(&unknown, true, &[], &[]).await).is_some());
    Ok(())
}

#[tokio::test]
async fn what_the_rules_skip_leaves_the_revision() -> Test {
    let mut bench = Bench::new(&[("a.rs", "1"), ("b.rs", "2")]);
    bench.rules.max_file_bytes = 10;
    let first = bench.read("editor").await?.revision_id;
    let changed = [
        ("a.rs", "far more than ten"),
        (".env", "KEY=1"),
        ("target/x", "1"),
    ];
    let second = bench.send(&first, true, &changed, &[]).await?.revision_id;
    let wanted = ["b.rs=2", ".env!secret_path", "a.rs!too_large"];
    assert_eq!(bench.listed(&second).await, wanted);
    let hash = cie_ingestion::content_hash(b"KEY=1");
    assert!(bench.store.content(&bench.scope, &hash).await.is_err());

    let third = bench
        .send(&second, true, &[("a.rs", "short")], &[".env"])
        .await?;
    assert_eq!(
        bench.listed(&third.revision_id).await,
        ["a.rs=short", "b.rs=2"]
    );

    // With other rules, the files that were not sent might be treated otherwise too.
    bench.rules.max_file_bytes = 20;
    let refused = bench
        .send(&third.revision_id, true, &[("b.rs", "3")], &[])
        .await;
    assert!(matches!(refused, Err(IngestionError::OtherRules)));
    let read = bench.read("editor").await?;
    assert!(read.moved);
    bench
        .send(&read.revision_id, true, &[("b.rs", "3")], &[])
        .await?;
    Ok(())
}

#[tokio::test]
async fn wrong_paths_are_refused_and_change_nothing() -> Test {
    let bench = Bench::new(&[("a.rs", "1")]);
    let first = bench.read("editor").await?.revision_id;
    for path in ["../a.rs", "/a.rs", "", "./a.rs", "x//a.rs", "x\\a.rs"] {
        let sent = bench.send(&first, true, &[(path, "x")], &[]).await;
        assert!(sent.is_err(), "{path}");
        assert!(bench.send(&first, true, &[], &[path]).await.is_err());
    }
    let twice = bench.send(&first, true, &[("a.rs", "x")], &["a.rs"]).await;
    assert!(twice.is_err());
    assert_eq!(bench.saved_marks().await, [true]);
    Ok(())
}

/// Reads the folder, and lets an editor change the workspace meanwhile.
struct Interrupted<'a> {
    bench: &'a Bench,
    change: Mutex<Option<RevisionId>>,
}

#[async_trait::async_trait]
impl SourceConnector for Interrupted<'_> {
    fn id(&self) -> cie_core::ProducerRef {
        cie_core::ProducerRef::new("interrupted", "1")
    }

    async fn collect(&self, s: &TenantScope, from: &SourceRef) -> cie_ingestion::Result<ChangeSet> {
        let read = LocalFilesystemConnector::default().collect(s, from).await?;
        let follows = self.change.lock().unwrap().take();
        if let Some(follows) = follows {
            let text = [("a.rs", "typed meanwhile")];
            self.bench.send(&follows, false, &text, &[]).await?;
        }
        Ok(read)
    }
}

#[tokio::test]
async fn reading_the_folder_does_not_undo_a_change_made_meanwhile() -> Test {
    let bench = Bench::new(&[("a.rs", "1")]);
    let first = bench.read("editor").await?.revision_id;
    bench.write("a.rs", "2");
    let connector = Interrupted {
        bench: &bench,
        change: Mutex::new(Some(first)),
    };
    let (source, at) = (bench.source("editor"), workspace("editor"));
    let read = || {
        read_folder(
            &bench.store,
            &connector,
            &bench.scope,
            &source,
            &at,
            &bench.rules,
        )
    };
    let current = moved_on(read().await).unwrap();
    assert_eq!(bench.listed(&current).await, ["a.rs=typed meanwhile"]);
    let again = read().await?.revision_id;
    assert_eq!(bench.listed(&again).await, ["a.rs=2"]);
    Ok(())
}

#[tokio::test]
async fn a_workspace_opens_at_its_commit_and_can_be_closed() -> Test {
    let bench = Bench::new(&[("a.rs", "1"), (".env", "KEY=1")]);
    let (store, s, editor) = (&bench.store, &bench.scope, workspace("editor"));
    // As a commit gives it.
    let mut commit = LocalFilesystemConnector::default()
        .collect(s, &bench.source("editor"))
        .await?;
    let git = |sha: &str| RevisionRef::Git { sha: sha.into() };
    (commit.reference, commit.source_kind) = (git("c1"), SourceKind::Git);
    let base = accept_state(store, s, &commit, &bench.rules, true).await?;
    let opened = store.open_workspace(s, &editor, &git("c1")).await?;
    assert_eq!(opened.revision_id, base.revision_id);
    assert!(opened.moved && !store.open_workspace(s, &editor, &git("c1")).await?.moved);
    assert!(store.open_workspace(s, &editor, &git("c2")).await.is_err());
    assert!(
        store
            .open_workspace(s, &git("c1"), &git("c1"))
            .await
            .is_err()
    );

    // Reading the folder finds the same state, so nothing moves.
    assert!(!bench.read("editor").await?.moved);
    let sent = bench
        .send(&base.revision_id, true, &[("a.rs", "2")], &[])
        .await?;
    assert_eq!(
        bench.listed(&sent.revision_id).await,
        ["a.rs=2", ".env!secret_path"]
    );

    // After a commit, the same state is the new base.
    let connector = LocalFilesystemConnector::default();
    bench.write("a.rs", "2");
    let mut commit = connector.collect(s, &bench.source("editor")).await?;
    (commit.reference, commit.source_kind) = (git("c2"), SourceKind::Git);
    accept_state(store, s, &commit, &bench.rules, true).await?;
    assert!(store.open_workspace(s, &editor, &git("c2")).await?.moved);
    let moves = store.moves(s, &editor).await?;
    let bases: Vec<bool> = moves.iter().map(|one| one.is_base).collect();
    assert_eq!(bases, [true, false, true]);

    assert!(store.close_workspace(s, &editor).await?);
    assert!(!store.close_workspace(s, &editor).await?);
    assert_eq!(store.current(s, &editor).await?, None);
    assert!(store.current(s, &git("c1")).await?.is_some());
    assert!(store.close_workspace(s, &git("c1")).await.is_err());
    assert!(store.check(s).await?.is_empty());
    Ok(())
}
