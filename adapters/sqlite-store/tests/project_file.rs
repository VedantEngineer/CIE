//! The project file: what is accepted, what is refused, and that nothing is ever half there.

use cie_core::{ProjectId, RevisionRef, TenantId, TenantScope};
use cie_ingestion::{
    ChangeSet, GitConnector, IngestRules, LocalFilesystemConnector, RevisionStore, SkipReason,
    SourceConnector, SourceRef, accept_state, content_hash,
};
use cie_sqlite_store::{SqliteStore, StoreError};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

type Test = Result<(), Box<dyn std::error::Error>>;

fn scope(tenant: &str, project: &str) -> TenantScope {
    TenantScope::new(
        TenantId::from_hash(blake3::hash(tenant.as_bytes())),
        ProjectId::from_hash(blake3::hash(project.as_bytes())),
    )
}

fn database(folder: &Path, scope: &TenantScope) -> PathBuf {
    let tenant = folder.join(scope.tenant_id.as_str());
    tenant.join(format!("{}.db", scope.project_id.as_str()))
}

fn workspace(id: &str) -> RevisionRef {
    RevisionRef::Workspace { id: id.into() }
}

async fn read(scope: &TenantScope, root: &Path, id: &str, rules: &IngestRules) -> ChangeSet {
    let source = SourceRef::LocalFilesystem {
        name: "repository".into(),
        root: root.to_path_buf(),
        workspace_id: id.into(),
    };
    let connector = LocalFilesystemConnector::new(rules.clone());
    connector.collect(scope, &source).await.unwrap()
}

/// Writes one file and accepts the folder for the workspace `editor`.
async fn save(
    store: &SqliteStore,
    scope: &TenantScope,
    root: &Path,
    text: &str,
) -> cie_ingestion::Result<cie_ingestion::Accepted> {
    std::fs::write(root.join("a.rs"), text)?;
    let rules = IngestRules::default();
    let state = read(scope, root, "editor", &rules).await;
    accept_state(store, scope, &state, &rules, true).await
}

/// A connection beside the store, to damage a file.
async fn direct(path: &Path) -> SqliteConnection {
    let options = SqliteConnectOptions::new().filename(path);
    SqliteConnection::connect_with(&options.foreign_keys(false))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_state_is_stored_once_and_an_undo_returns_to_it() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let store = SqliteStore::new(data.path());
    let a = save(&store, &s, tree.path(), "fn a() {}").await?;
    assert!(a.created && a.moved);
    let again = save(&store, &s, tree.path(), "fn a() {}").await?;
    assert!(
        !again.created && !again.moved,
        "the same state changes nothing"
    );
    let b = save(&store, &s, tree.path(), "fn b() {}").await?;
    let undone = save(&store, &s, tree.path(), "fn a() {}").await?;
    assert!(!undone.created && undone.moved);

    let ids = |moves: Vec<cie_ingestion::ReferenceMove>| -> Vec<_> {
        moves
            .into_iter()
            .map(|m| (m.number, m.revision_id))
            .collect()
    };
    let moves = ids(store.moves(&s, &workspace("editor")).await?);
    let wanted = [(1, &a), (2, &b), (3, &a)].map(|(n, x)| (n, x.revision_id.clone()));
    assert_eq!(moves, wanted);

    // Everything is still there after closing, and another workspace shares the revision.
    store.close().await;
    let store = SqliteStore::new(data.path());
    assert_eq!(ids(store.moves(&s, &workspace("editor")).await?), wanted);
    let rules = IngestRules::default();
    let state = read(&s, tree.path(), "other", &rules).await;
    let other = accept_state(&store, &s, &state, &rules, true).await?;
    assert_eq!(other.revision_id, a.revision_id);
    assert!(!other.created && other.moved);
    assert_eq!(
        store.content(&s, &content_hash(b"fn b() {}")).await?,
        b"fn b() {}"
    );
    assert_eq!(store.check(&s).await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn saved_marks_and_rules_are_kept_with_the_move() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let store = SqliteStore::new(data.path());
    std::fs::write(tree.path().join("a.rs"), "fn a() {}")?;
    let rules = IngestRules::default();
    let state = read(&s, tree.path(), "editor", &rules).await;
    for (saved, moved) in [(false, true), (false, false), (true, true), (false, false)] {
        let accepted = accept_state(&store, &s, &state, &rules, saved).await?;
        assert_eq!(accepted.moved, moved);
    }
    // Other rules that read the same files give the same revision, but are noted.
    let other = IngestRules {
        max_file_bytes: 999,
        ..rules.clone()
    };
    let accepted = accept_state(&store, &s, &state, &other, true).await?;
    assert!(!accepted.created && accepted.moved);
    let moves = store.moves(&s, &workspace("editor")).await?;
    let kept: Vec<_> = moves.iter().map(|m| (m.saved, m.rules.clone())).collect();
    let (old, new) = (rules.fingerprint(), other.fingerprint());
    assert_ne!(old, new);
    assert_eq!(kept, [(false, old.clone()), (true, old), (true, new)]);
    Ok(())
}

#[tokio::test]
async fn labels_and_skipped_files_belong_to_a_revision_but_ignored_files_do_not() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let store = SqliteStore::new(data.path());
    let write = |path: &str, text: &str| {
        let path = tree.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("a.txt", "shared");
    write("b.txt", "shared");
    write("vendor/c.rs", "fn c() {}");
    write(".env", "SECRET=1");
    write("large.txt", &"x".repeat(64));
    let rules = IngestRules {
        max_file_bytes: 32,
        ..IngestRules::default()
    };
    let state = read(&s, tree.path(), "editor", &rules).await;
    let first = accept_state(&store, &s, &state, &rules, true).await?;

    let files = store.files(&s, &first.revision_id).await?.unwrap();
    let paths: Vec<_> = files
        .files()
        .iter()
        .map(|f| (f.path.as_str(), f.vendored))
        .collect();
    assert_eq!(
        paths,
        [("a.txt", false), ("b.txt", false), ("vendor/c.rs", true)]
    );
    let skipped: Vec<_> = files
        .skipped()
        .iter()
        .map(|f| (f.path.as_str(), f.reason))
        .collect();
    let wanted = [
        (".env", SkipReason::SecretPath),
        ("large.txt", SkipReason::TooLarge),
    ];
    assert_eq!(skipped, wanted);
    assert!(store.content(&s, &content_hash(b"SECRET=1")).await.is_err());
    let mut other = direct(&database(data.path(), &s)).await;
    let contents: i64 = sqlx::query_scalar("SELECT count(*) FROM content")
        .fetch_one(&mut other)
        .await?;
    assert_eq!(contents, 2, "the same bytes are stored once");
    other.close().await?;

    write("target/debug/x.rs", "built");
    let state = read(&s, tree.path(), "editor", &rules).await;
    let built = accept_state(&store, &s, &state, &rules, true).await?;
    assert_eq!(
        built.revision_id, first.revision_id,
        "a build changes nothing"
    );

    let other = IngestRules {
        vendored_dirs: Default::default(),
        ..rules
    };
    let state = read(&s, tree.path(), "editor", &other).await;
    let labelled = accept_state(&store, &s, &state, &other, true).await?;
    assert_ne!(
        labelled.revision_id, first.revision_id,
        "another label is another state"
    );
    assert_eq!(store.check(&s).await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_commit_is_read_from_git() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    std::fs::create_dir(tree.path().join("src"))?;
    for file in ["Cargo.toml", "README.md", "src/lib.rs", "src/dent.rs"] {
        std::fs::copy(source.join(file), tree.path().join(file))?;
    }
    let identity = [
        "-c",
        "user.name=cie",
        "-c",
        "user.email=cie@example.invalid",
    ];
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &["commit", "-q", "-m", "seed"],
    ] {
        let mut git = Command::new("git");
        assert!(
            git.args(identity)
                .args(args)
                .current_dir(tree.path())
                .status()?
                .success()
        );
    }
    let source = SourceRef::Git {
        name: "repository".into(),
        path: tree.path().into(),
        rev: "HEAD".into(),
    };
    let commit = GitConnector::default().collect(&s, &source).await?;
    let store = SqliteStore::new(data.path());
    let rules = IngestRules::default();
    let first = accept_state(&store, &s, &commit, &rules, true).await?;
    assert!(!accept_state(&store, &s, &commit, &rules, true).await?.moved);
    let files = store.files(&s, &first.revision_id).await?.unwrap();
    assert_eq!(files.files().len(), 4);
    for file in &commit.files {
        let hash = content_hash(&file.bytes);
        assert_eq!(store.content(&s, &hash).await?, file.bytes, "{}", file.path);
    }
    Ok(())
}

#[tokio::test]
async fn projects_are_kept_apart() -> Test {
    let (data, tree) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let store = SqliteStore::new(data.path());
    let (one, two) = (scope("one", "p"), scope("two", "p"));
    let secret = save(&store, &one, tree.path(), "fn secret() {}").await?;
    save(&store, &two, tree.path(), "fn other() {}").await?;
    assert!(store.files(&two, &secret.revision_id).await?.is_none());
    assert!(
        store
            .content(&two, &content_hash(b"fn secret() {}"))
            .await
            .is_err()
    );

    // A file that is put in the place of another project is refused, not read.
    store.close().await;
    std::fs::copy(database(data.path(), &one), database(data.path(), &two))?;
    let error = store.check(&two).await.unwrap_err();
    assert!(matches!(error, StoreError::OtherProject(_)), "{error}");

    // More projects than may be open at once.
    for name in ["a", "b", "c", "d", "e", "f"] {
        save(&store, &scope("many", name), tree.path(), name).await?;
    }
    for name in ["a", "b", "c", "d", "e", "f"] {
        assert!(store.check(&scope("many", name)).await?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn questions_and_wrong_names_create_nothing() -> Test {
    let data = tempfile::tempdir()?;
    let store = SqliteStore::new(data.path().join("cie"));
    let error = store.check(&scope("t", "p")).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownProject), "{error}");
    let good = "a".repeat(64);
    let bad = [
        "..",
        "",
        "a/b",
        &good.to_uppercase(),
        &format!("{}/", "a".repeat(63)),
    ];
    for bad in bad {
        for (tenant, project) in [(bad, good.as_str()), (&good, bad)] {
            let scope = TenantScope::new(TenantId::from_raw(tenant), ProjectId::from_raw(project));
            assert!(matches!(
                store.check(&scope).await,
                Err(StoreError::InvalidScope)
            ));
            assert!(store.store_contents(&scope, &[b"x"]).await.is_err());
        }
    }
    assert!(!data.path().join("cie").exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_refused_and_files_are_private() -> Test {
    use std::os::unix::fs::PermissionsExt;
    let (data, tree) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (one, two) = (scope("one", "p"), scope("two", "p"));
    let store = SqliteStore::new(data.path());
    save(&store, &one, tree.path(), "fn a() {}").await?;
    let folder = data.path().join(one.tenant_id.as_str());
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&database(data.path(), &one)), 0o600);
    std::os::unix::fs::symlink(&folder, data.path().join(two.tenant_id.as_str()))?;
    assert!(matches!(store.check(&two).await, Err(StoreError::Link(_))));
    Ok(())
}

#[tokio::test]
async fn a_file_of_a_newer_cie_is_left_alone() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let store = SqliteStore::new(data.path());
    save(&store, &s, tree.path(), "fn a() {}").await?;
    let mut other = direct(&database(data.path(), &s)).await;
    sqlx::query("UPDATE project SET version = 999")
        .execute(&mut other)
        .await?;
    // An open store notices it in its next transaction, a new one when it opens the file.
    for store in [store, SqliteStore::new(data.path())] {
        let error = store.check(&s).await.unwrap_err();
        assert!(
            matches!(error, StoreError::OtherVersion { found: 999, .. }),
            "{error}"
        );
        assert!(save(&store, &s, tree.path(), "fn b() {}").await.is_err());
    }
    let moves: i64 = sqlx::query_scalar("SELECT count(*) FROM reference_move")
        .fetch_one(&mut other)
        .await?;
    assert_eq!(moves, 1);
    Ok(())
}

#[tokio::test]
async fn tables_are_updated_only_while_nobody_else_has_the_project_open() -> Test {
    let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
    let first = SqliteStore::new(data.path());
    save(&first, &s, tree.path(), "fn a() {}").await?;
    let mut other = direct(&database(data.path(), &s)).await;
    sqlx::query("UPDATE project SET version = 0")
        .execute(&mut other)
        .await?;
    let second = SqliteStore::new(data.path());
    let error = second.check(&s).await.unwrap_err();
    assert!(matches!(error, StoreError::InUse), "{error}");
    first.close().await;
    other.close().await?;
    assert!(second.check(&s).await?.is_empty());
    assert_eq!(second.moves(&s, &workspace("editor")).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn the_check_names_every_damage() -> Test {
    for (damage, named) in [
        ("UPDATE content SET bytes = x'00'", "has changed"),
        ("DELETE FROM content", "is missing"),
        ("UPDATE artifact SET path = 'z.rs'", "another identifier"),
        ("DELETE FROM artifact", "refer to no file"),
        ("UPDATE manifest SET label = 7", "another file list"),
        ("DELETE FROM manifest", "another file list"),
        (
            "INSERT INTO skipped SELECT revision_no, 'x', 'too_large' FROM revision",
            "another file list",
        ),
        ("DELETE FROM revision", "refers to nothing"),
        ("DELETE FROM repository", "refers to nothing"),
    ] {
        let (data, tree, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("t", "p"));
        let store = SqliteStore::new(data.path());
        save(&store, &s, tree.path(), "fn a() {}").await?;
        assert!(store.check(&s).await?.is_empty());
        let mut other = direct(&database(data.path(), &s)).await;
        sqlx::raw_sql(damage).execute(&mut other).await?;
        let found = store.check(&s).await?;
        assert!(
            found.iter().any(|text| text.contains(named)),
            "{damage}: {found:?}"
        );
        if damage.contains("content") {
            let hash = content_hash(b"fn a() {}");
            assert!(
                store.content(&s, &hash).await.is_err(),
                "never a wrong content"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_is_the_version_that_was_tested() -> Test {
    let mut memory = SqliteConnection::connect("sqlite::memory:").await?;
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&mut memory)
        .await?;
    assert_eq!(
        version, "3.54.1",
        "read the changes of SQLite before accepting another version"
    );
    let loaded = sqlx::query("SELECT load_extension('x')")
        .fetch_one(&mut memory)
        .await;
    assert!(loaded.unwrap_err().to_string().contains("not authorized"));
    Ok(())
}

/// Many programs create one project and hand in changes at the same moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_writers_take_turns() -> Test {
    let (data, s) = (tempfile::tempdir()?, scope("t", "p"));
    let mut tasks = Vec::new();
    for writer in 0..4 {
        // A store of its own has locks and connections of its own, like another program.
        let (store, s) = (SqliteStore::new(data.path()), s.clone());
        tasks.push(tokio::spawn(async move {
            let tree = tempfile::tempdir().unwrap();
            for change in 0..10 {
                let text = format!("fn f{writer}_{change}() {{}}");
                save(&store, &s, tree.path(), &text).await.unwrap();
            }
        }));
    }
    for task in tasks {
        task.await?;
    }
    let store = SqliteStore::new(data.path());
    let numbers: Vec<u64> = store
        .moves(&s, &workspace("editor"))
        .await?
        .iter()
        .map(|m| m.number)
        .collect();
    assert_eq!(numbers, (1..=40).collect::<Vec<u64>>());
    assert!(store.check(&s).await?.is_empty());
    Ok(())
}

const CHILD: &str = "CIE_SQLITE_STORE_CHILD";

/// Not a test of its own: the program that the next test kills.
#[tokio::test]
async fn child_that_writes_until_it_is_killed() -> Test {
    let Some(folder) = std::env::var_os(CHILD) else {
        return Ok(());
    };
    let (store, tree) = (SqliteStore::new(folder), tempfile::tempdir()?);
    for change in 0u64.. {
        for file in 0..20 {
            let text = format!("{file} {change} {}", "x".repeat(20_000));
            std::fs::write(tree.path().join(format!("{file}.txt")), text)?;
        }
        save(&store, &scope("t", "p"), tree.path(), &change.to_string()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_killed_program_leaves_whole_changes_only() -> Test {
    let (data, s) = (tempfile::tempdir()?, scope("t", "p"));
    let mut before = 0;
    for round in 0..40 {
        // On a busy computer, eight rounds can end before the first change is written.
        if round >= 8 && before > 0 {
            break;
        }
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "child_that_writes_until_it_is_killed"])
            .env(CHILD, data.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // The first round can hit the creation of the file.
        tokio::time::sleep(Duration::from_millis(60 + 90 * round)).await;
        child.kill()?;
        child.wait()?;
        let store = SqliteStore::new(data.path());
        match store.check(&s).await {
            Ok(found) => assert_eq!(found, Vec::<String>::new(), "round {round}"),
            Err(StoreError::UnknownProject) if before == 0 => continue,
            Err(error) => return Err(error.into()),
        }
        let moves = store.moves(&s, &workspace("editor")).await?;
        assert!(moves.len() >= before, "an accepted change is never lost");
        before = moves.len();
        store.close().await;
    }
    assert!(before > 0, "the program was always killed too early");
    Ok(())
}
