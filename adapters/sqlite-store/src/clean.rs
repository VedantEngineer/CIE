//! Removes what nothing needs any more (ADR 0022, section 9).
//!
//! Each kind is searched in a read transaction, which disturbs nobody. Short write transactions
//! then delete one item after the other, and look at each once more, because another program may
//! have begun to use it. The preview makes the same searches, but passes on what would be gone.

use crate::events::{Change, Concerned, change, stored_numbers};
use crate::facts::stage_no;
use crate::project::{Project, hex, json};
use crate::snapshot::results_with;
use crate::vectors::known_space;
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::{RevisionId, RevisionRef, Stage, TenantScope};
use cie_indexing::SpaceId;
use cie_retrieval::Needed;
use cie_sync::{Cleaned, Cleaner, Keep, Lead, StoreResult};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long a write transaction may go on before it ends, and how long others then have.
const TURN: Duration = Duration::from_millis(100);

/// How to find the items of one kind that nothing uses, and how to delete one of them if that is
/// still so. A search takes the lists of what would be gone already: ?1 revisions, ?2 sets,
/// ?3 texts, ?4 files. It gives numbers; deleting gives the bytes of a content, else 0.
struct Kind {
    find: &'static str,
    delete: &'static str,
}

const RUNS: Kind = Kind {
    find: "SELECT run_no FROM run n WHERE NOT EXISTS (SELECT 1 FROM result r \
           WHERE r.run_no = n.run_no \
           AND r.revision_no NOT IN (SELECT value FROM json_each(?1)))",
    delete: "DELETE FROM run WHERE run_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM result r WHERE r.run_no = ?1) RETURNING 0",
};

const SETS: Kind = Kind {
    find: "SELECT set_no FROM fact_set f WHERE NOT EXISTS (SELECT 1 FROM result_set l \
           JOIN result r USING (result_no) WHERE l.set_no = f.set_no \
           AND r.revision_no NOT IN (SELECT value FROM json_each(?1)))",
    delete: "DELETE FROM fact_set WHERE set_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM result_set l WHERE l.set_no = ?1) RETURNING 0",
};

const TEXTS: Kind = Kind {
    find: "SELECT text_no FROM text t WHERE NOT EXISTS (SELECT 1 FROM set_chunk c \
           WHERE c.text_no = t.text_no AND c.set_no NOT IN (SELECT value FROM json_each(?2)))",
    delete: "DELETE FROM text WHERE text_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM set_chunk c WHERE c.text_no = ?1) RETURNING 0",
};

const WORDS: Kind = Kind {
    find: "SELECT term_no FROM term t WHERE NOT EXISTS (SELECT 1 FROM text_word w \
           WHERE w.term_no = t.term_no \
           AND w.text_no NOT IN (SELECT value FROM json_each(?3)))",
    delete: "DELETE FROM term WHERE term_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM text_word w WHERE w.term_no = ?1) RETURNING 0",
};

/// Only the program that runs the stages stores chunks, and it does not do so meanwhile. So the
/// search is enough for them, and they need no index.
const ENTITIES: Kind = Kind {
    find: "WITH gone AS MATERIALIZED (SELECT value FROM json_each(?2)) \
           SELECT entity_no FROM entity e WHERE NOT EXISTS (SELECT 1 FROM set_entity s \
           WHERE s.entity_no = e.entity_no AND s.set_no NOT IN gone) \
           AND NOT EXISTS (SELECT 1 FROM set_relationship r \
           WHERE r.source_no = e.entity_no AND r.set_no NOT IN gone) \
           AND NOT EXISTS (SELECT 1 FROM set_relationship r \
           WHERE r.target_no = e.entity_no AND r.set_no NOT IN gone) \
           AND NOT EXISTS (SELECT 1 FROM set_symbol y \
           WHERE y.entity_no = e.entity_no AND y.set_no NOT IN gone) \
           AND e.entity_no NOT IN (SELECT entity_no FROM set_chunk WHERE set_no NOT IN gone)",
    delete: "DELETE FROM entity WHERE entity_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM set_entity s WHERE s.entity_no = ?1) \
             AND NOT EXISTS (SELECT 1 FROM set_relationship r WHERE r.source_no = ?1) \
             AND NOT EXISTS (SELECT 1 FROM set_relationship r WHERE r.target_no = ?1) \
             AND NOT EXISTS (SELECT 1 FROM set_symbol y WHERE y.entity_no = ?1) RETURNING 0",
};

/// Lists of files have no index by file, because they are very long. But a list never changes,
/// so only those of revisions that came after the search can name one more. ?2 is the highest
/// number of a revision at that time.
const FILES: Kind = Kind {
    find: "SELECT artifact_no FROM artifact a WHERE a.artifact_no NOT IN \
           (SELECT artifact_no FROM manifest \
            WHERE revision_no NOT IN (SELECT value FROM json_each(?1))) \
           AND NOT EXISTS (SELECT 1 FROM fact_set f WHERE f.artifact_no = a.artifact_no \
           AND f.set_no NOT IN (SELECT value FROM json_each(?2)))",
    delete: "DELETE FROM artifact WHERE artifact_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM revision r JOIN manifest m USING (revision_no) \
             WHERE r.revision_no > ?2 AND m.artifact_no = ?1) \
             AND NOT EXISTS (SELECT 1 FROM fact_set f WHERE f.artifact_no = ?1) RETURNING 0",
};

const CONTENTS: Kind = Kind {
    find: "SELECT content_no FROM content c WHERE NOT EXISTS (SELECT 1 FROM artifact a \
           WHERE a.content_no = c.content_no \
           AND a.artifact_no NOT IN (SELECT value FROM json_each(?4)))",
    delete: "DELETE FROM content WHERE content_no = ?1 \
             AND NOT EXISTS (SELECT 1 FROM artifact a WHERE a.content_no = ?1) \
             RETURNING length(bytes)",
};

/// The oldest events go first, so that no reader finds a gap.
const EVENTS: Kind = Kind {
    find: "SELECT number FROM event WHERE number < coalesce( \
           (SELECT min(number) FROM event WHERE time >= ?1), 9223372036854775807) \
           ORDER BY number",
    delete: "DELETE FROM event WHERE number = ?1 RETURNING 0",
};

/// Numbers of what would be gone already, as JSON.
struct Gone {
    revisions: String,
    sets: String,
    texts: String,
    files: String,
}

impl Default for Gone {
    fn default() -> Self {
        let nothing = || "[]".to_owned();
        Self {
            revisions: nothing(),
            sets: nothing(),
            texts: nothing(),
            files: nothing(),
        }
    }
}

async fn find(connection: &mut SqliteConnection, kind: &Kind, gone: &Gone) -> Result<Vec<i64>> {
    let query = sqlx::query_scalar(kind.find)
        .bind(&gone.revisions)
        .bind(&gone.sets)
        .bind(&gone.texts)
        .bind(&gone.files);
    Ok(query.fetch_all(connection).await?)
}

fn before(now: i64, age: Duration) -> i64 {
    now.saturating_sub(i64::try_from(age.as_millis()).unwrap_or(i64::MAX))
}

/// What a workspace once stood for and does not need any more, as numbers of its moves.
async fn stale_moves(
    transaction: &mut Transaction<'static, Sqlite>,
    reference: &str,
    keep: &Keep,
) -> Result<BTreeSet<i64>> {
    struct Move {
        number: i64,
        revision: i64,
    }
    let left_before = before(keep.now, keep.saved);
    let sql = "SELECT number, revision_no, saved, base, left_at FROM reference_move \
               WHERE reference = ? ORDER BY number DESC";
    let rows = sqlx::query(sql).bind(reference);
    let rows = rows.fetch_all(&mut **transaction).await?;
    let mut moves = Vec::with_capacity(rows.len());
    let mut kept = BTreeSet::new();
    let (mut has_saved, mut has_base) = (false, false);
    for row in &rows {
        let number = row.try_get(0)?;
        moves.push(Move {
            number,
            revision: row.try_get(1)?,
        });
        let (saved, base): (bool, bool) = (row.try_get(2)?, row.try_get(3)?);
        let left: Option<i64> = row.try_get(4)?;
        let is_recent = saved && left.is_none_or(|left| left >= left_before);
        let is_newest = moves.len() == 1 || saved && !has_saved || base && !has_base;
        if is_recent || is_newest {
            kept.insert(number);
        }
        has_saved |= saved;
        has_base |= base;
    }

    // Whatever a question can need: with and without calls, and with the vectors of any model.
    let numbers = stored_numbers(transaction).await?;
    let sql = "SELECT DISTINCT r.revision_no, r.stage, r.space_no FROM result r \
               JOIN reference_move m USING (revision_no) WHERE m.reference = ?";
    let query = sqlx::query_as(sql).bind(reference);
    let results: Vec<(i64, i64, i64)> = query.fetch_all(&mut **transaction).await?;
    let results: BTreeSet<_> = results.into_iter().collect();
    let sql = "SELECT id, space_no FROM embedding_space";
    let models: Vec<(String, i64)> = sqlx::query_as(sql).fetch_all(&mut **transaction).await?;
    let models = models.into_iter().map(|(id, no)| Some((SpaceId(id), no)));
    for model in std::iter::once(None).chain(models) {
        for semantic in [false, true] {
            let mut stages = vec![(stage_no(Stage::Syntax), 0)];
            stages.extend(semantic.then(|| (stage_no(Stage::Semantic), 0)));
            stages.extend(model.iter().map(|(_, no)| (stage_no(Stage::Vectors), *no)));
            let needed = Needed {
                semantic,
                vectors: model.as_ref().map(|(id, _)| id.clone()),
            };
            for one in &moves {
                let has = |(stage, space): &(i64, i64)| {
                    let result = (one.revision, *stage, *space);
                    results.contains(&result)
                };
                let of = |stage| numbers[stage_no(stage) as usize].clone();
                if stages.iter().all(has)
                    && results_with(transaction, one.revision, &needed, of)
                        .await?
                        .is_ok()
                {
                    kept.insert(one.number);
                    break;
                }
            }
        }
    }
    // A state that was typed and then saved has two moves, and its age counts from the first.
    for pair in moves.windows(2) {
        let [later, earlier] = pair else { continue };
        let is_same = later.revision == earlier.revision && later.number == earlier.number + 1;
        if is_same && kept.contains(&later.number) {
            kept.insert(earlier.number);
        }
    }
    let all = moves.iter().map(|one| one.number);
    Ok(all.filter(|number| !kept.contains(number)).collect())
}

async fn all_stale_moves(
    transaction: &mut Transaction<'static, Sqlite>,
    keep: &Keep,
) -> Result<BTreeMap<String, BTreeSet<i64>>> {
    let sql = "SELECT DISTINCT reference FROM reference_move WHERE reference LIKE 'workspace:%'";
    let query = sqlx::query_scalar(sql);
    let references: Vec<String> = query.fetch_all(&mut **transaction).await?;
    let mut out = BTreeMap::new();
    for reference in references {
        let stale = stale_moves(transaction, &reference, keep).await?;
        if !stale.is_empty() {
            out.insert(reference, stale);
        }
    }
    Ok(out)
}

/// Revisions for which nothing stands once these moves are gone.
async fn unused_revisions(
    connection: &mut SqliteConnection,
    stale: &BTreeMap<String, BTreeSet<i64>>,
) -> Result<BTreeMap<i64, RevisionId>> {
    let sql = "SELECT revision_no, id FROM revision r WHERE NOT EXISTS \
               (SELECT 1 FROM attempt a WHERE a.revision_no = r.revision_no AND a.state = 1)";
    let mut out = BTreeMap::new();
    for row in sqlx::query(sql).fetch_all(&mut *connection).await? {
        let id = RevisionId::from_raw(hex(row.try_get(1)?));
        out.insert(row.try_get(0)?, id);
    }
    let sql = "SELECT reference, number, revision_no FROM reference_move";
    let moves: Vec<(String, i64, i64)> = sqlx::query_as(sql).fetch_all(connection).await?;
    for (reference, number, revision) in moves {
        let is_stale = stale
            .get(&reference)
            .is_some_and(|all| all.contains(&number));
        if !is_stale {
            out.remove(&revision);
        }
    }
    Ok(out)
}

async fn old_events(connection: &mut SqliteConnection, keep: &Keep) -> Result<Vec<i64>> {
    let query = sqlx::query_scalar(EVENTS.find).bind(before(keep.now, keep.events));
    Ok(query.fetch_all(connection).await?)
}

pub async fn preview(project: &Project, keep: &Keep) -> Result<Cleaned> {
    let mut transaction = project.read().await?;
    let events = old_events(&mut transaction, keep).await?.len();
    let stale = all_stale_moves(&mut transaction, keep).await?;
    let revisions = unused_revisions(&mut transaction, &stale).await?;
    let numbers: Vec<i64> = revisions.keys().copied().collect();
    let mut gone = Gone {
        revisions: json(&numbers)?,
        ..Gone::default()
    };
    let runs = find(&mut transaction, &RUNS, &gone).await?.len();
    let sets = find(&mut transaction, &SETS, &gone).await?;
    gone.sets = json(&sets)?;
    let texts = find(&mut transaction, &TEXTS, &gone).await?;
    gone.texts = json(&texts)?;
    let words = find(&mut transaction, &WORDS, &gone).await?.len();
    let entities = find(&mut transaction, &ENTITIES, &gone).await?.len();
    let files = find(&mut transaction, &FILES, &gone).await?;
    gone.files = json(&files)?;
    let contents = find(&mut transaction, &CONTENTS, &gone).await?;
    let sql = "SELECT coalesce(sum(length(bytes)), 0) FROM content \
               WHERE content_no IN (SELECT value FROM json_each(?))";
    let bytes: i64 = sqlx::query_scalar(sql)
        .bind(json(&contents)?)
        .fetch_one(&mut *transaction)
        .await?;
    Ok(Cleaned {
        is_finished: true,
        events: events as u64,
        revisions: revisions.into_values().collect(),
        runs: runs as u64,
        sets: sets.len() as u64,
        texts: texts.len() as u64,
        words: words as u64,
        entities: entities as u64,
        files: files.len() as u64,
        contents: contents.len() as u64,
        content_bytes: bytes as u64,
    })
}

/// Deletes in short transactions, and ends between two of them when it is told to.
struct Broom<'a> {
    project: &'a Project,
    stop: &'a AtomicBool,
    /// Whether a transaction was made already, so that others now have their turn.
    has_written: bool,
}

/// Somebody else needs the time. No error, but it ends everything the same way.
struct Stopped;

type Swept<T> = Result<std::result::Result<T, Stopped>>;

impl Broom<'_> {
    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// False if it has to stop.
    async fn waits(&mut self) -> bool {
        if std::mem::replace(&mut self.has_written, true) {
            let start = Instant::now();
            while !self.is_stopped() && start.elapsed() < TURN {
                tokio::time::sleep(TURN / 10).await;
            }
        }
        !self.is_stopped()
    }

    /// Returns what was deleted, each with its size.
    async fn sweep(
        &mut self,
        delete: &'static str,
        items: &[i64],
        bound: i64,
    ) -> Swept<Vec<(i64, i64)>> {
        let mut out = Vec::new();
        let mut items = items.iter().peekable();
        while items.peek().is_some() {
            if !self.waits().await {
                return Ok(Err(Stopped));
            }
            let mut transaction = self.project.write_patiently().await?;
            let start = Instant::now();
            for item in items.by_ref() {
                let query = sqlx::query_scalar(delete).bind(item).bind(bound);
                let size: Option<i64> = query.fetch_optional(&mut *transaction).await?;
                out.extend(size.map(|size| (*item, size)));
                if start.elapsed() >= TURN {
                    break;
                }
            }
            transaction.commit().await?;
        }
        Ok(Ok(out))
    }

    async fn sweep_moves(&mut self, keep: &Keep) -> Swept<()> {
        let mut reader = self.project.read().await?;
        let references = all_stale_moves(&mut reader, keep).await?.into_keys();
        drop(reader);
        for reference in references {
            let mut is_done = false;
            while !is_done {
                if !self.waits().await {
                    return Ok(Err(Stopped));
                }
                let mut transaction = self.project.write_patiently().await?;
                let start = Instant::now();
                // The workspace may have moved on, or back.
                let stale = stale_moves(&mut transaction, &reference, keep).await?;
                is_done = true;
                for number in stale {
                    let sql = "DELETE FROM reference_move WHERE reference = ? AND number = ?";
                    let query = sqlx::query(sql).bind(&reference).bind(number);
                    query.execute(&mut *transaction).await?;
                    if start.elapsed() >= TURN {
                        is_done = false;
                        break;
                    }
                }
                transaction.commit().await?;
            }
        }
        Ok(Ok(()))
    }

    async fn sweep_kind(&mut self, kind: &Kind) -> Swept<[u64; 2]> {
        if self.is_stopped() {
            return Ok(Err(Stopped));
        }
        let mut reader = self.project.read().await?;
        let items = find(&mut reader, kind, &Gone::default()).await?;
        let sql = "SELECT coalesce(max(revision_no), 0) FROM revision";
        let newest = sqlx::query_scalar(sql).fetch_one(&mut *reader).await?;
        drop(reader);
        let swept = self.sweep(kind.delete, &items, newest).await?;
        Ok(swept.map(|gone| {
            let size: i64 = gone.iter().map(|(_, size)| size).sum();
            [gone.len() as u64, size as u64]
        }))
    }

    async fn clean(&mut self, keep: &Keep, out: &mut Cleaned) -> Swept<()> {
        macro_rules! go_on {
            ($swept:expr) => {
                match $swept.await? {
                    Ok(done) => done,
                    Err(stopped) => return Ok(Err(stopped)),
                }
            };
        }
        let events = old_events(&mut *self.project.read().await?, keep).await?;
        out.events = go_on!(self.sweep(EVENTS.delete, &events, 0)).len() as u64;

        go_on!(self.sweep_moves(keep));
        let mut reader = self.project.read().await?;
        let unused = unused_revisions(&mut reader, &BTreeMap::new()).await?;
        drop(reader);
        // With its list of files, its results and its attempts.
        let delete = "DELETE FROM revision WHERE revision_no = ?1 AND NOT EXISTS \
                      (SELECT 1 FROM reference_move m WHERE m.revision_no = ?1) AND NOT EXISTS \
                      (SELECT 1 FROM attempt a WHERE a.revision_no = ?1 AND a.state = 1) \
                      RETURNING 0";
        let numbers: Vec<i64> = unused.keys().copied().collect();
        let gone = go_on!(self.sweep(delete, &numbers, 0));
        let ids = gone.iter().filter_map(|(number, _)| unused.get(number));
        out.revisions = ids.cloned().collect();

        [out.runs, _] = go_on!(self.sweep_kind(&RUNS));
        [out.sets, _] = go_on!(self.sweep_kind(&SETS));
        [out.texts, _] = go_on!(self.sweep_kind(&TEXTS));
        [out.words, _] = go_on!(self.sweep_kind(&WORDS));
        [out.entities, _] = go_on!(self.sweep_kind(&ENTITIES));
        [out.files, _] = go_on!(self.sweep_kind(&FILES));
        [out.contents, out.content_bytes] = go_on!(self.sweep_kind(&CONTENTS));
        out.is_finished = true;
        Ok(Ok(()))
    }
}

pub async fn clean(project: &Project, keep: &Keep, stop: &AtomicBool) -> Result<Cleaned> {
    let mut out = Cleaned::default();
    let mut broom = Broom {
        project,
        stop,
        has_written: false,
    };
    // If it was stopped, `is_finished` says so.
    let _ = broom.clean(keep, &mut out).await?;
    Ok(out)
}

struct RemoveCommit<'a> {
    commit: &'a RevisionRef,
    sha: &'a str,
}

#[async_trait]
impl Change for RemoveCommit<'_> {
    type Out = bool;

    fn concerned(&self) -> Concerned {
        Concerned::Reference(self.commit.clone())
    }

    fn is_patient(&self) -> bool {
        false
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<bool> {
        let name = self.commit.to_string();
        let sql = "SELECT environment || '/' || service FROM deployment WHERE commit_sha = ? \
                   ORDER BY started DESC LIMIT 1";
        let deployed: Option<String> = sqlx::query_scalar(sql)
            .bind(self.sha)
            .fetch_optional(&mut **transaction)
            .await?;
        if let Some(place) = deployed {
            let message = format!("{name} was deployed at {place}, so it stays");
            return Err(StoreError::Refused(message));
        }
        // A workspace knows only the files of its base. If two commits have them, both stay.
        let sql = "SELECT b.reference FROM reference_move b WHERE b.base = 1 \
                   AND b.reference LIKE 'workspace:%' AND NOT EXISTS \
                   (SELECT 1 FROM reference_move n WHERE n.reference = b.reference \
                    AND n.base = 1 AND n.number > b.number) \
                   AND b.revision_no IN \
                   (SELECT g.revision_no FROM reference_move g WHERE g.reference = ?) LIMIT 1";
        let workspace: Option<String> = sqlx::query_scalar(sql)
            .bind(&name)
            .fetch_optional(&mut **transaction)
            .await?;
        if let Some(workspace) = workspace {
            let message = format!("{workspace} is based on {name}, so it stays");
            return Err(StoreError::Refused(message));
        }
        let sql = "DELETE FROM reference_move WHERE reference = ?";
        let query = sqlx::query(sql).bind(name);
        let gone = query.execute(&mut **transaction).await?.rows_affected();
        Ok(gone > 0)
    }
}

pub async fn remove_commit(project: &Project, commit: &RevisionRef) -> Result<bool> {
    let RevisionRef::Git { sha } = commit else {
        return Err(StoreError::Refused(format!("{commit} is no commit")));
    };
    change(project, &RemoveCommit { commit, sha }).await
}

/// The number of a model that answers no questions.
async fn inactive_space(connection: &mut SqliteConnection, space: &SpaceId) -> Result<i64> {
    let number = known_space(connection, space).await?;
    let sql = "SELECT active FROM embedding_space WHERE space_no = ?";
    let query = sqlx::query_scalar(sql).bind(number);
    if query.fetch_one(connection).await? {
        let message = format!("model {} answers the questions of this project", space.0);
        return Err(StoreError::Refused(message));
    }
    Ok(number)
}

pub async fn remove_model(project: &Project, space: &SpaceId) -> Result<()> {
    // Without results, nobody misses a vector that is gone.
    let results = "DELETE FROM result WHERE stage = 2 AND space_no = ?";
    let mut transaction = project.write().await?;
    let number = inactive_space(&mut transaction, space).await?;
    let query = sqlx::query(results).bind(number);
    query.execute(&mut *transaction).await?;
    transaction.commit().await?;

    let sql = "SELECT vector_no FROM text_vector WHERE space_no = ?";
    let query = sqlx::query_scalar(sql).bind(number);
    let vectors: Vec<i64> = query.fetch_all(&mut *project.read().await?).await?;
    // Unless somebody has made it answer questions meanwhile.
    let delete = "DELETE FROM text_vector WHERE vector_no = ?1 AND space_no = ?2 AND space_no IN \
                  (SELECT space_no FROM embedding_space WHERE active = 0) RETURNING 0";
    let mut broom = Broom {
        project,
        stop: &AtomicBool::new(false),
        has_written: true,
    };
    let _ = broom.sweep(delete, &vectors, number).await?;

    let mut transaction = project.write().await?;
    let number = inactive_space(&mut transaction, space).await?;
    // What a run has stored in between.
    for sql in [
        results,
        "DELETE FROM text_vector WHERE space_no = ?",
        "DELETE FROM embedding_space WHERE space_no = ?",
    ] {
        let query = sqlx::query(sql).bind(number);
        query.execute(&mut *transaction).await?;
    }
    Ok(transaction.commit().await?)
}

/// Writes the whole file anew without its free space.
pub async fn compact(project: &Project) -> Result<()> {
    use sqlx::Connection;
    let mut connection = project.connect(crate::project::PATIENCE).await?;
    let done = sqlx::query("VACUUM").execute(&mut connection).await;
    connection.close().await?;
    done?;
    // The file itself becomes smaller only now. If a question still reads, that happens later.
    crate::runs::empty_log(project, crate::project::PATIENCE).await?;
    Ok(())
}

#[async_trait]
impl Cleaner for SqliteStore {
    async fn preview_cleaning(&self, scope: &TenantScope, keep: &Keep) -> StoreResult<Cleaned> {
        let project = self.project(scope, false).await?;
        Ok(preview(&project, keep).await?)
    }

    async fn clean(
        &self,
        scope: &TenantScope,
        keep: &Keep,
        _lead: &Lead,
        stop: &AtomicBool,
    ) -> StoreResult<Cleaned> {
        let project = self.project(scope, false).await?;
        Ok(clean(&project, keep, stop).await?)
    }

    async fn remove_commit(&self, scope: &TenantScope, commit: &RevisionRef) -> StoreResult<bool> {
        let project = self.project(scope, false).await?;
        Ok(remove_commit(&project, commit).await?)
    }

    async fn remove_model(&self, scope: &TenantScope, space: &SpaceId) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(remove_model(&project, space).await?)
    }
}
