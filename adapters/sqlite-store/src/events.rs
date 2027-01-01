//! Notes what changes for the readers of a project (ADR 0023, section 3).
//!
//! Everything that can make another result answer goes through `change`. It looks what answers
//! before and after, so no caller has to know which events its change brings.

use crate::compare::{Sets, entities, files, relationships, sets_of};
use crate::deployments::all_running;
use crate::facts::stage_no;
use crate::project::{Project, bytes, hex, json};
use crate::revisions::now;
use crate::runs::stage_of;
use crate::snapshot::results_with;
use crate::vectors::{active, space_no};
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::{
    Answering, Deployment, DeploymentEvent, Event, EventHistory, EventPosition, RevisionId,
    RevisionRef, Stage, StageEvent, TenantScope,
};
use cie_retrieval::Needed;
use cie_sync::{Events, StoreResult, changed_entities, entity_changes, numbers};
use serde::{Deserialize, Serialize};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, HashMap};

/// More entities than this are only counted.
const MAX_LISTED: usize = 10_000;
/// Events that one question returns at most. Each can be as long as `MAX_LISTED` allows.
const MAX_EVENTS: u32 = 1_000;

const STAGES: [Stage; 3] = [Stage::Syntax, Stage::Semantic, Stage::Vectors];

/// The numbers in this program's code.
fn own_numbers() -> Result<String> {
    json(&STAGES.map(numbers))
}

/// Those of the CIE that runs the stages. Another program may have others in its code, but
/// events must not depend on who writes them.
pub async fn stored_numbers(connection: &mut SqliteConnection) -> Result<[String; 3]> {
    let query = sqlx::query_scalar("SELECT numbers FROM project");
    let text: String = query.fetch_one(connection).await?;
    serde_json::from_str(&text)
        .map_err(|error| StoreError::Damaged(format!("the numbers of the project: {error}")))
}

/// Forgets all events, because nothing leads from the old answers to the new ones.
pub async fn begin_anew(connection: &mut SqliteConnection) -> Result<()> {
    for sql in [
        "DELETE FROM event",
        "DELETE FROM sqlite_sequence WHERE name = 'event'",
        "UPDATE project SET event_generation = randomblob(32)",
    ] {
        sqlx::query(sql).execute(&mut *connection).await?;
    }
    let query = sqlx::query("UPDATE project SET numbers = ?").bind(own_numbers()?);
    query.execute(connection).await?;
    Ok(())
}

/// Whether results of this program answer in the project. Else it needs `begin_anew` before it
/// may run stages.
pub async fn has_own_numbers(connection: &mut SqliteConnection) -> Result<bool> {
    let query = sqlx::query_scalar("SELECT numbers FROM project");
    let stored: String = query.fetch_one(connection).await?;
    Ok(stored == own_numbers()?)
}

/// What answers for one stage of a reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Answer {
    revision: i64,
    /// The model of a vector stage, else 0.
    space: i64,
    /// Only one computation has this number, so its facts are always the same.
    run: i64,
}

#[derive(Debug)]
struct Found {
    answer: Answer,
    id: RevisionId,
    result: i64,
}

async fn answering(
    transaction: &mut Transaction<'static, Sqlite>,
    reference: &str,
    stage: Stage,
    numbers: &[String; 3],
) -> Result<Option<Found>> {
    let mut needed = Needed {
        semantic: stage == Stage::Semantic,
        vectors: None,
    };
    let mut space = 0;
    if stage == Stage::Vectors {
        let Some(model) = active(transaction).await? else {
            return Ok(None);
        };
        space = space_no(transaction, &model).await?.unwrap_or_default();
        needed.vectors = Some(model);
    }
    // Mostly the first one answers.
    let mut above = i64::MAX;
    loop {
        let sql = "SELECT m.number, m.revision_no, r.id, x.run_no, x.result_no \
                   FROM reference_move m JOIN revision r USING (revision_no) \
                   JOIN result x USING (revision_no) WHERE m.reference = ? AND m.number < ? \
                   AND x.stage = ? AND x.space_no = ? ORDER BY m.number DESC LIMIT 1";
        let row = sqlx::query(sql)
            .bind(reference)
            .bind(above)
            .bind(stage_no(stage))
            .bind(space)
            .fetch_optional(&mut **transaction)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let revision = row.try_get(1)?;
        let of = |stage| numbers[stage_no(stage) as usize].clone();
        if results_with(transaction, revision, &needed, of)
            .await?
            .is_ok()
        {
            return Ok(Some(Found {
                id: RevisionId::from_raw(hex(row.try_get(2)?)),
                result: row.try_get(4)?,
                answer: Answer {
                    revision,
                    space,
                    run: row.try_get(3)?,
                },
            }));
        }
        above = row.try_get(0)?;
    }
}

/// Which references a change can concern.
pub enum Concerned {
    Reference(RevisionRef),
    /// All that ever stood for this revision.
    Revision(RevisionId),
    All,
}

impl Concerned {
    async fn references(&self, connection: &mut SqliteConnection) -> Result<Vec<String>> {
        let revision = match self {
            Self::Reference(reference) => return Ok(vec![reference.to_string()]),
            Self::Revision(revision) => Some(bytes(revision.as_str())?),
            Self::All => None,
        };
        let sql = "SELECT DISTINCT m.reference FROM reference_move m \
                   JOIN revision r USING (revision_no) \
                   WHERE ?1 IS NULL OR r.id = ?1 ORDER BY m.reference";
        let query = sqlx::query_scalar(sql).bind(revision);
        Ok(query.fetch_all(connection).await?)
    }
}

/// A change to the project file. It can run more than once, but only the last time counts.
#[async_trait]
pub trait Change: Sync {
    type Out: Send;

    fn concerned(&self) -> Concerned;

    /// Whether its caller would rather wait for minutes than give up.
    fn is_patient(&self) -> bool;

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<Self::Out>;
}

/// Another answer than before.
struct Moved {
    reference: String,
    stage: Stage,
    before: Option<Found>,
    after: Option<Found>,
    /// Of `after`. Read at once, because the result is stored only if everything is.
    sets: Sets,
}

/// All that the list of an event depends on.
type Key = (Stage, Option<Answer>, Option<i64>, Sets);

impl Moved {
    fn key(&self) -> Key {
        let before = self.before.as_ref().map(|found| found.answer.clone());
        let after = self.after.as_ref().map(|found| found.answer.revision);
        (self.stage, before, after, self.sets.clone())
    }
}

/// What an event says besides who it is about.
struct List {
    files: Option<i64>,
    count: i64,
    entities: Option<String>,
}

/// `None` if nothing is different, as after a forced run that found the same.
async fn compare(
    connection: &mut SqliteConnection,
    moved: &Moved,
    before: &Sets,
) -> Result<Option<List>> {
    let revisions = [&moved.before, &moved.after];
    let revisions = revisions.map(|found| found.as_ref().map(|found| found.answer.revision));
    if revisions[0] == revisions[1] && *before == moved.sets {
        return Ok(None);
    }
    let sides = [before, &moved.sets];
    let is_syntax = moved.stage == Stage::Syntax;
    let mut changes = Vec::new();
    let mut number = None;
    if is_syntax {
        number = Some(files(connection, revisions).await?.len() as i64);
        let [older, newer] = entities(connection, sides).await?;
        changes = entity_changes(&older, &newer);
    }
    let relationships = relationships(connection, sides).await?;
    let changed = changed_entities(&changes, &relationships);
    let is_short = changed.len() <= MAX_LISTED;
    Ok(Some(List {
        files: number,
        count: changed.len() as i64,
        entities: is_short.then(|| json(&changed)).transpose()?,
    }))
}

/// Works out the list of an event while others may write. `None` if the result that answered
/// before is no longer there, so that everything has to be looked at again.
async fn prepare(project: &Project, moved: &Moved) -> Result<Option<Option<List>>> {
    let mut transaction = project.read().await?;
    let mut before = Sets::new();
    if let Some(found) = &moved.before {
        let sql = "SELECT count(*) FROM result WHERE result_no = ? AND run_no = ? \
                   AND revision_no = ?";
        let same: i64 = sqlx::query_scalar(sql)
            .bind(found.result)
            .bind(found.answer.run)
            .bind(found.answer.revision)
            .fetch_one(&mut *transaction)
            .await?;
        if same == 0 {
            return Ok(None);
        }
        before = sets_of(&mut transaction, found.result).await?;
    }
    Ok(Some(compare(&mut transaction, moved, &before).await?))
}

async fn insert(connection: &mut SqliteConnection, moved: &Moved, list: &List) -> Result<()> {
    let sql = "INSERT INTO event (time, reference, stage, before, after, files, count, entities) \
               VALUES (?, ?, ?, ?, ?, ?, ?, ?)";
    let id = |found: &Option<Found>| {
        let id = found.as_ref().map(|found| bytes(found.id.as_str()));
        id.transpose()
    };
    sqlx::query(sql)
        .bind(now())
        .bind(&moved.reference)
        .bind(stage_no(moved.stage))
        .bind(id(&moved.before)?)
        .bind(id(&moved.after)?)
        .bind(list.files)
        .bind(list.count)
        .bind(&list.entities)
        .execute(connection)
        .await?;
    Ok(())
}

/// What the event of a deployment says besides its place.
#[derive(Serialize, Deserialize)]
struct Deployed {
    record: Deployment,
    before: Option<String>,
    after: Option<String>,
}

/// Notes that a deployment is new or known better. `running` are the commits before and now.
pub async fn insert_deployment(
    connection: &mut SqliteConnection,
    deployment: &Deployment,
    running: [Option<String>; 2],
) -> Result<()> {
    let [before, after] = running;
    let text = json(&Deployed {
        record: deployment.clone(),
        before,
        after,
    })?;
    sqlx::query("INSERT INTO event (time, reference, count, deployment) VALUES (?, ?, 0, ?)")
        .bind(now())
        .bind(deployment.report.reference().to_string())
        .bind(text)
        .execute(connection)
        .await?;
    Ok(())
}

fn deployed(text: &str) -> Result<Deployed> {
    serde_json::from_str(text)
        .map_err(|error| StoreError::Damaged(format!("the deployment of an event: {error}")))
}

/// Makes a change and stores its events with it. Comparing can take long, and nobody else could
/// write meanwhile. So the change is made once to see what would answer then, taken back, and
/// made for good once the lists are there. If another program came in between, the lists that no
/// longer fit are worked out again.
pub async fn change<C: Change>(project: &Project, change: &C) -> Result<C::Out> {
    let mut lists: HashMap<Key, Option<List>> = HashMap::new();
    loop {
        let mut transaction = match change.is_patient() {
            true => project.write_patiently().await?,
            false => project.write().await?,
        };
        let numbers = stored_numbers(&mut transaction).await?;
        let references = change.concerned().references(&mut transaction).await?;
        let mut before = Vec::new();
        for reference in references {
            for stage in STAGES {
                let found = answering(&mut transaction, &reference, stage, &numbers).await?;
                before.push((reference.clone(), stage, found));
            }
        }
        let out = change.make(&mut transaction).await?;
        let mut all = Vec::new();
        for (reference, stage, before) in before {
            let after = answering(&mut transaction, &reference, stage, &numbers).await?;
            let is_same = match (&before, &after) {
                (Some(before), Some(after)) if stage == Stage::Vectors => {
                    let key = |found: &Found| (found.answer.revision, found.answer.space);
                    key(before) == key(after)
                }
                (before, after) => {
                    let key = |found: &Option<Found>| found.as_ref().map(|f| f.answer.clone());
                    key(before) == key(after)
                }
            };
            if is_same {
                continue;
            }
            let mut sets = Sets::new();
            if let (Some(after), true) = (&after, stage != Stage::Vectors) {
                sets = sets_of(&mut transaction, after.result).await?;
            }
            all.push(Moved {
                reference,
                stage,
                before,
                after,
                sets,
            });
        }
        // The vector stage lists nothing, so there is nothing to work out.
        let listed = all.iter().filter(|moved| moved.stage != Stage::Vectors);
        let missing: Vec<&Moved> = listed.filter(|m| !lists.contains_key(&m.key())).collect();
        if missing.is_empty() {
            let nothing = Some(List {
                files: None,
                count: 0,
                entities: Some("[]".into()),
            });
            for moved in &all {
                let list = match moved.stage {
                    Stage::Vectors => &nothing,
                    _ => &lists[&moved.key()],
                };
                if let Some(list) = list {
                    insert(&mut transaction, moved, list).await?;
                }
            }
            transaction.commit().await?;
            return Ok(out);
        }
        transaction.rollback().await?;
        for moved in missing {
            // Two references often move together.
            if lists.contains_key(&moved.key()) {
                continue;
            }
            match prepare(project, moved).await? {
                Some(list) => lists.insert(moved.key(), list),
                None => break,
            };
        }
    }
}

fn reference(text: &str) -> Result<RevisionRef> {
    let damaged = |_| StoreError::Damaged(format!("the reference {text}"));
    text.parse().map_err(damaged)
}

/// What answers now, for all references.
async fn position(transaction: &mut Transaction<'static, Sqlite>) -> Result<EventPosition> {
    let numbers = stored_numbers(transaction).await?;
    let mut answers = Vec::new();
    for name in Concerned::All.references(transaction).await? {
        for stage in STAGES {
            if let Some(found) = answering(transaction, &name, stage, &numbers).await? {
                answers.push(Answering {
                    reference: reference(&name)?,
                    stage,
                    revision: found.id,
                });
            }
        }
    }
    let (generation, number) = newest(transaction).await?;
    Ok(EventPosition {
        generation,
        number: number as u64,
        answers,
        running: all_running(transaction).await?,
    })
}

/// The generation, and the number of the newest event there ever was in it.
async fn newest(connection: &mut SqliteConnection) -> Result<(String, i64)> {
    let sql = "SELECT event_generation, \
               coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'event'), 0) FROM project";
    let row = sqlx::query(sql).fetch_one(connection).await?;
    Ok((hex(row.try_get(0)?), row.try_get(1)?))
}

async fn after(
    connection: &mut SqliteConnection,
    generation: &str,
    number: u64,
    limit: u32,
) -> Result<EventHistory> {
    let (present, last) = newest(connection).await?;
    let number = i64::try_from(number).unwrap_or(i64::MAX);
    if present != generation || number > last {
        return Ok(EventHistory::NotAvailable);
    }
    if number == last {
        return Ok(EventHistory::Events(Vec::new()));
    }
    let sql = "SELECT number, time, reference, stage, before, after, files, count, entities, \
               deployment FROM event WHERE number > ? ORDER BY number LIMIT ?";
    let rows = sqlx::query(sql)
        .bind(number)
        .bind(limit.clamp(1, MAX_EVENTS))
        .fetch_all(connection)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    let revision = |id: Option<&[u8]>| id.map(|id| RevisionId::from_raw(hex(id)));
    for row in rows {
        let number = row.try_get::<i64, _>(0)? as u64;
        let (time, reference) = (row.try_get(1)?, reference(row.try_get(2)?)?);
        if let Some(text) = row.try_get(9)? {
            let Deployed {
                record: deployment,
                before,
                after,
            } = deployed(text)?;
            out.push(Event::Deployment(DeploymentEvent {
                number,
                time,
                reference,
                deployment,
                before,
                after,
            }));
            continue;
        }
        let entities = row.try_get::<Option<&str>, _>(8)?.map(serde_json::from_str);
        let entities = entities
            .transpose()
            .map_err(|error| StoreError::Damaged(format!("the entities of an event: {error}")))?;
        out.push(Event::Stage(StageEvent {
            number,
            time,
            reference,
            stage: stage_of(row.try_get(3)?)?,
            before: revision(row.try_get(4)?),
            after: revision(row.try_get(5)?),
            files: row.try_get::<Option<i64>, _>(6)?.map(|files| files as u64),
            count: row.try_get::<i64, _>(7)? as u64,
            entities,
        }));
    }
    // The oldest ones go first, so only the next one can be missing.
    match out.first() {
        Some(event) if event.number() == number as u64 + 1 => Ok(EventHistory::Events(out)),
        _ => Ok(EventHistory::NotAvailable),
    }
}

/// Where events do not lead to what answers now, or where one is missing.
pub async fn check(transaction: &mut Transaction<'static, Sqlite>) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let sql = "SELECT count(*), coalesce(min(number), 0), coalesce(max(number), 0) FROM event";
    let (count, first, last): (i64, i64, i64) =
        sqlx::query_as(sql).fetch_one(&mut **transaction).await?;
    let (_, newest) = newest(transaction).await?;
    if count > 0 && (count != last - first + 1 || last != newest) {
        found.push("events are missing".to_owned());
    }
    let sql = "SELECT reference, stage, after, before, \
               lag(after) OVER w, lag(number) OVER w, lead(number) OVER w \
               FROM event WHERE stage IS NOT NULL WINDOW w AS (PARTITION BY reference, stage ORDER BY number)";
    let rows = sqlx::query(sql).fetch_all(&mut **transaction).await?;
    let numbers = stored_numbers(transaction).await?;
    for row in rows {
        let (name, stage): (String, i64) = (row.try_get(0)?, row.try_get(1)?);
        let id = |at: usize| Ok::<_, StoreError>(row.try_get::<Option<&[u8]>, _>(at)?.map(hex));
        if row.try_get::<Option<i64>, _>(5)?.is_some() && id(3)? != id(4)? {
            found.push(format!(
                "an event of {name} does not begin where the last one ended"
            ));
        }
        if row.try_get::<Option<i64>, _>(6)?.is_none() {
            let now = answering(transaction, &name, stage_of(stage)?, &numbers).await?;
            if now.map(|now| now.id.as_str().to_owned()) != id(2)? {
                found.push(format!(
                    "the events of {name} do not lead to what answers now"
                ));
            }
        }
    }
    let sql = "SELECT reference, deployment FROM event WHERE deployment IS NOT NULL \
               ORDER BY number";
    let mut last: BTreeMap<String, Option<String>> = BTreeMap::new();
    for row in sqlx::query(sql).fetch_all(&mut **transaction).await? {
        let event = deployed(row.try_get(1)?)?;
        let name: String = row.try_get(0)?;
        if last.get(&name).is_some_and(|last| *last != event.before) {
            found.push(format!(
                "an event of {name} does not begin where the last one ended"
            ));
        }
        last.insert(name, event.after);
    }
    let now = all_running(transaction).await?;
    for (name, commit) in last {
        let now = now.iter().find(|now| now.reference.to_string() == name);
        if now.map(|now| &now.commit) != commit.as_ref() {
            found.push(format!("the events of {name} do not lead to what runs now"));
        }
    }
    Ok(found)
}

#[async_trait]
impl Events for SqliteStore {
    async fn event_position(&self, scope: &TenantScope) -> StoreResult<EventPosition> {
        let project = self.project(scope, false).await?;
        Ok(position(&mut project.read().await?).await?)
    }

    async fn events_after(
        &self,
        scope: &TenantScope,
        generation: &str,
        number: u64,
        limit: u32,
    ) -> StoreResult<EventHistory> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        Ok(after(&mut transaction, generation, number, limit).await?)
    }
}
