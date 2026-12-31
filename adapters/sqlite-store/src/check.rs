//! The check of a whole file (ADR 0022, section 12), as far as its tables exist.

use crate::facts::stage_no;
use crate::pack::Place;
use crate::project::{Project, hex};
use crate::revisions::load_files;
use crate::snapshot::load_set;
use crate::{Result, StoreError, events};
use cie_core::{ArtifactId, Stage};
use cie_graph::parse_relationship_kind;
use cie_ingestion::RepositoryId;
use cie_ingestion::ids::{artifact_id, content_hash};
use cie_sync::SET_FORMAT;
use sqlx::{Row, SqliteConnection};

pub async fn check(project: &Project) -> Result<Vec<String>> {
    let mut transaction = project.read().await?;
    let mut found = Vec::new();
    let sql = "PRAGMA integrity_check";
    let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(&mut *transaction).await?;
    found.extend(rows.into_iter().filter(|row| row != "ok"));
    for row in sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut *transaction)
        .await?
    {
        let table: String = row.try_get(0)?;
        found.push(format!("a row of {table} refers to nothing"));
    }

    let numbers: Vec<i64> = sqlx::query_scalar("SELECT content_no FROM content")
        .fetch_all(&mut *transaction)
        .await?;
    for number in numbers {
        let row = sqlx::query("SELECT hash, bytes FROM content WHERE content_no = ?")
            .bind(number)
            .fetch_one(&mut *transaction)
            .await?;
        let hash = hex(row.try_get(0)?);
        if content_hash(row.try_get(1)?) != hash {
            found.push(format!("content {hash} has changed"));
        }
    }

    let sql = "SELECT a.id, a.path, c.hash FROM artifact a LEFT JOIN content c USING (content_no)";
    for row in sqlx::query(sql).fetch_all(&mut *transaction).await? {
        let (id, path) = (hex(row.try_get(0)?), row.try_get::<&str, _>(1)?);
        match row.try_get::<Option<&[u8]>, _>(2)?.map(hex) {
            None => found.push(format!("the content of {path} is missing")),
            Some(hash) => {
                if artifact_id(&project.scope().project_id, path, &hash).as_str() != id {
                    found.push(format!("the file {path} has another identifier"));
                }
            }
        }
    }

    let sql = "SELECT count(*) FROM manifest m \
               WHERE NOT EXISTS (SELECT 1 FROM artifact a WHERE a.artifact_no = m.artifact_no)";
    let missing: i64 = sqlx::query_scalar(sql).fetch_one(&mut *transaction).await?;
    if missing > 0 {
        found.push(format!("{missing} entries of file lists refer to no file"));
    }

    let sql =
        "SELECT r.revision_no, r.id, p.id FROM revision r JOIN repository p USING (repository_no)";
    for row in sqlx::query(sql).fetch_all(&mut *transaction).await? {
        let id = hex(row.try_get(1)?);
        let repository = RepositoryId::from_raw(hex(row.try_get(2)?));
        match load_files(&mut transaction, row.try_get(0)?).await {
            Ok(files) if files.revision_id(&repository).as_str() == id => {}
            Ok(_) => found.push(format!("revision {id} has another file list")),
            Err(error) => found.push(format!("revision {id}: {error}")),
        }
    }

    for (sql, text) in RULES {
        let broken: i64 = sqlx::query_scalar(*sql)
            .fetch_one(&mut *transaction)
            .await?;
        if broken > 0 {
            found.push(format!("{broken} {text}"));
        }
    }
    // Which stage finds which kind stands in CIE's code only.
    let sql = "SELECT DISTINCT k.name, f.stage FROM set_relationship r \
               JOIN kind k USING (kind_no) JOIN fact_set f USING (set_no)";
    for row in sqlx::query(sql).fetch_all(&mut *transaction).await? {
        let kind = parse_relationship_kind(row.try_get(0)?);
        if kind.stage().map(stage_no) != Some(row.try_get(1)?) {
            found.push(format!("{kind} stands in a set of another stage"));
        }
    }
    let sets: Vec<i64> = sqlx::query_scalar("SELECT set_no FROM fact_set WHERE format = ?")
        .bind(SET_FORMAT)
        .fetch_all(&mut *transaction)
        .await?;
    for set in sets {
        if let Err(error) = check_set(&mut transaction, set).await {
            found.push(format!("fact set {set}: {error}"));
        }
    }
    found.extend(events::check(&mut transaction).await?);
    Ok(found)
}

/// Sets that another version of CIE wrote in another format. They are healthy as far as anybody
/// can tell, but answer nothing.
pub async fn older_sets(project: &Project) -> Result<u64> {
    let query = sqlx::query_scalar("SELECT count(*) FROM fact_set WHERE format <> ?");
    let mut transaction = project.read().await?;
    let count: i64 = query.bind(SET_FORMAT).fetch_one(&mut *transaction).await?;
    Ok(count as u64)
}

/// Each counts rows that must not exist.
const RULES: &[(&str, &str)] = &[
    (
        "SELECT count(*) FROM set_relationship r WHERE r.kind_no NOT IN (SELECT kind_no FROM kind)",
        "relationships have an unknown kind",
    ),
    (
        "SELECT count(*) FROM fact_set WHERE artifact_no NOT IN (SELECT artifact_no FROM artifact)",
        "fact sets name no file",
    ),
    (
        "SELECT count(*) FROM (SELECT 1 FROM result r JOIN result_set l USING (result_no) \
         JOIN set_entity s USING (set_no) WHERE r.stage = 0 \
         GROUP BY r.result_no, s.entity_no HAVING count(*) > 1)",
        "entities stand in two sets of one revision",
    ),
    (
        "SELECT count(*) FROM result r JOIN result_set l USING (result_no) \
         JOIN fact_set f USING (set_no) WHERE f.stage <> r.stage",
        "sets belong to another stage than their result",
    ),
    (
        "SELECT count(*) FROM result r JOIN result_set l USING (result_no) \
         JOIN fact_set f USING (set_no) WHERE f.artifact_no IS NOT NULL AND NOT EXISTS \
         (SELECT 1 FROM manifest m WHERE m.revision_no = r.revision_no \
          AND m.artifact_no = f.artifact_no)",
        "sets belong to a file that is not in the revision",
    ),
    (
        "SELECT count(*) FROM result r WHERE r.stage <> 0 AND NOT EXISTS (SELECT 1 FROM result s \
         WHERE s.revision_no = r.revision_no AND s.stage = 0 \
         AND (s.code = r.code OR r.code IS NULL) AND (s.texts = r.texts OR r.texts IS NULL))",
        "results do not fit their syntax result",
    ),
    (
        "WITH known AS (SELECT r.revision_no, s.entity_no FROM result r \
         JOIN result_set l USING (result_no) JOIN set_entity s USING (set_no) WHERE r.stage = 0) \
         SELECT count(*) FROM result r JOIN result_set l USING (result_no) \
         JOIN set_relationship x USING (set_no) \
         WHERE (r.revision_no, x.source_no) NOT IN known \
         OR (r.revision_no, x.target_no) NOT IN known",
        "relationships lead to an entity that is not in the revision",
    ),
    (
        "WITH known AS (SELECT r.revision_no, s.entity_no FROM result r \
         JOIN result_set l USING (result_no) JOIN set_entity s USING (set_no) WHERE r.stage = 0) \
         SELECT count(*) FROM result r JOIN result_set l USING (result_no) \
         JOIN set_chunk c USING (set_no) WHERE (r.revision_no, c.entity_no) NOT IN known",
        "chunks belong to an entity that is not in the revision",
    ),
    (
        "SELECT count(*) FROM set_chunk WHERE text_no NOT IN (SELECT text_no FROM text)",
        "chunks have no text",
    ),
    (
        "SELECT count(*) FROM text t WHERE t.word_count <> \
         (SELECT count(*) FROM text_word w WHERE w.text_no = t.text_no)",
        "texts lack words",
    ),
    (
        "SELECT count(*) FROM text_word WHERE term_no NOT IN (SELECT term_no FROM term)",
        "words of texts are unknown",
    ),
    (
        "SELECT count(*) FROM result \
         WHERE stage = 2 AND space_no NOT IN (SELECT space_no FROM embedding_space)",
        "vector results have an unknown model",
    ),
    (
        "SELECT count(*) FROM result v JOIN result s USING (revision_no) \
         JOIN result_set l ON l.result_no = s.result_no JOIN set_chunk c USING (set_no) \
         WHERE v.stage = 2 AND s.stage = 0 AND NOT EXISTS (SELECT 1 FROM text_vector t \
         WHERE t.text_no = c.text_no AND t.space_no = v.space_no)",
        "chunks of a finished vector stage have no vector",
    ),
    (
        "SELECT count(*) FROM text_vector v JOIN embedding_space s USING (space_no) \
         WHERE length(v.vector) <> 4 * s.dimension",
        "vectors have the wrong size",
    ),
];

/// Reads a set back and compares its hash.
async fn check_set(connection: &mut SqliteConnection, set_no: i64) -> Result<()> {
    let sql = "SELECT f.hash, f.stage, a.id, a.path FROM fact_set f \
               LEFT JOIN artifact a USING (artifact_no) WHERE f.set_no = ?";
    let row = sqlx::query(sql)
        .bind(set_no)
        .fetch_one(&mut *connection)
        .await?;
    let hash = hex(row.try_get(0)?);
    let stage = match row.try_get::<i64, _>(1)? {
        0 => Stage::Syntax,
        _ => Stage::Semantic,
    };
    let place = match row.try_get::<Option<&[u8]>, _>(2)? {
        Some(id) => Some(Place {
            artifact: ArtifactId::from_raw(hex(id)),
            path: row.try_get(3)?,
        }),
        None => None,
    };
    let set = load_set(connection, set_no, place).await?;
    if set.hash(stage) != hash {
        return Err(StoreError::Damaged("its facts have changed".into()));
    }
    Ok(())
}
