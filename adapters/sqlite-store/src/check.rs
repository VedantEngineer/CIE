//! The check of a whole file (ADR 0022, section 12), as far as its tables exist.

use crate::Result;
use crate::project::{Project, hex};
use crate::revisions::load_files;
use cie_ingestion::RepositoryId;
use cie_ingestion::ids::{artifact_id, content_hash};
use sqlx::Row;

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
    Ok(found)
}
