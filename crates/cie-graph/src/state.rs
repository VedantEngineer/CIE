//! What a revision was indexed with and how much of it was covered (ADR 0019).

use crate::graph::{GraphError, Result, column};
use cie_core::{IndexCoverage, PackageCoverage, RevisionId, TenantScope};
use sqlx::{PgConnection, Row};

/// Version of what the stored graph means. Raise it when the same source would give
/// other entities or relationships that must not be mixed with older ones. Version 2
/// separates packages, their versions and declarations (ADR 0018); version 3 adds
/// documents and chunks (ADR 0020); version 4 adds imports across files, whole signatures and
/// the repository (ADR 0021).
pub const GRAPH_MODEL_VERSION: i32 = 4;

/// Whether the revision holds facts of another model. An unknown revision and one
/// without facts are not stale.
async fn is_stale(
    connection: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
    query: &'static str,
) -> Result<bool> {
    let row = sqlx::query(query)
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_optional(connection)
        .await?;
    let Some(row) = row else { return Ok(false) };
    let model: Option<i32> = row.try_get(0)?;
    let indexed = row.try_get::<String, _>(1)? != "pending";
    Ok(indexed && model != Some(GRAPH_MODEL_VERSION))
}

const STATE: &str = "SELECT graph_model, readiness FROM revision \
     WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3";
const STATE_FOR_CHANGE: &str = "SELECT graph_model, readiness FROM revision \
     WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 FOR NO KEY UPDATE";

fn reject(stale: bool, revision: &RevisionId) -> Result<()> {
    match stale {
        true => Err(GraphError::StaleIndex(revision.clone())),
        false => Ok(()),
    }
}

/// Fails when nothing may be answered from the revision.
pub(crate) async fn ensure_current(
    connection: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<()> {
    reject(
        is_stale(connection, scope, revision, STATE).await?,
        revision,
    )
}

/// The same before a change. Other changes of the revision wait until this one ends.
pub(crate) async fn ensure_current_for_change(
    connection: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<()> {
    let stale = is_stale(connection, scope, revision, STATE_FOR_CHANGE).await?;
    reject(stale, revision)
}

pub(crate) async fn discard(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<bool> {
    if !is_stale(tx, scope, revision, STATE_FOR_CHANGE).await? {
        return Ok(false);
    }
    // Entities and relationships themselves may be shared with other revisions; one
    // without a version is never returned.
    let statements = [
        "DELETE FROM revision_chunk \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM relationship_evidence re USING evidence e \
         WHERE e.tenant_id = $1 AND e.project_id = $2 AND e.revision_id = $3 \
           AND re.tenant_id = $1 AND re.project_id = $2 AND re.evidence_id = e.evidence_id",
        "DELETE FROM evidence \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM relationship_version \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM entity_version \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM revision_package_coverage \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM revision_unindexed_file \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "UPDATE revision SET readiness = 'pending', graph_model = NULL, unresolved_calls = NULL \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    ];
    for statement in statements {
        sqlx::query(statement)
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(revision.as_str())
            .execute(&mut *tx)
            .await?;
    }
    Ok(true)
}

/// Replaces what was stored before.
pub(crate) async fn store_coverage(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
    coverage: &IndexCoverage,
) -> Result<()> {
    let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
    let known = sqlx::query(
        "UPDATE revision SET unresolved_calls = $4 \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .bind(i64::from(coverage.unresolved_calls))
    .execute(&mut *tx)
    .await?;
    if known.rows_affected() == 0 {
        return Err(GraphError::Storage(format!("unknown revision {revision}")));
    }
    for statement in [
        "DELETE FROM revision_package_coverage \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        "DELETE FROM revision_unindexed_file \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    ] {
        sqlx::query(statement)
            .bind(tenant)
            .bind(project)
            .bind(revision.as_str())
            .execute(&mut *tx)
            .await?;
    }
    let packages = &coverage.packages;
    sqlx::query(
        "INSERT INTO revision_package_coverage \
         (tenant_id, project_id, revision_id, directory, files, indexed_files) \
         SELECT $1, $2, $3, * FROM unnest($4::text[], $5::bigint[], $6::bigint[])",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .bind(column(packages, |p| p.directory.as_str()))
    .bind(column(packages, |p| i64::from(p.files)))
    .bind(column(packages, |p| i64::from(p.indexed_files)))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO revision_unindexed_file (tenant_id, project_id, revision_id, path) \
         SELECT $1, $2, $3, * FROM unnest($4::text[])",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .bind(&coverage.unindexed_files)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

pub(crate) async fn load_coverage(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<Option<IndexCoverage>> {
    let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
    let unresolved: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT unresolved_calls FROM revision \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(unresolved) = unresolved.flatten() else {
        return Ok(None);
    };
    let packages = sqlx::query(
        "SELECT directory, files, indexed_files FROM revision_package_coverage \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
         ORDER BY directory COLLATE \"C\"",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let packages = packages
        .iter()
        .map(|row| {
            Ok(PackageCoverage {
                directory: row.try_get(0)?,
                files: row.try_get::<i64, _>(1)? as u32,
                indexed_files: row.try_get::<i64, _>(2)? as u32,
            })
        })
        .collect::<Result<_>>()?;
    let unindexed_files = sqlx::query_scalar(
        "SELECT path FROM revision_unindexed_file \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
         ORDER BY path COLLATE \"C\"",
    )
    .bind(tenant)
    .bind(project)
    .bind(revision.as_str())
    .fetch_all(&mut *tx)
    .await?;
    Ok(Some(IndexCoverage {
        packages,
        unindexed_files,
        unresolved_calls: unresolved as u32,
    }))
}
