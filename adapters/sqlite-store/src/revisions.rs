//! Contents, complete file lists, and what references stand for.

use crate::project::{Project, bytes, hex};
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::{ArtifactKind, RevisionId, RevisionKind, RevisionRef, TenantScope};
use cie_ingestion::ids::{artifact_id, content_hash};
use cie_ingestion::{
    Acceptance, Accepted, FileEntry, ReferenceMove, RevisionFiles, RevisionStore, SkipReason,
    SkippedFile,
};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

const GENERATED: i64 = 4;
const VENDORED: i64 = 8;

fn label(file: &FileEntry) -> i64 {
    let kind = match file.kind {
        ArtifactKind::SourceFile => 0,
        ArtifactKind::Document => 1,
        ArtifactKind::Configuration => 2,
        ArtifactKind::ExternalRecord => 3,
    };
    kind + i64::from(file.generated) * GENERATED + i64::from(file.vendored) * VENDORED
}

fn entry(path: String, content_hash: String, label: i64) -> FileEntry {
    FileEntry {
        path,
        content_hash,
        kind: match label & 3 {
            0 => ArtifactKind::SourceFile,
            1 => ArtifactKind::Document,
            2 => ArtifactKind::Configuration,
            _ => ArtifactKind::ExternalRecord,
        },
        generated: label & GENERATED != 0,
        vendored: label & VENDORED != 0,
    }
}

async fn content_no(connection: &mut SqliteConnection, hash: &[u8]) -> Result<Option<i64>> {
    let sql = "SELECT content_no FROM content WHERE hash = ?";
    let query = sqlx::query_scalar(sql).bind(hash);
    Ok(query.fetch_optional(connection).await?)
}

async fn insert_content(connection: &mut SqliteConnection, content: &[u8]) -> Result<()> {
    sqlx::query("INSERT INTO content (hash, bytes) VALUES (?, ?) ON CONFLICT DO NOTHING")
        .bind(bytes(&content_hash(content))?)
        .bind(content)
        .execute(connection)
        .await?;
    Ok(())
}

async fn store_contents(project: &Project, contents: &[&[u8]]) -> Result<()> {
    let mut transaction = project.write().await?;
    for content in contents {
        insert_content(&mut transaction, content).await?;
    }
    Ok(transaction.commit().await?)
}

/// The number of a file with this path and content. Its content must be stored or given.
async fn artifact_no(
    connection: &mut SqliteConnection,
    scope: &TenantScope,
    file: &FileEntry,
    contents: &BTreeMap<&str, &[u8]>,
) -> Result<i64> {
    let id = artifact_id(&scope.project_id, &file.path, &file.content_hash);
    let id = bytes(id.as_str())?;
    let sql = "SELECT artifact_no FROM artifact WHERE id = ?";
    let known = sqlx::query_scalar(sql).bind(&id);
    if let Some(number) = known.fetch_optional(&mut *connection).await? {
        return Ok(number);
    }
    let hash = bytes(&file.content_hash)?;
    let mut content = content_no(connection, &hash).await?;
    if let (None, Some(given)) = (content, contents.get(file.content_hash.as_str())) {
        insert_content(connection, given).await?;
        content = content_no(connection, &hash).await?;
    }
    let Some(content) = content else {
        let message = format!("the content of {} was not handed in", file.path);
        return Err(StoreError::Refused(message));
    };
    let sql = "INSERT INTO artifact (id, path, content_no) VALUES (?, ?, ?) RETURNING artifact_no";
    let insert = sqlx::query_scalar(sql)
        .bind(id)
        .bind(&file.path)
        .bind(content);
    Ok(insert.fetch_one(connection).await?)
}

pub(crate) async fn revision_no(
    connection: &mut SqliteConnection,
    id: &RevisionId,
) -> Result<Option<i64>> {
    let sql = "SELECT revision_no FROM revision WHERE id = ?";
    let query = sqlx::query_scalar(sql).bind(bytes(id.as_str())?);
    Ok(query.fetch_optional(connection).await?)
}

async fn repository_name(
    connection: &mut SqliteConnection,
    revision: &RevisionId,
) -> Result<Option<String>> {
    let sql = "SELECT r.name FROM revision v JOIN repository r USING (repository_no) \
               WHERE v.id = ?";
    let query = sqlx::query_scalar(sql).bind(bytes(revision.as_str())?);
    Ok(query.fetch_optional(connection).await?)
}

async fn insert_revision(
    connection: &mut SqliteConnection,
    scope: &TenantScope,
    id: &RevisionId,
    request: &Acceptance,
    contents: &BTreeMap<&str, &[u8]>,
) -> Result<i64> {
    let repository = bytes(request.repository_id.as_str())?;
    sqlx::query(
        "INSERT INTO repository (id, name, source_kind) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(&repository)
    .bind(&request.repository_name)
    .bind(request.source_kind.as_str())
    .execute(&mut *connection)
    .await?;
    let sql = "INSERT INTO revision (id, repository_no) \
               SELECT ?, repository_no FROM repository WHERE id = ? RETURNING revision_no";
    let revision: i64 = sqlx::query_scalar(sql)
        .bind(bytes(id.as_str())?)
        .bind(repository)
        .fetch_one(&mut *connection)
        .await?;
    for file in request.files.files() {
        let artifact = artifact_no(connection, scope, file, contents).await?;
        sqlx::query("INSERT INTO manifest (revision_no, artifact_no, label) VALUES (?, ?, ?)")
            .bind(revision)
            .bind(artifact)
            .bind(label(file))
            .execute(&mut *connection)
            .await?;
    }
    for file in request.files.skipped() {
        sqlx::query("INSERT INTO skipped (revision_no, path, reason) VALUES (?, ?, ?)")
            .bind(revision)
            .bind(&file.path)
            .bind(file.reason.as_str())
            .execute(&mut *connection)
            .await?;
    }
    Ok(revision)
}

/// Milliseconds since 1970.
pub(crate) fn now() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as i64)
}

/// Adds a move only if it says something new.
async fn move_reference(
    connection: &mut SqliteConnection,
    request: &Acceptance,
    revision: i64,
) -> Result<bool> {
    let reference = request.reference.to_string();
    let rules = bytes(&request.rules)?;
    let sql = "SELECT number, revision_no, saved, rules FROM reference_move \
               WHERE reference = ? ORDER BY number DESC LIMIT 1";
    let last = sqlx::query(sql)
        .bind(&reference)
        .fetch_optional(&mut *connection)
        .await?;
    let mut number = 0;
    if let Some(last) = last {
        number = last.try_get::<i64, _>(0)?;
        let same = last.try_get::<i64, _>(1)? == revision
            && last.try_get::<&[u8], _>(3)? == rules.as_slice();
        if same && (last.try_get::<bool, _>(2)? || !request.saved) {
            return Ok(false);
        }
    }
    let sql = "INSERT INTO reference_move (reference, number, revision_no, saved, base, rules, time) \
               VALUES (?, ?, ?, ?, 0, ?, ?)";
    sqlx::query(sql)
        .bind(reference)
        .bind(number + 1)
        .bind(revision)
        .bind(request.saved)
        .bind(rules)
        .bind(now())
        .execute(connection)
        .await?;
    Ok(true)
}

async fn accept(
    project: &Project,
    request: &Acceptance,
    contents: &BTreeMap<&str, &[u8]>,
) -> Result<Accepted> {
    if request.reference.kind() == RevisionKind::Deployment {
        let message = "a deployment names a commit and has no files of its own";
        return Err(StoreError::Refused(message.into()));
    }
    let id = request.files.revision_id(&request.repository_id);
    let mut transaction = project.write().await?;
    let known = revision_no(&mut transaction, &id).await?;
    let revision = match known {
        Some(revision) => revision,
        None => {
            let scope = project.scope();
            insert_revision(&mut transaction, scope, &id, request, contents).await?
        }
    };
    let moved = move_reference(&mut transaction, request, revision).await?;
    transaction.commit().await?;
    Ok(Accepted {
        revision_id: id,
        created: known.is_none(),
        moved,
    })
}

pub(crate) async fn load_files(
    connection: &mut SqliteConnection,
    revision: i64,
) -> Result<RevisionFiles> {
    let sql = "SELECT a.path, c.hash, m.label FROM manifest m \
               JOIN artifact a USING (artifact_no) JOIN content c USING (content_no) \
               WHERE m.revision_no = ?";
    let rows = sqlx::query(sql)
        .bind(revision)
        .fetch_all(&mut *connection)
        .await?;
    let mut files = Vec::with_capacity(rows.len());
    for row in rows {
        let hash = hex(row.try_get(1)?);
        files.push(entry(row.try_get(0)?, hash, row.try_get(2)?));
    }
    let rows = sqlx::query("SELECT path, reason FROM skipped WHERE revision_no = ?")
        .bind(revision)
        .fetch_all(connection)
        .await?;
    let mut skipped = Vec::with_capacity(rows.len());
    for row in rows {
        let reason = match row.try_get(1)? {
            "secret_path" => SkipReason::SecretPath,
            _ => SkipReason::TooLarge,
        };
        let path = row.try_get(0)?;
        skipped.push(SkippedFile { path, reason });
    }
    let files = RevisionFiles::new(files, skipped);
    files.map_err(|error| StoreError::Damaged(error.to_string()))
}

async fn moves(project: &Project, reference: &RevisionRef) -> Result<Vec<ReferenceMove>> {
    let mut transaction = project.read().await?;
    let sql = "SELECT m.number, r.id, m.saved, m.rules FROM reference_move m \
               JOIN revision r USING (revision_no) WHERE m.reference = ? ORDER BY m.number";
    let rows = sqlx::query(sql)
        .bind(reference.to_string())
        .fetch_all(&mut *transaction)
        .await?;
    let read = |row: &sqlx::sqlite::SqliteRow| {
        Ok(ReferenceMove {
            number: row.try_get::<i64, _>(0)? as u64,
            revision_id: RevisionId::from_raw(hex(row.try_get(1)?)),
            saved: row.try_get(2)?,
            rules: hex(row.try_get(3)?),
        })
    };
    rows.iter().map(read).collect()
}

async fn content(project: &Project, hash: &str) -> Result<Vec<u8>> {
    let mut transaction = project.read().await?;
    let sql = "SELECT bytes FROM content WHERE hash = ?";
    let found: Option<Vec<u8>> = sqlx::query_scalar(sql)
        .bind(bytes(hash)?)
        .fetch_optional(&mut *transaction)
        .await?;
    match found {
        Some(content) if content_hash(&content) == hash => Ok(content),
        Some(_) => Err(StoreError::Damaged(format!("content {hash} has changed"))),
        None => Err(StoreError::Damaged(format!("content {hash} is missing"))),
    }
}

#[async_trait]
impl RevisionStore for SqliteStore {
    async fn store_contents(
        &self,
        scope: &TenantScope,
        contents: &[&[u8]],
    ) -> cie_ingestion::Result<()> {
        let project = self.project(scope, true).await?;
        Ok(store_contents(&project, contents).await?)
    }

    async fn accept(
        &self,
        scope: &TenantScope,
        request: &Acceptance,
        contents: &BTreeMap<&str, &[u8]>,
    ) -> cie_ingestion::Result<Accepted> {
        let project = self.project(scope, true).await?;
        Ok(accept(&project, request, contents).await?)
    }

    async fn moves(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> cie_ingestion::Result<Vec<ReferenceMove>> {
        let project = self.project(scope, false).await?;
        Ok(moves(&project, reference).await?)
    }

    async fn files(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> cie_ingestion::Result<Option<RevisionFiles>> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        match revision_no(&mut transaction, revision).await? {
            Some(number) => Ok(Some(load_files(&mut transaction, number).await?)),
            None => Ok(None),
        }
    }

    async fn repository_name(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> cie_ingestion::Result<Option<String>> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        Ok(repository_name(&mut transaction, revision).await?)
    }

    async fn content(&self, scope: &TenantScope, hash: &str) -> cie_ingestion::Result<Vec<u8>> {
        let project = self.project(scope, false).await?;
        Ok(content(&project, hash).await?)
    }
}
