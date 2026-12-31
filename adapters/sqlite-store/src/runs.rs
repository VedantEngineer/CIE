//! What is due, and what became of the last attempts (ADR 0021, sections 5 and 8).

use crate::facts::{known_revision, load_result, stage_no};
use crate::folder::open_file;
use crate::project::{Project, bytes, hex};
use crate::revisions::{move_reference, newest_move, now, revision_no};
use crate::snapshot::results;
use crate::{Result, StoreError, events, settings};
use async_trait::async_trait;
use cie_core::{RevisionId, RevisionKind, RevisionRef, Stage, StageState};
use cie_retrieval::Needed;
use cie_sync::{Attempt, Due, Lead, Log, Requested, StoreResult, Watch, WorkspaceDue};
use sqlx::{AssertSqlSafe, Connection, Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::TryLockError;
use std::sync::Arc;
use std::time::Duration;

const REQUESTED: i64 = 0;
const RUNNING: i64 = 1;
const FAILED: i64 = 2;
/// A stage that a program did not survive this often is not tried again.
const STARTS: i64 = 2;

const STAGES: [Stage; 3] = [Stage::Syntax, Stage::Semantic, Stage::Vectors];

pub fn stage_of(number: i64) -> Result<Stage> {
    let stage = STAGES.into_iter().find(|stage| stage_no(*stage) == number);
    stage.ok_or_else(|| StoreError::Damaged(format!("the stage {number}")))
}

pub fn lead(project: Arc<Project>) -> Result<Option<Lead>> {
    let lock = open_file(&project.paths().lock)?;
    match lock.try_lock() {
        // The project stays open as long, so that no other program changes its tables.
        Ok(()) => Ok(Some(Lead::new((lock, project)))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Revisions whose stages may still be due: the present and the saved state of each workspace,
/// and commits.
const CURRENT: &str = "\
revision_no IN (SELECT m.revision_no FROM reference_move m WHERE m.reference LIKE 'git:%' \
 OR m.reference LIKE 'workspace:%' AND (NOT EXISTS (SELECT 1 FROM reference_move n \
 WHERE n.reference = m.reference AND n.number > m.number) \
 OR m.saved = 1 AND NOT EXISTS (SELECT 1 FROM reference_move n \
 WHERE n.reference = m.reference AND n.number > m.number AND n.saved = 1)))";

pub async fn recover(project: &Project) -> Result<()> {
    let mut transaction = project.write_patiently().await?;
    if !events::has_own_numbers(&mut transaction).await? {
        // Another CIE ran the stages until now, and its results answer nothing any more.
        events::begin_anew(&mut transaction).await?;
    }
    let sql = format!("DELETE FROM attempt WHERE NOT {CURRENT}");
    let query = sqlx::query(AssertSqlSafe(sql));
    query.execute(&mut *transaction).await?;
    let sql = "UPDATE attempt SET state = ?, reason = ?, time = ? WHERE state = ? AND starts >= ?";
    let reason = format!("the program ended {STARTS} times during this stage");
    sqlx::query(sql)
        .bind(FAILED)
        .bind(reason)
        .bind(now())
        .bind(RUNNING)
        .bind(STARTS)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("UPDATE attempt SET state = ?, time = ? WHERE state = ?")
        .bind(REQUESTED)
        .bind(now())
        .bind(RUNNING)
        .execute(&mut *transaction)
        .await?;
    Ok(transaction.commit().await?)
}

pub async fn release(project: &Project) -> Result<()> {
    let mut transaction = project.write_patiently().await?;
    let sql = "UPDATE attempt SET state = ?, starts = max(starts - 1, 0), time = ? \
               WHERE state = ?";
    sqlx::query(sql)
        .bind(REQUESTED)
        .bind(now())
        .bind(RUNNING)
        .execute(&mut *transaction)
        .await?;
    Ok(transaction.commit().await?)
}

struct Watcher {
    /// Only another connection than its own changes the number, so nothing else may use it.
    connection: SqliteConnection,
    last: Option<i64>,
    _project: Arc<Project>,
}

#[async_trait]
impl Watch for Watcher {
    async fn changed(&mut self) -> StoreResult<bool> {
        let query = sqlx::query_scalar("PRAGMA data_version");
        let version = query.fetch_one(&mut self.connection).await;
        let version: i64 = version.map_err(StoreError::from)?;
        Ok(self.last.replace(version) != Some(version))
    }
}

pub async fn watch(project: Arc<Project>) -> Result<Box<dyn Watch>> {
    Ok(Box::new(Watcher {
        connection: project.connect(Duration::from_secs(5)).await?,
        last: None,
        _project: project,
    }))
}

/// Moves of one workspace, newest first.
struct Move {
    number: i64,
    revision: i64,
    id: RevisionId,
    saved: bool,
    time: i64,
    has_calls: bool,
}

async fn moves(connection: &mut SqliteConnection, reference: &str) -> Result<Vec<Move>> {
    let sql = "SELECT m.number, m.revision_no, r.id, m.saved, m.time, EXISTS (SELECT 1 \
               FROM result x WHERE x.revision_no = m.revision_no AND x.stage = 1) \
               FROM reference_move m JOIN revision r USING (revision_no) \
               WHERE m.reference = ? ORDER BY m.number DESC";
    let rows = sqlx::query(sql).bind(reference);
    let rows = rows.fetch_all(connection).await?;
    let read = |row: &sqlx::sqlite::SqliteRow| {
        Ok(Move {
            number: row.try_get(0)?,
            revision: row.try_get(1)?,
            id: RevisionId::from_raw(hex(row.try_get(2)?)),
            saved: row.try_get(3)?,
            time: row.try_get(4)?,
            has_calls: row.try_get(5)?,
        })
    };
    rows.iter().map(read).collect()
}

/// Whether revisions may answer, each looked up once.
#[derive(Default)]
struct Answers(BTreeMap<(i64, bool), bool>);

impl Answers {
    async fn may(
        &mut self,
        transaction: &mut Transaction<'static, Sqlite>,
        revision: i64,
        semantic: bool,
    ) -> Result<bool> {
        if let Some(known) = self.0.get(&(revision, semantic)) {
            return Ok(*known);
        }
        let needed = Needed {
            semantic,
            vectors: None,
        };
        let may = results(transaction, revision, &needed).await?.is_ok();
        self.0.insert((revision, semantic), may);
        Ok(may)
    }
}

pub async fn due(project: &Project) -> Result<Due> {
    let mut transaction = project.read().await?;
    let settings = settings::load(&mut transaction).await?.number;
    let mut answers = Answers::default();
    let mut ready = BTreeSet::new();
    let mut workspaces = Vec::new();
    let sql = "SELECT DISTINCT reference FROM reference_move WHERE reference LIKE 'workspace:%'";
    let query = sqlx::query_scalar(sql);
    let references: Vec<String> = query.fetch_all(&mut *transaction).await?;
    for reference in references {
        let moves = moves(&mut transaction, &reference).await?;
        let Some(newest) = moves.first() else {
            continue;
        };
        let mut workspace = WorkspaceDue {
            number: newest.number as u64,
            newest: newest.id.clone(),
            saved: None,
            ready_saved: None,
            answers_calls: None,
            waiting_since: newest.time,
            reference,
        };
        if answers
            .may(&mut transaction, newest.revision, false)
            .await?
        {
            ready.insert(newest.id.clone());
        }
        for one in moves.iter() {
            if one.has_calls && answers.may(&mut transaction, one.revision, true).await? {
                workspace.answers_calls = Some(one.id.clone());
                break;
            }
            if !one.saved {
                continue;
            }
            workspace.waiting_since = one.time;
            workspace.saved.get_or_insert_with(|| one.id.clone());
        }
        for one in moves.iter().filter(|one| one.saved) {
            workspace.saved.get_or_insert_with(|| one.id.clone());
            if answers.may(&mut transaction, one.revision, false).await? {
                ready.insert(one.id.clone());
                workspace.ready_saved = Some(one.id.clone());
                break;
            }
        }
        workspaces.push(workspace);
    }
    workspaces.sort_by(|a, b| {
        let key = |w: &WorkspaceDue| (w.waiting_since, w.reference.clone());
        key(a).cmp(&key(b))
    });
    let sql = format!(
        "SELECT a.revision_no, r.id, a.stage, EXISTS (SELECT 1 FROM reference_move m \
         WHERE m.revision_no = a.revision_no AND m.reference LIKE 'git:%') \
         FROM attempt a JOIN revision r USING (revision_no) WHERE a.state <> ? AND {CURRENT} \
         ORDER BY a.time, a.revision_no, a.stage"
    );
    let rows = sqlx::query(AssertSqlSafe(sql)).bind(FAILED);
    let mut requested = Vec::new();
    for row in rows.fetch_all(&mut *transaction).await? {
        let revision = RevisionId::from_raw(hex(row.try_get(1)?));
        if answers
            .may(&mut transaction, row.try_get(0)?, false)
            .await?
        {
            ready.insert(revision.clone());
        }
        requested.push(Requested {
            revision,
            stage: stage_of(row.try_get(2)?)?,
            of_a_commit: row.try_get(3)?,
        });
    }
    Ok(Due {
        settings,
        workspaces,
        requested,
        ready,
    })
}

pub async fn request(project: &Project, reference: &RevisionRef) -> Result<RevisionId> {
    let mut transaction = project.write().await?;
    let Some(mut newest) = newest_move(&mut transaction, reference).await? else {
        return Err(StoreError::Refused(format!("{reference} was never read")));
    };
    let revision = newest.revision_id.clone();
    if reference.kind() == RevisionKind::Workspace && !newest.saved {
        newest.saved = true;
        move_reference(&mut transaction, reference, &newest).await?;
    }
    let number = known_revision(&mut transaction, &revision).await?;
    // What runs now is what was asked for.
    let sql = "INSERT INTO attempt (revision_no, stage, state, input, starts, reason, time) \
               VALUES (?1, ?2, ?3, NULL, 0, NULL, ?4) ON CONFLICT DO UPDATE \
               SET state = ?3, input = NULL, starts = 0, reason = NULL, time = ?4 \
               WHERE state <> ?5";
    for stage in STAGES {
        sqlx::query(sql)
            .bind(number)
            .bind(stage_no(stage))
            .bind(REQUESTED)
            .bind(now())
            .bind(RUNNING)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(revision)
}

pub async fn attempt(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
) -> Result<Option<Attempt>> {
    let sql = "SELECT state, input, starts, reason FROM attempt \
               WHERE revision_no = ? AND stage = ?";
    let query = sqlx::query(sql).bind(revision).bind(stage_no(stage));
    let Some(row) = query.fetch_optional(connection).await? else {
        return Ok(None);
    };
    let state = match row.try_get(0)? {
        REQUESTED => StageState::Waiting,
        RUNNING => StageState::Running,
        _ => StageState::Failed {
            reason: row.try_get(3)?,
        },
    };
    Ok(Some(Attempt {
        state,
        input: row.try_get::<Option<&[u8]>, _>(1)?.map(hex),
        starts: row.try_get(2)?,
    }))
}

/// Why a revision has no up-to-date result of this stage.
pub async fn missing_state(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
) -> Result<StageState> {
    if let Some(attempt) = attempt(connection, revision, stage).await? {
        return Ok(attempt.state);
    }
    // A saved state of a workspace gets all stages, one that was only typed gets names.
    let sql = "SELECT count(*) FROM reference_move m WHERE m.revision_no = ?1 \
               AND m.reference LIKE 'workspace:%' AND (?2 = 0 AND NOT EXISTS ( \
               SELECT 1 FROM reference_move n WHERE n.reference = m.reference \
               AND n.number > m.number) OR m.saved = 1 AND NOT EXISTS ( \
               SELECT 1 FROM reference_move n WHERE n.reference = m.reference \
               AND n.number > m.number AND n.saved = 1))";
    let query = sqlx::query_scalar(sql).bind(revision).bind(stage_no(stage));
    let planned: i64 = query.fetch_one(connection).await?;
    Ok(match planned {
        0 => StageState::NotPlanned,
        _ => StageState::Waiting,
    })
}

pub async fn attempt_of(
    project: &Project,
    revision: &RevisionId,
    stage: Stage,
) -> Result<Option<Attempt>> {
    let mut transaction = project.read().await?;
    match revision_no(&mut transaction, revision).await? {
        Some(number) => attempt(&mut transaction, number, stage).await,
        None => Ok(None),
    }
}

pub async fn begin(
    project: &Project,
    revision: &RevisionId,
    stage: Stage,
    input: &str,
) -> Result<()> {
    let mut transaction = project.write_patiently().await?;
    let number = known_revision(&mut transaction, revision).await?;
    // A request forgets the input, and with it the starts.
    let sql = "INSERT INTO attempt (revision_no, stage, state, input, starts, reason, time) \
               VALUES (?1, ?2, ?3, ?4, 1, NULL, ?5) ON CONFLICT DO UPDATE \
               SET state = ?3, starts = iif(input IS ?4, starts, 0) + 1, input = ?4, \
               reason = NULL, time = ?5";
    sqlx::query(sql)
        .bind(number)
        .bind(stage_no(stage))
        .bind(RUNNING)
        .bind(bytes(input)?)
        .bind(now())
        .execute(&mut *transaction)
        .await?;
    Ok(transaction.commit().await?)
}

pub async fn fail(
    project: &Project,
    revision: &RevisionId,
    stage: Stage,
    input: Option<&str>,
    reason: &str,
) -> Result<()> {
    let mut transaction = project.write_patiently().await?;
    let number = known_revision(&mut transaction, revision).await?;
    let sql = "INSERT INTO attempt (revision_no, stage, state, input, starts, reason, time) \
               VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6) ON CONFLICT DO UPDATE \
               SET state = ?3, input = ?4, reason = ?5, time = ?6";
    sqlx::query(sql)
        .bind(number)
        .bind(stage_no(stage))
        .bind(FAILED)
        .bind(input.map(bytes).transpose()?)
        .bind(reason)
        .bind(now())
        .execute(&mut *transaction)
        .await?;
    Ok(transaction.commit().await?)
}

/// Belongs into the transaction that stores the result.
pub async fn forget_attempt(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
) -> Result<()> {
    sqlx::query("DELETE FROM attempt WHERE revision_no = ? AND stage = ?")
        .bind(revision)
        .bind(stage_no(stage))
        .execute(connection)
        .await?;
    Ok(())
}

pub async fn finish(project: &Project, revision: &RevisionId, stage: Stage) -> Result<()> {
    // Mostly there is nothing to forget, and then nobody needs to be woken.
    if attempt_of(project, revision, stage).await?.is_none() {
        return Ok(());
    }
    let mut transaction = project.write_patiently().await?;
    let number = known_revision(&mut transaction, revision).await?;
    forget_attempt(&mut transaction, number, stage).await?;
    Ok(transaction.commit().await?)
}

pub async fn mark_outdated(project: &Project, revision: &RevisionId, value: bool) -> Result<()> {
    let mut reader = project.read().await?;
    let Some(number) = revision_no(&mut reader, revision).await? else {
        return Ok(());
    };
    let found = load_result(&mut reader, number, Stage::Semantic, 0).await?;
    drop(reader);
    let differs =
        |result: &cie_sync::StageResult| result.outdated != value && (value || result.is_final);
    if !found.is_some_and(|(_, result)| differs(&result)) {
        return Ok(());
    }
    let mut transaction = project.write_patiently().await?;
    let sql = "UPDATE result SET outdated = ?1 \
               WHERE revision_no = ?2 AND stage = 1 AND (?1 OR final = 1)";
    let query = sqlx::query(sql).bind(value).bind(number);
    query.execute(&mut *transaction).await?;
    Ok(transaction.commit().await?)
}

pub async fn empty_log(project: &Project, wait: Duration) -> Result<Log> {
    let mut file = project.paths().database.clone().into_os_string();
    file.push("-wal");
    let size = || match std::fs::metadata(&file) {
        Ok(data) => Ok(data.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    };
    if !wait.is_zero() && size()? > 0 {
        // Waits as long as this connection waits for anything.
        let mut connection = project.connect(wait).await?;
        let query = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)");
        let done = query.fetch_all(&mut connection).await;
        connection.close().await?;
        done?;
    }
    let bytes = size()?;
    Ok(Log {
        is_empty: bytes == 0,
        bytes,
    })
}
