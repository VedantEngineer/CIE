//! Which chunks exist, and which belong to a revision.

use crate::embedding::{EmbeddingProvider, SpaceId};
use crate::sparse::sparse_document;
use crate::vector::{ChunkPoint, VectorStore};
use crate::{Chunk, IndexingError, Result};
use cie_core::{ArtifactId, ChunkId, EntityKey, RevisionId, TenantScope};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, BTreeSet};

const ROWS_PER_STATEMENT: usize = 5_000;

/// Texts sent to the embedding model at once.
const TEXTS_PER_CALL: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionChunk {
    pub id: ChunkId,
    pub artifact_id: ArtifactId,
    pub entity: EntityKey,
    pub start_byte: u32,
    pub end_byte: u32,
}

pub struct PostgresChunkStore {
    pool: PgPool,
}

impl PostgresChunkStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Stores the chunks of a revision that already has its entities, replacing those
    /// stored for it before.
    pub async fn commit_chunks(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        chunks: &[Chunk],
    ) -> Result<()> {
        let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM revision_chunk \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        )
        .bind(tenant)
        .bind(project)
        .bind(revision.as_str())
        .execute(&mut *tx)
        .await?;
        for chunks in chunks.chunks(ROWS_PER_STATEMENT) {
            let ids: Vec<&str> = chunks.iter().map(|c| c.id.as_str()).collect();
            let hashes: Vec<&str> = chunks.iter().map(|c| c.content_hash.as_str()).collect();
            let starts: Vec<i64> = chunks.iter().map(|c| i64::from(c.start_byte)).collect();
            let ends: Vec<i64> = chunks.iter().map(|c| i64::from(c.end_byte)).collect();
            let artifacts: Vec<&str> = chunks.iter().map(|c| c.artifact_id.as_str()).collect();
            let entities: Vec<&str> = chunks.iter().map(|c| c.entity.as_str()).collect();
            sqlx::query(
                "INSERT INTO chunk \
                 (tenant_id, project_id, chunk_id, content_hash, start_byte, end_byte) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[], $5::bigint[], $6::bigint[]) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(&ids)
            .bind(hashes)
            .bind(starts)
            .bind(ends)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO revision_chunk \
                 (tenant_id, project_id, revision_id, chunk_id, artifact_id, entity_key) \
                 SELECT $1, $2, $3, * FROM unnest($4::text[], $5::text[], $6::text[])",
            )
            .bind(tenant)
            .bind(project)
            .bind(revision.as_str())
            .bind(&ids)
            .bind(artifacts)
            .bind(entities)
            .execute(&mut *tx)
            .await?;
        }
        Ok(tx.commit().await?)
    }

    /// Makes `space` the one that answers queries, and the revision searchable.
    async fn finish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        embedder: Option<&dyn EmbeddingProvider>,
    ) -> Result<()> {
        let space = SpaceId::of(embedder);
        let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE embedding_space SET active = FALSE \
             WHERE tenant_id = $1 AND project_id = $2 AND active AND space_id <> $3",
        )
        .bind(tenant)
        .bind(project)
        .bind(&space.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO embedding_space \
             (tenant_id, project_id, space_id, model, dimension, active) \
             VALUES ($1, $2, $3, $4, $5, TRUE) \
             ON CONFLICT (tenant_id, project_id, space_id) DO UPDATE SET active = TRUE",
        )
        .bind(tenant)
        .bind(project)
        .bind(&space.0)
        .bind(embedder.map_or("none", |e| e.model()))
        .bind(embedder.map_or(0, |e| e.dimension()) as i32)
        .execute(&mut *tx)
        .await?;
        let updated = sqlx::query(
            "UPDATE revision SET readiness = 'index_ready' \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
               AND readiness <> 'pending'",
        )
        .bind(tenant)
        .bind(project)
        .bind(revision.as_str())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            let message = format!("revision {revision} has no entities yet");
            return Err(IndexingError::Storage(message));
        }
        Ok(tx.commit().await?)
    }

    pub async fn active_space(&self, scope: &TenantScope) -> Result<Option<SpaceId>> {
        let space: Option<String> = sqlx::query_scalar(
            "SELECT space_id FROM embedding_space \
             WHERE tenant_id = $1 AND project_id = $2 AND active",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(space.map(SpaceId))
    }

    /// Those of `ids` that belong to the revision. Generated and vendored files are
    /// left out. The same content at two paths gives two rows.
    pub async fn at_revision(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        ids: &[ChunkId],
    ) -> Result<Vec<RevisionChunk>> {
        let ids: Vec<&str> = ids.iter().map(ChunkId::as_str).collect();
        let rows = sqlx::query(
            "SELECT r.chunk_id, r.artifact_id, r.entity_key, c.start_byte, c.end_byte \
             FROM revision_chunk r \
             JOIN chunk c ON c.tenant_id = r.tenant_id AND c.project_id = r.project_id \
                         AND c.chunk_id = r.chunk_id \
             JOIN artifact a ON a.tenant_id = r.tenant_id AND a.project_id = r.project_id \
                            AND a.artifact_id = r.artifact_id \
             WHERE r.tenant_id = $1 AND r.project_id = $2 AND r.revision_id = $3 \
               AND r.chunk_id = ANY($4) AND NOT a.generated AND NOT a.vendored \
             ORDER BY r.chunk_id, r.artifact_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(RevisionChunk {
                    id: ChunkId::from_raw(row.try_get::<String, _>(0)?),
                    artifact_id: ArtifactId::from_raw(row.try_get::<String, _>(1)?),
                    entity: EntityKey::from_raw(row.try_get::<String, _>(2)?),
                    start_byte: row.try_get::<i64, _>(3)? as u32,
                    end_byte: row.try_get::<i64, _>(4)? as u32,
                })
            })
            .collect()
    }
}

/// Stores the chunks of a revision and the vectors that do not exist yet, and points
/// `head` to them. Without a model only the words are indexed. Returns how many chunks
/// were new.
pub async fn index_chunks(
    store: &PostgresChunkStore,
    vectors: &dyn VectorStore,
    embedder: Option<&dyn EmbeddingProvider>,
    scope: &TenantScope,
    revision: &RevisionId,
    chunks: &[Chunk],
    head: Option<&str>,
) -> Result<usize> {
    store.commit_chunks(scope, revision, chunks).await?;
    let space = SpaceId::of(embedder);
    let by_id: BTreeMap<&ChunkId, &Chunk> = chunks.iter().map(|c| (&c.id, c)).collect();
    let ids: Vec<ChunkId> = by_id.keys().map(|id| (*id).clone()).collect();
    let missing: BTreeSet<ChunkId> = vectors
        .missing(scope, &space, &ids)
        .await?
        .into_iter()
        .collect();
    let missing: Vec<&Chunk> = missing
        .iter()
        .filter_map(|id| by_id.get(id).copied())
        .collect();
    for part in missing.chunks(TEXTS_PER_CALL) {
        let texts: Vec<&str> = part.iter().map(|c| c.indexed_text.as_str()).collect();
        let dense = match embedder {
            Some(embedder) => embedder.embed_documents(&texts).await?,
            None => vec![Vec::new(); texts.len()],
        };
        let size = embedder.map_or(0, |e| e.dimension());
        if dense.len() != texts.len() || dense.iter().any(|v| v.len() != size) {
            let message = "the model returned vectors of another number or size";
            return Err(IndexingError::Embedding(message.into()));
        }
        let points = part.iter().zip(dense).map(|(chunk, dense)| ChunkPoint {
            id: chunk.id.clone(),
            dense,
            sparse: sparse_document(&chunk.indexed_text),
        });
        vectors.upsert(scope, &space, points.collect()).await?;
    }
    if let Some(head) = head {
        vectors.set_head(scope, &space, head, &ids).await?;
    }
    store.finish(scope, revision, embedder).await?;
    Ok(missing.len())
}
