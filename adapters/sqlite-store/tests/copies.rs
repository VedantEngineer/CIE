//! Copies of a project while others work, and what a restore refuses (plan of Phase 5, test 16).

use cie_core::{ProjectId, RevisionRef, TenantId, TenantScope};
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, RevisionStore, SourceConnector, SourceRef, accept_state,
};
use cie_sqlite_store::{SqliteStore, StoreError};
use cie_sync::{Events, SyncStore};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

type Test = Result<(), Box<dyn std::error::Error>>;

fn scope(name: &str) -> TenantScope {
    TenantScope::new(
        TenantId::from_hash(blake3::hash(b"tenant")),
        ProjectId::from_hash(blake3::hash(name.as_bytes())),
    )
}

fn editor() -> RevisionRef {
    RevisionRef::Workspace {
        id: "editor".into(),
    }
}

fn database(folder: &Path, scope: &TenantScope) -> PathBuf {
    let tenant = folder.join(scope.tenant_id.as_str());
    tenant.join(format!("{}.db", scope.project_id.as_str()))
}

async fn save(store: &SqliteStore, scope: &TenantScope, text: &str) -> Test {
    let tree = tempfile::tempdir()?;
    std::fs::write(tree.path().join("a.rs"), text)?;
    let source = SourceRef::LocalFilesystem {
        name: "repository".into(),
        root: tree.path().to_path_buf(),
        workspace_id: "editor".into(),
    };
    let rules = IngestRules::default();
    let state = LocalFilesystemConnector::new(rules.clone())
        .collect(scope, &source)
        .await?;
    accept_state(store, scope, &state, &rules, true).await?;
    Ok(())
}

async fn moves(store: &SqliteStore, scope: &TenantScope) -> usize {
    store.moves(scope, &editor()).await.unwrap().len()
}

async fn change(file: &Path, sql: &'static str) -> Test {
    let options = SqliteConnectOptions::new()
        .filename(file)
        .foreign_keys(false);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    sqlx::raw_sql(sql).execute(&mut connection).await?;
    Ok(connection.close().await?)
}

#[tokio::test]
async fn a_restore_refuses_what_is_no_copy_of_the_project() -> Test {
    let (data, copies, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("p"));
    let store = SqliteStore::new(data.path());
    save(&store, &s, "fn a() {}").await?;
    let good = copies.path().join("good");
    store.copy(&s, &good).await?;
    save(&store, &s, "fn b() {}").await?;
    let other = scope("other");
    save(&store, &other, "fn c() {}").await?;
    let generation = store.event_position(&s).await?.generation;

    let wrong = |name: &str| copies.path().join(name);
    store.copy(&other, &wrong("other")).await?;
    std::fs::write(wrong("text"), "no database".repeat(1_000))?;
    std::fs::write(wrong("empty"), "")?;
    std::fs::copy(&good, wrong("newer"))?;
    change(&wrong("newer"), "UPDATE project SET version = 999").await?;
    std::fs::copy(&good, wrong("damaged"))?;
    change(&wrong("damaged"), "UPDATE content SET bytes = x'00'").await?;
    let bytes = std::fs::read(&good)?;
    std::fs::write(wrong("cut"), &bytes[..bytes.len() / 2])?;
    std::fs::copy(&good, wrong("used"))?;
    std::fs::write(wrong("used-wal"), "newer changes")?;
    type Expected = fn(&StoreError) -> bool;
    let cases: [(&str, Expected); 8] = [
        ("missing", |e| matches!(e, StoreError::Io(_))),
        ("other", |e| matches!(e, StoreError::OtherProject(_))),
        ("text", |e| matches!(e, StoreError::Database(_))),
        ("empty", |e| matches!(e, StoreError::Refused(_))),
        ("newer", |e| {
            matches!(e, StoreError::OtherVersion { found: 999, .. })
        }),
        ("damaged", |e| matches!(e, StoreError::Damaged(_))),
        ("cut", |e| {
            matches!(e, StoreError::Damaged(_) | StoreError::Database(_))
        }),
        ("used", |e| matches!(e, StoreError::Refused(_))),
    ];
    for (name, expected) in cases {
        let error = store.restore(&s, &wrong(name)).await.unwrap_err();
        assert!(expected(&error), "{name}: {error:?}");
        assert_eq!(moves(&store, &s).await, 2, "{name}");
        assert_eq!(store.event_position(&s).await?.generation, generation);
        assert_eq!(store.check(&s).await?, Vec::<String>::new(), "{name}");
    }

    // A project of a newer CIE is not replaced by an older one.
    store.close().await;
    change(
        &database(data.path(), &s),
        "UPDATE project SET version = 999",
    )
    .await?;
    let error = store.restore(&s, &good).await.unwrap_err();
    assert!(matches!(error, StoreError::OtherVersion { .. }), "{error}");
    // But one that is damaged is what a restore is for.
    std::fs::write(database(data.path(), &s), "x".repeat(10_000))?;
    assert!(store.check(&s).await.is_err());
    store.restore(&s, &good).await?;
    assert_eq!(moves(&store, &s).await, 1);
    assert_eq!(moves(&store, &other).await, 1);
    Ok(())
}

#[tokio::test]
async fn nobody_loses_an_open_project() -> Test {
    let (data, copies, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("p"));
    let store = SqliteStore::new(data.path());
    let copy = copies.path().join("copy");
    assert!(matches!(
        store.copy(&s, &copy).await,
        Err(StoreError::UnknownProject)
    ));
    save(&store, &s, "fn a() {}").await?;
    store.copy(&s, &copy).await?;
    save(&store, &s, "fn b() {}").await?;

    // Another program has the project open, and in this one a stage runs.
    let other = SqliteStore::new(data.path());
    assert_eq!(moves(&other, &s).await, 2);
    let error = store.restore(&s, &copy).await.unwrap_err();
    assert!(matches!(error, StoreError::InUse), "{error}");
    assert_eq!(moves(&other, &s).await, 2);
    other.close().await;
    let lead = store.lead(&s).await?.expect("nobody else runs stages");
    let error = store.restore(&s, &copy).await.unwrap_err();
    assert!(matches!(error, StoreError::InUse), "{error}");
    drop(lead);
    store.restore(&s, &copy).await?;
    assert_eq!(moves(&other, &s).await, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_holds_one_state_while_others_write() -> Test {
    let (data, copies, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("p"));
    let store = SqliteStore::new(data.path());
    save(&store, &s, "fn first() {}").await?;
    let writer = tokio::spawn({
        let (store, s) = (SqliteStore::new(data.path()), s.clone());
        async move {
            for change in 0..60 {
                let text = format!("fn f{change}() {{}} // {}", "x".repeat(50_000));
                save(&store, &s, &text).await.unwrap();
            }
        }
    });
    let mut seen = Vec::new();
    while !writer.is_finished() || seen.is_empty() {
        let copy = copies.path().join(format!("{}", seen.len()));
        let before = moves(&store, &s).await;
        store.copy(&s, &copy).await?;
        seen.push((copy, before, moves(&store, &s).await));
    }
    writer.await?;
    assert_eq!(moves(&store, &s).await, 61);
    let elsewhere = tempfile::tempdir()?;
    let other = SqliteStore::new(elsewhere.path());
    // The first ones and the last one, to stay quick.
    let last = seen.len() - 1;
    for (at, (copy, before, after)) in seen.into_iter().enumerate() {
        if at < 5 || at == last {
            other.restore(&s, &copy).await?;
            assert!((before..=after).contains(&moves(&other, &s).await));
            assert_eq!(other.check(&s).await?, Vec::<String>::new());
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn copies_are_private() -> Test {
    use std::os::unix::fs::PermissionsExt;
    let (data, copies, s) = (tempfile::tempdir()?, tempfile::tempdir()?, scope("p"));
    let store = SqliteStore::new(data.path());
    save(&store, &s, "fn a() {}").await?;
    let copy = copies.path().join("copy");
    store.copy(&s, &copy).await?;
    store.restore(&s, &copy).await?;
    for file in [copy, database(data.path(), &s)] {
        assert_eq!(std::fs::metadata(file)?.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}

const CHILD: &str = "CIE_SQLITE_STORE_RESTORES";

/// Not a test of its own: the program that the next test kills.
#[tokio::test]
async fn child_that_restores_until_it_is_killed() -> Test {
    let Some(folder) = std::env::var_os(CHILD) else {
        return Ok(());
    };
    let folder = PathBuf::from(folder);
    let (store, s) = (SqliteStore::new(folder.join("data")), scope("p"));
    loop {
        save(&store, &s, "fn later() {}").await?;
        store.restore(&s, &folder.join("copy")).await?;
    }
}

#[tokio::test]
async fn a_killed_program_leaves_a_whole_project() -> Test {
    let (folder, s) = (tempfile::tempdir()?, scope("p"));
    let data = folder.path().join("data");
    let store = SqliteStore::new(&data);
    save(&store, &s, "fn a() {}").await?;
    store.copy(&s, &folder.path().join("copy")).await?;
    store.close().await;
    for round in 0..25 {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "child_that_restores_until_it_is_killed"])
            .env(CHILD, folder.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        tokio::time::sleep(Duration::from_millis(100 + 37 * round)).await;
        assert!(child.try_wait()?.is_none(), "it ended by itself");
        child.kill()?;
        child.wait()?;
        let store = SqliteStore::new(&data);
        assert_eq!(store.check(&s).await?, Vec::<String>::new(), "{round}");
        assert!((1..=2).contains(&moves(&store, &s).await), "{round}");
        store.close().await;
        let files = std::fs::read_dir(data.join(s.tenant_id.as_str()))?;
        let mut endings: Vec<_> = files
            .map(|file| file.unwrap().path().extension().unwrap().to_owned())
            .collect();
        endings.sort();
        assert_eq!(endings, ["db", "lock", "open"], "{round}");
    }
    Ok(())
}
