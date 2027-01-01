//! The models of a project, the vectors of its texts, and finished vector stages.

use crate::events::{Change, Concerned, change};
use crate::facts::{insert_result, known_revision, load_result};
use crate::project::{Project, bytes, hex};
use crate::revisions::revision_no;
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::{ChunkId, RevisionId, Stage, TenantScope};
use cie_indexing::{
    Embedding, EmbeddingProvider, SPLITTER_NUMBER, SpaceId, SpaceStatus, VectorStore,
};
use cie_sync::StageResult;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

/// The number of a model that was enabled for the project.
pub async fn space_no(connection: &mut SqliteConnection, space: &SpaceId) -> Result<Option<i64>> {
    let sql = "SELECT space_no FROM embedding_space WHERE id = ?";
    let query = sqlx::query_scalar(sql).bind(&space.0);
    Ok(query.fetch_optional(connection).await?)
}

pub async fn known_space(connection: &mut SqliteConnection, space: &SpaceId) -> Result<i64> {
    let number = space_no(connection, space).await?;
    number.ok_or_else(|| {
        StoreError::Refused(format!("model {} is not enabled for this project", space.0))
    })
}

pub async fn enable(project: &Project, embedder: &dyn EmbeddingProvider) -> Result<()> {
    let sql = "INSERT INTO embedding_space (id, model, dimension, active) VALUES (?, ?, ?, 0) \
               ON CONFLICT DO NOTHING";
    let mut transaction = project.write().await?;
    sqlx::query(sql)
        .bind(embedder.space().0)
        .bind(embedder.model())
        .bind(embedder.dimension() as i64)
        .execute(&mut *transaction)
        .await?;
    Ok(transaction.commit().await?)
}

struct Activate<'a>(&'a SpaceId);

#[async_trait]
impl Change for Activate<'_> {
    type Out = ();

    fn concerned(&self) -> Concerned {
        Concerned::All
    }

    fn is_patient(&self) -> bool {
        false
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<()> {
        let number = known_space(transaction, self.0).await?;
        sqlx::query("UPDATE embedding_space SET active = 0 WHERE active = 1")
            .execute(&mut **transaction)
            .await?;
        sqlx::query("UPDATE embedding_space SET active = 1 WHERE space_no = ?")
            .bind(number)
            .execute(&mut **transaction)
            .await?;
        Ok(())
    }
}

pub async fn activate(project: &Project, space: &SpaceId) -> Result<()> {
    change(project, &Activate(space)).await
}

pub async fn active(connection: &mut SqliteConnection) -> Result<Option<SpaceId>> {
    let query = sqlx::query_scalar("SELECT id FROM embedding_space WHERE active = 1");
    Ok(query.fetch_optional(connection).await?.map(SpaceId))
}

pub async fn models(project: &Project) -> Result<Vec<SpaceStatus>> {
    let mut transaction = project.read().await?;
    let sql = "SELECT s.id, s.model, s.dimension, s.active, \
               (SELECT count(*) FROM result r WHERE r.stage = 2 AND r.space_no = s.space_no), \
               (SELECT count(*) FROM result r WHERE r.stage = 0), \
               (SELECT count(DISTINCT c.chunk_id) FROM text_vector v \
                JOIN set_chunk c USING (text_no) \
                WHERE v.space_no = s.space_no AND v.cut_off = 1) \
               FROM embedding_space s ORDER BY s.id";
    let rows = sqlx::query(sql).fetch_all(&mut *transaction).await?;
    let read = |row: &sqlx::sqlite::SqliteRow| {
        Ok(SpaceStatus {
            space: SpaceId(row.try_get(0)?),
            model: row.try_get(1)?,
            dimension: row.try_get::<i64, _>(2)? as usize,
            active: row.try_get(3)?,
            embedded_revisions: row.try_get::<i64, _>(4)? as u64,
            searchable_revisions: row.try_get::<i64, _>(5)? as u64,
            truncated_chunks: row.try_get::<i64, _>(6)? as u64,
        })
    };
    rows.iter().map(read).collect()
}

pub async fn result(
    project: &Project,
    revision: &RevisionId,
    space: &SpaceId,
) -> Result<Option<StageResult>> {
    let mut transaction = project.read().await?;
    let revision = revision_no(&mut transaction, revision).await?;
    let space = space_no(&mut transaction, space).await?;
    let (Some(revision), Some(space)) = (revision, space) else {
        return Ok(None);
    };
    let found = load_result(&mut transaction, revision, Stage::Vectors, space).await?;
    Ok(found.map(|(_, result)| result))
}

struct Publish<'a> {
    revision: &'a RevisionId,
    space: &'a SpaceId,
    result: &'a StageResult,
}

#[async_trait]
impl Change for Publish<'_> {
    type Out = ();

    fn concerned(&self) -> Concerned {
        Concerned::Revision(self.revision.clone())
    }

    fn is_patient(&self) -> bool {
        true
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<()> {
        let revision = known_revision(transaction, self.revision).await?;
        let number = known_space(transaction, self.space).await?;
        let sql = "SELECT count(*) FROM result r JOIN result_set l USING (result_no) \
                   JOIN set_chunk c USING (set_no) WHERE r.revision_no = ? AND r.stage = 0 \
                   AND NOT EXISTS (SELECT 1 FROM text_vector v \
                                   WHERE v.text_no = c.text_no AND v.space_no = ?)";
        let missing: i64 = sqlx::query_scalar(sql)
            .bind(revision)
            .bind(number)
            .fetch_one(&mut **transaction)
            .await?;
        if missing > 0 {
            let message = format!("{missing} chunks have no vector of model {}", self.space.0);
            return Err(StoreError::Refused(message));
        }
        let (stage, result) = (Stage::Vectors, self.result);
        insert_result(transaction, revision, stage, number, result, None).await?;
        Ok(())
    }
}

pub async fn publish(
    project: &Project,
    revision: &RevisionId,
    space: &SpaceId,
    result: &StageResult,
) -> Result<()> {
    let publish = Publish {
        revision,
        space,
        result,
    };
    change(project, &publish).await
}

pub async fn truncated_chunks(
    project: &Project,
    revision: &RevisionId,
    space: &SpaceId,
) -> Result<Vec<ChunkId>> {
    let mut transaction = project.read().await?;
    let sql = "SELECT DISTINCT c.chunk_id FROM revision n JOIN result r USING (revision_no) \
               JOIN result_set l USING (result_no) JOIN set_chunk c USING (set_no) \
               JOIN text_vector v USING (text_no) \
               JOIN embedding_space s ON s.space_no = v.space_no \
               WHERE n.id = ? AND r.stage = 0 AND s.id = ? AND v.cut_off = 1 ORDER BY c.chunk_id";
    let ids: Vec<Vec<u8>> = sqlx::query_scalar(sql)
        .bind(bytes(revision.as_str())?)
        .bind(&space.0)
        .fetch_all(&mut *transaction)
        .await?;
    let ids = ids.iter().map(|id| ChunkId::from_raw(hex(id)));
    Ok(ids.collect())
}

async fn missing(project: &Project, space: &SpaceId, texts: &[&str]) -> Result<Vec<String>> {
    let mut transaction = project.read().await?;
    let space = space_no(&mut transaction, space).await?;
    let mut out = Vec::new();
    for text in texts {
        let sql = "SELECT 1 FROM text t JOIN text_vector v USING (text_no) \
                   WHERE t.hash = ? AND t.splitter = ? AND v.space_no = ?";
        let found: Option<i64> = sqlx::query_scalar(sql)
            .bind(bytes(text)?)
            .bind(SPLITTER_NUMBER)
            .bind(space)
            .fetch_optional(&mut *transaction)
            .await?;
        if found.is_none() {
            out.push((*text).to_owned());
        }
    }
    Ok(out)
}

async fn store(project: &Project, space: &SpaceId, vectors: &[(&str, Embedding)]) -> Result<()> {
    let mut transaction = project.write_patiently().await?;
    let space = known_space(&mut transaction, space).await?;
    for (text, embedding) in vectors {
        let numbers = embedding.vector.iter();
        let vector: Vec<u8> = numbers.flat_map(|n| n.to_le_bytes()).collect();
        // A text that is gone needs no vector any more; `publish` would notice it.
        let sql = "INSERT INTO text_vector (text_no, space_no, vector, cut_off) \
                   SELECT text_no, ?, ?, ? FROM text WHERE hash = ? AND splitter = ? \
                   ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(space)
            .bind(vector)
            .bind(embedding.truncated)
            .bind(bytes(text)?)
            .bind(SPLITTER_NUMBER)
            .execute(&mut *transaction)
            .await?;
    }
    Ok(transaction.commit().await?)
}

#[async_trait]
impl VectorStore for SqliteStore {
    async fn missing(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        texts: &[&str],
    ) -> cie_indexing::Result<Vec<String>> {
        let project = self.project(scope, false).await?;
        Ok(missing(&project, space, texts).await?)
    }

    async fn store(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        vectors: &[(&str, Embedding)],
    ) -> cie_indexing::Result<()> {
        let project = self.project(scope, false).await?;
        Ok(store(&project, space, vectors).await?)
    }
}
