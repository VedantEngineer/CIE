#![forbid(unsafe_code)]

//! Persistence layer. Phase 1: PostgreSQL ingestion store; Phase 2: graph store.

pub mod graph;
mod lookup;
mod state;
mod traversal;

pub use graph::{
    GraphCommitStats, GraphError, GraphStore, PostgresGraphStore, filter_relationships,
    parse_entity_kind, parse_relationship_kind,
};
pub use lookup::{EntityInfo, GraphNames, NameMatch, PathInfo, find_entities, find_paths};
pub use state::GRAPH_MODEL_VERSION;
pub use traversal::{
    Direction, FoundEdge, GraphLevels, Traversal, TraversalLimit, TraversalLimits,
    TraversalRequest, TraversedEdge, TraversedNode, needs_index, traverse_levels,
};

use graph::{ROWS_PER_STATEMENT, analyze_if_new, column};

use async_trait::async_trait;
use cie_core::revision::ResolvedRevision;
use cie_core::{ReadinessLevel, RevisionId, RevisionRef, TenantScope};
use cie_ingestion::{
    ChangeKind, CommitIngestion, IngestOutcome, IngestionContext, IngestionError, IngestionStore,
    ManifestEntry, RepositoryId, Result,
};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::BTreeMap;

pub struct PostgresIngestionStore {
    pool: PgPool,
}

impl PostgresIngestionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

/// Explicit migration entrypoint. Call this from binaries/tests before ingesting.
pub async fn migrate(pool: &PgPool) -> std::result::Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("../../migrations").run(pool).await
}

fn map_db(err: sqlx::Error) -> IngestionError {
    IngestionError::storage(err)
}

#[async_trait]
impl IngestionStore for PostgresIngestionStore {
    async fn load_context(
        &self,
        scope: &TenantScope,
        repository_id: &RepositoryId,
    ) -> Result<IngestionContext> {
        let mut tx = self.pool.begin().await.map_err(map_db)?;
        ensure_scope(&mut tx, scope).await?;

        let base_revision_id: Option<String> = sqlx::query_scalar(
            "SELECT revision_id FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND repository_id = $3 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(repository_id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;

        let base_manifest = match &base_revision_id {
            Some(base) => {
                load_full_manifest(&mut tx, scope, &RevisionId::from_raw(base.clone())).await?
            }
            None => BTreeMap::new(),
        };
        tx.commit().await.map_err(map_db)?;

        Ok(IngestionContext {
            base_revision_id: base_revision_id.map(RevisionId::from_raw),
            base_manifest,
        })
    }

    async fn commit(&self, request: CommitIngestion) -> Result<IngestOutcome> {
        let mut tx = self.pool.begin().await.map_err(map_db)?;
        ensure_scope(&mut tx, &request.scope).await?;

        upsert_repository(&mut tx, &request).await?;

        let mut new_blob_rows = 0u64;
        let mut new_artifact_rows = 0u64;
        for files in request.prepared_files.chunks(ROWS_PER_STATEMENT) {
            let hashes = column(files, |f| f.content_hash.as_str());
            let sizes = column(files, |f| f.size_bytes as i64);
            new_blob_rows += sqlx::query(
                "INSERT INTO artifact_blob \
                 (tenant_id, project_id, content_hash, blob_key, size_bytes) \
                 SELECT $1, $2, * FROM unnest($3::text[], $3::text[], $4::bigint[]) \
                 ON CONFLICT (tenant_id, project_id, content_hash) DO NOTHING",
            )
            .bind(request.scope.tenant_id.as_str())
            .bind(request.scope.project_id.as_str())
            .bind(&hashes)
            .bind(&sizes)
            .execute(&mut *tx)
            .await
            .map_err(map_db)?
            .rows_affected();

            new_artifact_rows += sqlx::query(
                "INSERT INTO artifact \
                 (tenant_id, project_id, artifact_id, path, content_hash, kind, \
                  size_bytes, generated, vendored) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], \
                  $7::bigint[], $8::boolean[], $9::boolean[]) \
                 ON CONFLICT (tenant_id, project_id, artifact_id) DO NOTHING",
            )
            .bind(request.scope.tenant_id.as_str())
            .bind(request.scope.project_id.as_str())
            .bind(column(files, |f| f.artifact_id.as_str()))
            .bind(column(files, |f| f.path.as_str()))
            .bind(&hashes)
            .bind(column(files, |f| f.kind.as_str()))
            .bind(&sizes)
            .bind(column(files, |f| f.generated))
            .bind(column(files, |f| f.vendored))
            .execute(&mut *tx)
            .await
            .map_err(map_db)?
            .rows_affected();
        }

        if let Some(existing) = load_revision(&mut tx, &request.scope, &request.revision_id).await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(IngestOutcome {
                revision: existing,
                created_revision: false,
                new_blob_rows,
                new_artifact_rows,
                new_manifest_rows: 0,
                new_skip_rows: 0,
                skipped: request.skipped,
            });
        }

        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND repository_id = $3",
        )
        .bind(request.scope.tenant_id.as_str())
        .bind(request.scope.project_id.as_str())
        .bind(request.repository_id.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;

        sqlx::query(
            "INSERT INTO revision \
             (tenant_id, project_id, repository_id, revision_id, revision_ref, kind, \
              base_revision_id, manifest_hash, seq, readiness) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (tenant_id, project_id, revision_id) DO NOTHING",
        )
        .bind(request.scope.tenant_id.as_str())
        .bind(request.scope.project_id.as_str())
        .bind(request.repository_id.as_str())
        .bind(request.revision_id.as_str())
        .bind(request.reference.to_string())
        .bind(revision_kind_str(&request.reference))
        .bind(request.base_revision_id.as_ref().map(|r| r.as_str()))
        .bind(request.manifest_hash.as_str())
        .bind(seq)
        .bind(readiness_str(ReadinessLevel::Pending))
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;

        // Each manifest row refers to an artifact.
        analyze_if_new(&mut tx, "artifact", "ANALYZE artifact")
            .await
            .map_err(IngestionError::storage)?;
        let mut new_manifest_rows = 0u64;
        for changes in request.manifest_delta.chunks(ROWS_PER_STATEMENT) {
            new_manifest_rows += sqlx::query(
                "INSERT INTO revision_manifest \
                 (tenant_id, project_id, revision_id, path, content_hash, artifact_id, change_kind) \
                 SELECT $1, $2, $3, * FROM unnest($4::text[], $5::text[], $6::text[], $7::text[]) \
                 ON CONFLICT (tenant_id, project_id, revision_id, path) DO NOTHING",
            )
            .bind(request.scope.tenant_id.as_str())
            .bind(request.scope.project_id.as_str())
            .bind(request.revision_id.as_str())
            .bind(column(changes, |c| c.path.as_str()))
            .bind(column(changes, |c| c.content_hash.as_str()))
            .bind(column(changes, |c| c.artifact_id.as_str()))
            .bind(column(changes, |c| c.change_kind.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(map_db)?
            .rows_affected();
        }

        let mut new_skip_rows = 0u64;
        for skipped in request.skipped.chunks(ROWS_PER_STATEMENT) {
            new_skip_rows += sqlx::query(
                "INSERT INTO revision_skip \
                 (tenant_id, project_id, revision_id, path, reason) \
                 SELECT $1, $2, $3, * FROM unnest($4::text[], $5::text[]) \
                 ON CONFLICT (tenant_id, project_id, revision_id, path) DO NOTHING",
            )
            .bind(request.scope.tenant_id.as_str())
            .bind(request.scope.project_id.as_str())
            .bind(request.revision_id.as_str())
            .bind(column(skipped, |s| s.0.as_str()))
            .bind(column(skipped, |s| s.1.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(map_db)?
            .rows_affected();
        }

        tx.commit().await.map_err(map_db)?;

        Ok(IngestOutcome {
            revision: ResolvedRevision {
                reference: request.reference,
                revision_id: request.revision_id,
                readiness: ReadinessLevel::Pending,
            },
            created_revision: true,
            new_blob_rows,
            new_artifact_rows,
            new_manifest_rows,
            new_skip_rows,
            skipped: request.skipped,
        })
    }
}

async fn ensure_scope(tx: &mut PgConnection, scope: &TenantScope) -> Result<()> {
    sqlx::query(
        "INSERT INTO tenant (tenant_id, name) VALUES ($1, $1) \
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .execute(&mut *tx)
    .await
    .map_err(map_db)?;
    sqlx::query(
        "INSERT INTO project (tenant_id, project_id, name) VALUES ($1, $2, $2) \
         ON CONFLICT (tenant_id, project_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .execute(&mut *tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

async fn upsert_repository(tx: &mut PgConnection, request: &CommitIngestion) -> Result<()> {
    sqlx::query(
        "INSERT INTO repository \
         (tenant_id, project_id, repository_id, name, source_kind) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (tenant_id, project_id, repository_id) DO NOTHING",
    )
    .bind(request.scope.tenant_id.as_str())
    .bind(request.scope.project_id.as_str())
    .bind(request.repository_id.as_str())
    .bind(request.repository_name.as_str())
    .bind(request.source_kind.as_str())
    .execute(&mut *tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

async fn load_revision(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<Option<ResolvedRevision>> {
    let row = sqlx::query(
        "SELECT revision_ref, readiness FROM revision \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .bind(revision.as_str())
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let reference: String = row.try_get(0).map_err(map_db)?;
    let readiness: String = row.try_get(1).map_err(map_db)?;
    Ok(Some(ResolvedRevision {
        reference: reference.parse()?,
        revision_id: revision.clone(),
        readiness: parse_readiness(&readiness),
    }))
}

async fn load_full_manifest(
    tx: &mut PgConnection,
    scope: &TenantScope,
    from_revision: &RevisionId,
) -> Result<BTreeMap<String, ManifestEntry>> {
    let mut chain = Vec::new();
    let mut current = Some(from_revision.clone());
    while let Some(id) = current {
        let base: Option<String> = sqlx::query_scalar(
            "SELECT base_revision_id FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(id.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?
        .flatten();
        chain.push(id);
        current = base.map(RevisionId::from_raw);
    }
    chain.reverse();

    let mut manifest = BTreeMap::new();
    for revision in chain {
        let rows = sqlx::query(
            "SELECT path, content_hash, artifact_id, change_kind FROM revision_manifest \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 ORDER BY path",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        for row in rows {
            let path: String = row.try_get(0).map_err(map_db)?;
            let kind: String = row.try_get(3).map_err(map_db)?;
            if kind == ChangeKind::Removed.as_str() {
                manifest.remove(&path);
            } else {
                manifest.insert(
                    path,
                    ManifestEntry {
                        content_hash: row.try_get(1).map_err(map_db)?,
                        artifact_id: row.try_get(2).map_err(map_db)?,
                    },
                );
            }
        }
    }
    Ok(manifest)
}

fn revision_kind_str(reference: &RevisionRef) -> &'static str {
    match reference {
        RevisionRef::Workspace { .. } => "workspace",
        RevisionRef::Git { .. } => "git",
        RevisionRef::Deployment { .. } => "deployment",
    }
}

fn readiness_str(level: ReadinessLevel) -> &'static str {
    match level {
        ReadinessLevel::Pending => "pending",
        ReadinessLevel::SyntaxReady => "syntax_ready",
        ReadinessLevel::SemanticReady => "semantic_ready",
        ReadinessLevel::IndexReady => "index_ready",
    }
}

fn parse_readiness(value: &str) -> ReadinessLevel {
    match value {
        "syntax_ready" => ReadinessLevel::SyntaxReady,
        "semantic_ready" => ReadinessLevel::SemanticReady,
        "index_ready" => ReadinessLevel::IndexReady,
        _ => ReadinessLevel::Pending,
    }
}
