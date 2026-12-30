//! Which chunks exist, and which belong to a revision.

use crate::embedding::{EmbeddingProvider, SpaceId, checked};
use crate::sparse::{SparseVector, sparse_document};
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

/// A model of a project. The migration to it is complete when both counts are equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceStatus {
    pub space: SpaceId,
    pub model: String,
    pub dimension: usize,
    /// Answers queries.
    pub active: bool,
    pub embedded_revisions: u64,
    pub searchable_revisions: u64,
    /// Chunks that the model did not read to their end.
    pub truncated_chunks: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionSpace {
    Ready,
    /// The model is active, but this revision has no vectors, or not all, from it.
    NotEmbedded,
    /// Another model answers queries, or none.
    NotActive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbeddingOutcome {
    NoModel,
    /// Every chunk has a vector; `embedded` of them are new. The end of `truncated` of
    /// all chunks is not in its vector, only in the words; see `truncated_chunks`.
    Complete {
        embedded: usize,
        truncated: usize,
    },
    /// The revision can still be searched by words and names. Indexing it again goes on
    /// where this stopped.
    Failed {
        embedded: usize,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexReport {
    /// Chunks whose words were not stored before.
    pub new_chunks: usize,
    pub embedding: EmbeddingOutcome,
}

pub struct PostgresChunkStore {
    pool: PgPool,
}

impl PostgresChunkStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Stores the chunks of a revision that already has its entities, replacing those
    /// stored for it before. The same chunks again change nothing.
    pub async fn commit_chunks(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        chunks: &[Chunk],
    ) -> Result<()> {
        let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
        let mut tx = self.pool.begin().await?;
        let stored: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT chunk_id, artifact_id, entity_key FROM revision_chunk \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        )
        .bind(tenant)
        .bind(project)
        .bind(revision.as_str())
        .fetch_all(&mut *tx)
        .await?;
        let stored: BTreeSet<(&str, &str, &str)> = stored
            .iter()
            .map(|(chunk, artifact, entity)| (&chunk[..], &artifact[..], &entity[..]))
            .collect();
        let new: BTreeSet<(&str, &str, &str)> = chunks
            .iter()
            .map(|c| (c.id.as_str(), c.artifact_id.as_str(), c.entity.as_str()))
            .collect();
        if stored == new {
            return Ok(());
        }
        sqlx::query(
            "DELETE FROM revision_chunk \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        )
        .bind(tenant)
        .bind(project)
        .bind(revision.as_str())
        .execute(&mut *tx)
        .await?;
        // Its vectors are complete again only once the new chunks are embedded.
        sqlx::query(
            "DELETE FROM revision_space \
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

    async fn mark_searchable(&self, scope: &TenantScope, revision: &RevisionId) -> Result<()> {
        let updated = sqlx::query(
            "UPDATE revision SET readiness = 'index_ready' \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
               AND readiness <> 'pending'",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .execute(&self.pool)
        .await?;
        if updated.rows_affected() == 0 {
            let message = format!("revision {revision} has no entities yet");
            return Err(IndexingError::Storage(message));
        }
        Ok(())
    }

    /// Allows this model for the project. Indexing then fills its space, but queries use
    /// it only after `activate_space`. The first model of a project needs neither call.
    pub async fn enable_model(
        &self,
        scope: &TenantScope,
        embedder: &dyn EmbeddingProvider,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO embedding_space \
             (tenant_id, project_id, space_id, model, dimension) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(embedder.space().0)
        .bind(embedder.model())
        .bind(embedder.dimension() as i32)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Makes an enabled model the one that answers queries, in place of the one before.
    /// Revisions without vectors of it are then searched by words until they are indexed
    /// again; see `spaces` for how many have them.
    pub async fn activate_space(&self, scope: &TenantScope, space: &SpaceId) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE embedding_space SET active = FALSE \
             WHERE tenant_id = $1 AND project_id = $2 AND active",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .execute(&mut *tx)
        .await?;
        let updated = sqlx::query(
            "UPDATE embedding_space SET active = TRUE \
             WHERE tenant_id = $1 AND project_id = $2 AND space_id = $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(&space.0)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            let message = format!("model {} is not enabled for this project", space.0);
            return Err(IndexingError::Embedding(message));
        }
        Ok(tx.commit().await?)
    }

    /// Every model of the project, with how far its index has come.
    pub async fn spaces(&self, scope: &TenantScope) -> Result<Vec<SpaceStatus>> {
        let rows = sqlx::query(
            "SELECT e.space_id, e.model, e.dimension, e.active, \
                    (SELECT count(*) FROM revision_space s \
                     WHERE s.tenant_id = e.tenant_id AND s.project_id = e.project_id \
                       AND s.space_id = e.space_id), \
                    (SELECT count(*) FROM revision r \
                     WHERE r.tenant_id = e.tenant_id AND r.project_id = e.project_id \
                       AND r.readiness = 'index_ready'), \
                    (SELECT count(*) FROM truncated_chunk t \
                     WHERE t.tenant_id = e.tenant_id AND t.project_id = e.project_id \
                       AND t.space_id = e.space_id) \
             FROM embedding_space e WHERE e.tenant_id = $1 AND e.project_id = $2 \
             ORDER BY e.space_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(SpaceStatus {
                    space: SpaceId(row.try_get(0)?),
                    model: row.try_get(1)?,
                    dimension: row.try_get::<i32, _>(2)? as usize,
                    active: row.try_get(3)?,
                    embedded_revisions: row.try_get::<i64, _>(4)? as u64,
                    searchable_revisions: row.try_get::<i64, _>(5)? as u64,
                    truncated_chunks: row.try_get::<i64, _>(6)? as u64,
                })
            })
            .collect()
    }

    /// Whether vectors of this space can answer for the revision.
    pub async fn space_of_revision(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> Result<RevisionSpace> {
        let row: Option<(bool, bool)> = sqlx::query_as(
            "SELECT e.active, EXISTS (SELECT 1 FROM revision_space s \
                 WHERE s.tenant_id = e.tenant_id AND s.project_id = e.project_id \
                   AND s.space_id = e.space_id AND s.revision_id = $4) \
             FROM embedding_space e \
             WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.space_id = $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(&space.0)
        .bind(revision.as_str())
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((true, true)) => RevisionSpace::Ready,
            Some((true, false)) => RevisionSpace::NotEmbedded,
            Some((false, _)) | None => RevisionSpace::NotActive,
        })
    }

    /// Whether the project may be embedded with this model. A project without an active
    /// model takes this one; another model must have been enabled before.
    async fn accepts(&self, scope: &TenantScope, embedder: &dyn EmbeddingProvider) -> Result<bool> {
        let space = embedder.space();
        let spaces = self.spaces(scope).await?;
        if spaces.iter().any(|status| status.active) {
            return Ok(spaces.iter().any(|status| status.space == space));
        }
        self.enable_model(scope, embedder).await?;
        self.activate_space(scope, &space).await?;
        Ok(true)
    }

    async fn mark_truncated(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        ids: &[&str],
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO truncated_chunk (tenant_id, project_id, space_id, chunk_id) \
             SELECT $1, $2, $3, * FROM unnest($4::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(&space.0)
        .bind(ids)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Chunks of the revision that the model did not read to their end.
    pub async fn truncated_chunks(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> Result<Vec<ChunkId>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT r.chunk_id FROM revision_chunk r \
             JOIN truncated_chunk t ON t.tenant_id = r.tenant_id \
                 AND t.project_id = r.project_id AND t.chunk_id = r.chunk_id \
             WHERE r.tenant_id = $1 AND r.project_id = $2 AND r.revision_id = $3 \
               AND t.space_id = $4 ORDER BY r.chunk_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .bind(&space.0)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids.into_iter().map(ChunkId::from_raw).collect())
    }

    /// Every chunk of the revision.
    pub async fn chunk_ids(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<ChunkId>> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT chunk_id FROM revision_chunk \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 ORDER BY chunk_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&self.pool)
        .await?;
        Ok(ids.into_iter().map(ChunkId::from_raw).collect())
    }

    async fn mark_embedded(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO revision_space (tenant_id, project_id, revision_id, space_id) \
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .bind(&space.0)
        .execute(&self.pool)
        .await?;
        Ok(())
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

/// Stores the chunks of a revision and points `head` to them. The words come first and
/// make the revision searchable; a failing model is reported, but takes nothing away.
/// Only chunks that were not there before are embedded.
pub async fn index_chunks(
    store: &PostgresChunkStore,
    vectors: &dyn VectorStore,
    embedder: Option<&dyn EmbeddingProvider>,
    scope: &TenantScope,
    revision: &RevisionId,
    chunks: &[Chunk],
    head: Option<&str>,
) -> Result<IndexReport> {
    store.commit_chunks(scope, revision, chunks).await?;
    let work = Work {
        store,
        vectors,
        scope,
        chunks: chunks.iter().map(|c| (&c.id, c)).collect(),
        head,
    };
    let words = SpaceId::words();
    let new = work.missing(&words).await?;
    for part in new.chunks(ROWS_PER_STATEMENT) {
        let points = part.iter().map(|chunk| ChunkPoint {
            id: chunk.id.clone(),
            dense: Vec::new(),
            sparse: sparse_document(&chunk.indexed_text),
        });
        vectors.upsert(scope, &words, points.collect()).await?;
    }
    work.set_head(&words).await?;
    store.mark_searchable(scope, revision).await?;

    let embedding = match embedder {
        None => EmbeddingOutcome::NoModel,
        Some(embedder) => {
            let mut embedded = 0;
            match work.embed(embedder, revision, &mut embedded).await {
                Ok(truncated) => EmbeddingOutcome::Complete {
                    embedded,
                    truncated,
                },
                Err(error) => EmbeddingOutcome::Failed {
                    embedded,
                    reason: error.to_string(),
                },
            }
        }
    };
    Ok(IndexReport {
        new_chunks: new.len(),
        embedding,
    })
}

struct Work<'a> {
    store: &'a PostgresChunkStore,
    vectors: &'a dyn VectorStore,
    scope: &'a TenantScope,
    chunks: BTreeMap<&'a ChunkId, &'a Chunk>,
    head: Option<&'a str>,
}

impl<'a> Work<'a> {
    fn ids(&self) -> Vec<ChunkId> {
        self.chunks.keys().map(|id| (*id).clone()).collect()
    }

    async fn missing(&self, space: &SpaceId) -> Result<Vec<&'a Chunk>> {
        let missing = self.vectors.missing(self.scope, space, &self.ids()).await?;
        let missing: BTreeSet<ChunkId> = missing.into_iter().collect();
        let chunks = missing.iter().filter_map(|id| self.chunks.get(id).copied());
        Ok(chunks.collect())
    }

    async fn set_head(&self, space: &SpaceId) -> Result<()> {
        match self.head {
            Some(head) => {
                let ids = self.ids();
                self.vectors.set_head(self.scope, space, head, &ids).await
            }
            None => Ok(()),
        }
    }

    /// Returns how many chunks of the revision the model did not read to their end.
    /// Counts in `embedded` what is stored, also when it fails later.
    async fn embed(
        &self,
        embedder: &dyn EmbeddingProvider,
        revision: &RevisionId,
        embedded: &mut usize,
    ) -> Result<usize> {
        let space = embedder.space();
        if !self.store.accepts(self.scope, embedder).await? {
            let message = format!("model {} is not enabled for this project", space.0);
            return Err(IndexingError::Embedding(message));
        }
        for part in self.missing(&space).await?.chunks(TEXTS_PER_CALL) {
            let texts: Vec<&str> = part.iter().map(|c| c.indexed_text.as_str()).collect();
            let dense = embedder.embed_documents(&texts).await?;
            let dense = checked(dense, texts.len(), embedder.dimension())?;
            let cut = part.iter().zip(&dense).filter(|(_, e)| e.truncated);
            let cut: Vec<&str> = cut.map(|(chunk, _)| chunk.id.as_str()).collect();
            self.store.mark_truncated(self.scope, &space, &cut).await?;
            let points = part.iter().zip(dense).map(|(chunk, dense)| ChunkPoint {
                id: chunk.id.clone(),
                dense: dense.vector,
                sparse: SparseVector(Vec::new()),
            });
            let points = points.collect();
            self.vectors.upsert(self.scope, &space, points).await?;
            *embedded += part.len();
        }
        self.set_head(&space).await?;
        let (store, scope) = (self.store, self.scope);
        store.mark_embedded(scope, revision, &space).await?;
        Ok(store.truncated_chunks(scope, revision, &space).await?.len())
    }
}
