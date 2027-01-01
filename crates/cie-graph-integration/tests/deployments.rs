//! What ran where (plan of Phase 5, test 11), and copies of a project (test 16).

mod common;

use cie_core::{
    DeploymentReport, EntityKind, Event, EventHistory, EvidenceGrade, EvidenceMethod, ProducerRef,
    RelationshipKind, RevisionId, RevisionRef, RuntimeMode, TenantScope,
};
use cie_graph::{Direction, GraphNames, TraversalRequest, find_entities, traverse_levels};
use cie_indexing::HashingEmbedding;
use cie_retrieval::{Needed, NeighborhoodRequest, RetrievalError, Retriever, SubjectRequest};
use cie_sqlite_store::{Snapshot, SqliteStore, StoreError, StoreOptions};
use cie_sync::{
    ChangesError, ChangesRequest, Deployments, Events, Indexer, Named, SyncStore, changes_between,
};
use common::changes::Reader;
use common::file::{Everything, Guesses, accept, accept_commit, scope, workspace, write};
use sqlx::Connection;
use std::path::Path;
use std::sync::Arc;

type Test = Result<(), Box<dyn std::error::Error>>;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";
/// Some time in the past.
const T: i64 = 1_700_000_000_000;

fn sha(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn store_at(folder: &Path) -> SqliteStore {
    SqliteStore::with_options(StoreOptions {
        folder: folder.into(),
        allow_unknown_drive: false,
        trusted_reporters: vec!["ci".into()],
    })
}

struct Setup {
    store: SqliteStore,
    scope: TenantScope,
    data: tempfile::TempDir,
}

fn report(commit: char, started: i64) -> DeploymentReport {
    DeploymentReport {
        reporter: ProducerRef::new("ci", "1"),
        record_id: format!("run {started}"),
        environment: "production".into(),
        service: "api".into(),
        commit: sha(commit),
        started: T + started,
        ended: None,
        package: None,
    }
}

fn production() -> RevisionRef {
    "deployment:production/api".parse().unwrap()
}

impl Setup {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        Self {
            store: store_at(data.path()),
            scope: scope("deployments"),
            data,
        }
    }

    async fn index(&self, revision: &RevisionId) {
        let indexer = Indexer {
            store: &self.store,
            provider: &Guesses::default(),
            embedder: Some(&HashingEmbedding),
        };
        indexer.index(&self.scope, revision).await.unwrap();
    }

    async fn commit(&self, digit: char, code: &str) -> RevisionId {
        let tree = tempfile::tempdir().unwrap();
        write(
            tree.path(),
            &[("Cargo.toml", MANIFEST), ("src/lib.rs", code)],
        )
        .unwrap();
        let id = accept_commit(&self.store, &self.scope, tree.path(), &sha(digit)).await;
        let id = id.unwrap();
        self.index(&id).await;
        id
    }

    async fn report(&self, report: &DeploymentReport) -> bool {
        let recorded = self.store.record_deployment(&self.scope, report).await;
        recorded.unwrap().changed
    }

    async fn refused(&self, report: &DeploymentReport, why: &str) {
        let error = self.store.record_deployment(&self.scope, report).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }

    /// Commit, start and end of each record.
    async fn times(&self) -> Vec<(char, i64, Option<i64>)> {
        let found = self.store.deployments(&self.scope, "production", "api");
        let short = |d: cie_core::Deployment| {
            let commit = d.report.commit.chars().next().unwrap();
            (commit, d.report.started - T, d.ended.map(|end| end - T))
        };
        found.await.unwrap().into_iter().map(short).collect()
    }

    async fn check(&self, reader: &mut Reader, about: &str) {
        reader.follow(&self.store, &self.scope, about).await;
        let found = self.store.check(&self.scope).await.unwrap();
        assert_eq!(found, Vec::<String>::new(), "{about}");
    }

    async fn snapshot(&self, reference: &RevisionRef) -> Snapshot {
        let needed = Needed::default();
        let found = self.store.answering(&self.scope, reference, &needed);
        found.await.unwrap().expect("it answers")
    }

    fn retriever(&self) -> Retriever {
        Retriever {
            snapshots: Arc::new(self.store.clone()),
            embedder: None,
        }
    }
}

#[tokio::test]
async fn records_find_their_place_whenever_they_arrive() -> Test {
    let setup = Setup::new();
    let mut reader = Reader::default();
    // The first record makes the project.
    assert!(setup.report(&report('a', 900)).await);
    setup.check(&mut reader, "first").await;
    assert!(setup.report(&report('c', 1030)).await);
    assert_eq!(
        setup.times().await,
        [('c', 1030, None), ('a', 900, Some(1030))]
    );
    // Late: it ends where the next one began, and the one that runs is still the same.
    assert!(setup.report(&report('b', 1000)).await);
    let expected = [
        ('c', 1030, None),
        ('b', 1000, Some(1030)),
        ('a', 900, Some(1000)),
    ];
    assert_eq!(setup.times().await, expected);
    setup.check(&mut reader, "late").await;

    // It ended before the next one began, so nothing ran in between.
    let ended = |mut report: DeploymentReport, end| {
        report.ended = Some(T + end);
        report
    };
    assert!(setup.report(&ended(report('b', 1000), 1015)).await);
    assert_eq!(setup.times().await[1], ('b', 1000, Some(1015)));
    // An end after the next start does not count.
    assert!(setup.report(&ended(report('a', 900), 2000)).await);
    assert_eq!(setup.times().await[2], ('a', 900, Some(1000)));

    // Repeated without the end: nothing changes, and there is no event.
    let seen = reader.seen;
    setup.check(&mut reader, "ends").await;
    assert_eq!(reader.seen, seen + 2);
    assert!(!setup.report(&report('b', 1000)).await);
    let mut other = report('b', 1000);
    other.reporter.version = "2".into();
    other.record_id = "another".into();
    assert!(!setup.report(&other).await, "who reported it first stays");
    setup.check(&mut reader, "repeated").await;
    assert_eq!(reader.seen, seen + 2);
    // The package comes later.
    other.package = Some("demo".into());
    assert!(setup.report(&other).await);
    let found = setup
        .store
        .deployments(&setup.scope, "production", "api")
        .await?;
    assert_eq!(found[1].report.package.as_deref(), Some("demo"));
    assert_eq!(found[1].report.ended, Some(T + 1015));
    assert_eq!(found[1].report.record_id, "run 1000");

    // The end of the one that runs, and a correction of it.
    for (end, about) in [(1100, "stopped"), (1200, "corrected")] {
        assert!(setup.report(&ended(report('c', 1030), end)).await);
        assert_eq!(setup.times().await[0], ('c', 1030, Some(end)));
        setup.check(&mut reader, about).await;
    }
    let at = setup.store.event_position(&setup.scope).await?;
    assert_eq!(at.running, []);
    // Another service has a line of its own.
    let mut other = report('a', 5);
    other.service = "web/v2".into();
    assert!(setup.report(&other).await);
    setup.check(&mut reader, "another service").await;
    let at = setup.store.event_position(&setup.scope).await?;
    let names: Vec<_> = at.running.iter().map(|r| r.reference.to_string()).collect();
    assert_eq!(names, ["deployment:production/web/v2"]);

    let events = setup
        .store
        .events_after(&setup.scope, &at.generation, 0, 100)
        .await?;
    let EventHistory::Events(events) = events else {
        panic!("events are missing");
    };
    let moved = events.iter().map(|event| match event {
        Event::Deployment(e) => [&e.before, &e.after].map(|commit| {
            commit
                .as_ref()
                .map_or('-', |sha| sha.chars().next().unwrap())
        }),
        Event::Stage(event) => panic!("{event:?}"),
    });
    let moved: Vec<String> = moved.map(|pair| pair.iter().collect()).collect();
    assert_eq!(
        moved,
        ["-a", "ac", "cc", "cc", "cc", "cc", "c-", "--", "-a"]
    );
    Ok(())
}

#[tokio::test]
async fn wrong_records_are_refused() -> Test {
    let setup = Setup::new();
    let mut stranger = report('a', 1);
    stranger.reporter.name = "somebody".into();
    setup.refused(&stranger, "not trusted").await;
    let mut short = report('a', 1);
    short.commit.truncate(7);
    setup.refused(&short, "full identifier").await;
    // None of them made a project.
    let error = setup.store.check(&setup.scope).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownProject));

    setup.report(&report('a', 10)).await;
    setup.refused(&report('b', 10), "with this start").await;
    let mut backwards = report('a', 10);
    backwards.ended = Some(T + 9);
    setup.refused(&backwards, "before it started").await;
    let mut slash = report('a', 11);
    slash.environment = "a/b".into();
    setup.refused(&slash, "`/`").await;
    // What would become true only later would change the reference without an event.
    let mut future = report('a', 11);
    future.started = i64::MAX;
    setup.refused(&future, "not in the past").await;
    assert_eq!(setup.times().await, [('a', 10, None)]);
    setup.check(&mut Reader::default(), "refused").await;
    // Without anybody to trust, nobody can report.
    let nobody = SqliteStore::new(setup.data.path());
    let error = nobody
        .record_deployment(&setup.scope, &report('a', 20))
        .await;
    assert!(error.unwrap_err().to_string().contains("not trusted"));
    Ok(())
}

#[tokio::test]
async fn a_deployment_stands_for_its_commit() -> Test {
    let setup = Setup::new();
    let (store, s) = (&setup.store, &setup.scope);
    let retriever = setup.retriever();
    let place = production();
    let ask = || retriever.symbol_lookup(s, &place, "open", 5);
    let changes = |older: &str, newer: &str| {
        let side = |name: &str| Named::Reference(name.parse().unwrap());
        let request = ChangesRequest::new(side(older), side(newer));
        async move { changes_between(store, s, &request).await }
    };
    let first = setup.commit('a', "pub fn open() {}\n").await;
    let second = setup
        .commit('b', "pub fn open() {}\npub fn close() {}\n")
        .await;

    // Nothing was reported yet.
    assert!(matches!(ask().await, Err(RetrievalError::NotDeployed(_))));
    let at = "deployment:production/api";
    let git = [sha('a'), sha('b')].map(|sha| format!("git:{sha}"));
    let error = changes(at, &git[0]).await.unwrap_err();
    assert!(matches!(error, ChangesError::NotDeployed(_)), "{error}");

    // The commit is not indexed.
    setup.report(&report('f', 5)).await;
    let error = ask().await.unwrap_err();
    assert!(matches!(&error, RetrievalError::NotIndexed { commit, .. } if *commit == sha('f')));
    assert!(error.to_string().contains("is not indexed"), "{error}");
    let error = changes(&git[0], at).await.unwrap_err();
    assert!(matches!(error, ChangesError::NotIndexed { .. }), "{error}");

    setup.report(&report('a', 10)).await;
    let found = ask().await?;
    assert_eq!(found.revision, first);
    // Its age is that of the deployment, not that of reading the commit.
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let age = since.as_millis() as i64 - (T + 10);
    assert!((found.standing.age_ms as i64 - age).abs() < 60_000);

    // What is new since the last deployment, and what changed between the last two.
    let found = changes(at, &git[1]).await?;
    assert_eq!(found.older.revision, first);
    assert_eq!(found.older.reference, Some(production()));
    let names = |changes: &cie_core::Changes| -> Vec<String> {
        let all = changes.entities.iter().flat_map(|all| &all.items);
        all.map(|c| format!("{} {:?}", c.entity.qualified_name, c.marks))
            .collect()
    };
    assert_eq!(names(&found), ["demo::close [Added]"]);
    setup.report(&report('b', 20)).await;
    assert_eq!(ask().await?.revision, second);
    // Back to the older commit: the change shows as taken back.
    setup.report(&report('a', 30)).await;
    let all = store.deployments(s, "production", "api").await?;
    let last = [&all[1], &all[0]].map(|d| format!("git:{}", d.report.commit));
    assert_eq!(
        names(&changes(&last[0], &last[1]).await?),
        ["demo::close [Removed]"]
    );
    assert_eq!(ask().await?.revision, first);

    // It has no files of its own, and nobody can begin to work there.
    assert!(store.request(s, &production()).await.is_err());
    let mut stopped = report('a', 30);
    stopped.ended = Some(T + 40);
    setup.report(&stopped).await;
    assert!(matches!(ask().await, Err(RetrievalError::NotDeployed(_))));
    setup.check(&mut Reader::default(), "deployments").await;
    Ok(())
}

#[tokio::test]
async fn deployed_in_is_shown_only_when_asked_for() -> Test {
    let setup = Setup::new();
    let code = "pub fn open() {}\n";
    let revision = setup.commit('a', code).await;
    let other = setup.commit('b', "pub fn close() {}\n").await;
    // Another commit with the same files is the same revision, but was never deployed.
    assert_eq!(setup.commit('c', code).await, revision);
    let git = |digit| RevisionRef::Git { sha: sha(digit) };
    for (package, start, environment) in [
        (None, 10, "production"),
        (None, 30, "production"),
        (Some("demo"), 20, "test"),
        (Some("gone"), 25, "test"),
    ] {
        let mut one = report('a', start);
        one.package = package.map(str::to_owned);
        one.environment = environment.into();
        setup.report(&one).await;
    }
    let mut between = report('b', 20);
    between.ended = Some(T + 22);
    setup.report(&between).await;

    let mut snapshot = setup.snapshot(&git('a')).await;
    let facts = snapshot.facts().await?;
    let stored = facts.relationships.iter();
    assert!(
        stored
            .clone()
            .all(|r| r.kind != RelationshipKind::DeployedIn)
    );
    let key = |kind| {
        let mut all = facts.entities.iter().filter(|e| e.kind == kind);
        all.find(|e| !e.qualified_name.contains(':'))
            .unwrap()
            .key
            .clone()
    };
    let (repository, package) = (key(EntityKind::Repository), key(EntityKind::Package));
    let ran = snapshot.deployed().await?;
    let mut seen = Vec::new();
    for one in &ran.relationships {
        let target = ran.entities.iter().find(|e| e.key == one.target).unwrap();
        assert_eq!(target.kind.as_str(), "deployment.Environment");
        let source = facts.entities.iter().find(|e| e.key == one.source).unwrap();
        let allowed = cie_relationships::is_endpoint_allowed(&one.kind, &source.kind, &target.kind);
        assert!(allowed);
        for id in &one.evidence {
            let evidence = ran.evidence.iter().find(|e| e.id == *id).unwrap();
            assert_eq!(evidence.static_grade, None);
            assert_eq!(evidence.method, EvidenceMethod::RuntimeObservation);
            assert_eq!(evidence.producer, ProducerRef::new("ci", "1"));
            assert_eq!(evidence.derived_id(), evidence.id);
        }
        let times = one.attrs["deployments"].as_array().unwrap().iter();
        let times: Vec<String> = times
            .map(|time| {
                let end = time["ended"].as_i64().map(|end| end - T);
                let start = time["started"].as_i64().unwrap() - T;
                format!("{start} {end:?} {}", time["package"])
            })
            .collect();
        let name = target.qualified_name.clone();
        seen.push((source.kind.clone(), name, one.evidence.len(), times));
    }
    seen.sort();
    let row = |kind, name: &str, times: &[&str]| {
        let times: Vec<String> = times.iter().map(|time| time.to_string()).collect();
        (kind, name.to_owned(), times.len(), times)
    };
    let expected = [
        row(
            EntityKind::Repository,
            "production/api",
            &["30 None null", "10 Some(20) null"],
        ),
        // The commit has no such package, so its name is kept beside the repository.
        row(EntityKind::Repository, "test/api", &["25 None \"gone\""]),
        row(EntityKind::Package, "test/api", &["20 Some(25) null"]),
    ];
    assert_eq!(seen, expected);

    let request = |start: &cie_core::EntityKey, runtime, direction| TraversalRequest {
        start: vec![start.clone()],
        runtime,
        direction,
        ..TraversalRequest::default()
    };
    let is_runtime = |edge: &&cie_graph::TraversedEdge| edge.kind == RelationshipKind::DeployedIn;
    use Direction::{Both, Incoming, Outgoing};
    for (runtime, direction, expected) in [
        (RuntimeMode::Exclude, Outgoing, 0),
        (RuntimeMode::Include, Outgoing, 2),
        (RuntimeMode::Only, Outgoing, 2),
        (RuntimeMode::Only, Incoming, 0),
        // From `test/api` on to the package that ran there too.
        (RuntimeMode::Only, Both, 3),
    ] {
        let request = request(&repository, runtime, direction);
        let found = traverse_levels(&mut snapshot, &request).await?;
        let edges: Vec<_> = found.edges.iter().filter(is_runtime).collect();
        assert_eq!(edges.len(), expected, "{runtime:?} {direction:?}");
        assert!(edges.iter().all(|edge| edge.grade.is_none()));
        if runtime == RuntimeMode::Only {
            assert_eq!(found.edges.len(), expected);
        }
    }
    let mut calls = request(&package, RuntimeMode::Include, Outgoing);
    calls.kinds = vec![RelationshipKind::DependsOn];
    calls.min_grade = EvidenceGrade::Inferred;
    let found = traverse_levels(&mut snapshot, &calls).await?;
    assert_eq!(found.edges.iter().filter(is_runtime).count(), 0);

    // An answer names the environment, but nothing finds it by name or begins there.
    let environment = ran.entities[0].clone();
    let infos = snapshot
        .entity_infos(std::slice::from_ref(&environment.key))
        .await?;
    assert_eq!(infos[0].qualified_name, environment.qualified_name);
    let found = find_entities(&mut snapshot, "production/api", 5).await?;
    assert!(found.iter().all(|(_, info)| info.key != environment.key));
    let begun = request(&environment.key, RuntimeMode::Only, Both);
    let found = traverse_levels(&mut snapshot, &begun).await?;
    assert_eq!(found.missing_start, [environment.key]);
    drop(snapshot);

    let ask = NeighborhoodRequest {
        subject: SubjectRequest {
            subject: repository.clone(),
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            limits: Default::default(),
        },
        direction: Outgoing,
        kinds: vec![RelationshipKind::DeployedIn],
        runtime: RuntimeMode::Include,
    };
    let answer = setup.retriever();
    let answer = answer
        .neighborhood(&setup.scope, &production(), &ask)
        .await?;
    let mut names: Vec<_> = answer
        .items
        .iter()
        .map(|i| i.qualified_name.as_str())
        .collect();
    names.sort();
    assert_eq!(names, ["production/api", "project", "test/api"]);

    // Only at the commit that was deployed.
    let mut same_files = setup.snapshot(&git('c')).await;
    assert!(same_files.deployed().await?.is_empty());
    let mut other = setup.store.snapshot(&setup.scope, &other).await?.unwrap();
    assert_eq!(other.deployed().await?.evidence.len(), 1);
    let mut whole = setup
        .store
        .snapshot(&setup.scope, &revision)
        .await?
        .unwrap();
    assert_eq!(whole.deployed().await?.evidence.len(), 4);
    let tree = tempfile::tempdir()?;
    write(
        tree.path(),
        &[("Cargo.toml", MANIFEST), ("src/lib.rs", code)],
    )?;
    assert_eq!(
        accept(&setup.store, &setup.scope, tree.path()).await?.0,
        revision
    );
    let mut editor = setup.snapshot(&workspace()).await;
    assert!(editor.deployed().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_copy_answers_like_the_project_and_brings_its_records_back() -> Test {
    let setup = Setup::new();
    let (store, s) = (&setup.store, &setup.scope);
    let code = "/// Opens.\npub fn open() { close(); }\npub fn close() {}\n";
    let revision = setup.commit('a', code).await;
    setup.report(&report('a', 10)).await;
    let before = Everything::of(store, s, &revision).await;
    let old = store.event_position(s).await?;
    let copies = tempfile::tempdir()?;
    let copy = copies.path().join("project.copy");
    store.copy(s, &copy).await?;
    assert_eq!(
        std::fs::read_dir(copies.path())?.count(),
        1,
        "nothing beside it"
    );
    let error = store.copy(s, &copy).await.unwrap_err();
    assert!(error.to_string().contains("already there"), "{error}");

    // Later changes go with the restore.
    let later = setup.commit('b', "pub fn other() {}\n").await;
    setup.report(&report('b', 20)).await;
    store.restore(s, &copy).await?;
    assert!(store.snapshot(s, &later).await?.is_none());
    assert_eq!(setup.times().await, [('a', 10, None)]);
    assert!(Everything::of(store, s, &revision).await == before);
    assert_eq!(store.check(s).await?, Vec::<String>::new());
    let history = store
        .events_after(s, &old.generation, old.number, 10)
        .await?;
    assert_eq!(history, EventHistory::NotAvailable);
    // The next events begin at the restored state.
    setup.commit('b', "pub fn other() {}\n").await;
    setup.report(&report('b', 30)).await;
    assert_eq!(store.check(s).await?, Vec::<String>::new());

    // On another computer, the project has no file yet.
    let empty = tempfile::tempdir()?;
    let other = store_at(empty.path());
    other.restore(s, &copy).await?;
    assert!(Everything::of(&other, s, &revision).await == before);
    let records = other.deployments(s, "production", "api").await?;
    assert_eq!(records[0].report, report('a', 10));

    // The records outlive an index that is made anew.
    setup.index(&revision).await;
    assert_eq!(setup.times().await.len(), 2);
    Ok(())
}

/// A file as step 5 left it: the events of before stay, and their numbers go on.
#[tokio::test]
async fn an_older_file_and_an_older_copy_get_the_new_tables() -> Test {
    let setup = Setup::new();
    let (store, s) = (&setup.store, &setup.scope);
    setup.commit('a', "pub fn open() {}\n").await;
    let old = store.event_position(s).await?;
    assert!(old.number > 0);
    store.close().await;
    let file = setup.data.path().join(s.tenant_id.as_str());
    let file = file.join(format!("{}.db", s.project_id.as_str()));
    let step_5 = include_str!("../../../adapters/sqlite-store/migrations/0006_events.sql");
    let table = &step_5[step_5.find("CREATE TABLE event").unwrap()..];
    let table = table.replace("CREATE TABLE event", "CREATE TABLE older");
    let columns = "number, time, reference, stage, before, after, files, count, entities";
    let sql = format!(
        "{table} INSERT INTO older SELECT {columns} FROM event; DROP TABLE event; \
         ALTER TABLE older RENAME TO event; DROP TABLE deployment; \
         ALTER TABLE reference_move DROP COLUMN left_at; \
         DELETE FROM _sqlx_migrations WHERE version >= 7; UPDATE project SET version = 6;"
    );
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&file);
    let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
    let sql = sqlx::AssertSqlSafe(sql);
    sqlx::raw_sql(sql).execute(&mut connection).await?;
    connection.close().await?;
    let copy = setup.data.path().join("older");
    std::fs::copy(&file, &copy)?;

    assert_eq!(store.event_position(s).await?, old);
    let mut reader = Reader::default();
    setup.check(&mut reader, "updated").await;
    setup.report(&report('a', 10)).await;
    setup.check(&mut reader, "the numbers go on").await;
    assert_eq!(reader.seen as u64, old.number + 1);

    store.restore(s, &copy).await?;
    let at = store.event_position(s).await?;
    assert_eq!((at.number, &at.answers), (0, &old.answers));
    assert_ne!(at.generation, old.generation);
    assert_eq!(store.check(s).await?, Vec::<String>::new());
    assert!(setup.times().await.is_empty());
    Ok(())
}
