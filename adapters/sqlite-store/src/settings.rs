//! The settings of a project. A row is never changed, so the file shows what counted when.

use crate::project::Project;
use crate::revisions::now;
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::TenantScope;
use cie_sync::{ProjectSettings, Settings, StoreResult};
use sqlx::{Row, SqliteConnection};

pub async fn load(connection: &mut SqliteConnection) -> Result<Settings> {
    let sql = "SELECT number, forced_runs FROM settings ORDER BY number DESC LIMIT 1";
    let row = sqlx::query(sql).fetch_optional(connection).await?;
    let row = row.ok_or_else(|| StoreError::Damaged("the project has no settings".into()))?;
    Ok(Settings {
        number: row.try_get(0)?,
        forced_runs: row.try_get::<i64, _>(1)? as u64,
    })
}

/// Adds the settings that `change` makes of the present ones, which must still have the number
/// that the caller has read.
async fn change(
    project: &Project,
    expected: i64,
    change: impl FnOnce(&mut Settings),
) -> Result<Settings> {
    let mut transaction = project.write().await?;
    let mut settings = load(&mut transaction).await?;
    if settings.number != expected {
        let message = format!(
            "the settings have changed: number {} instead of {expected}",
            settings.number
        );
        return Err(StoreError::Refused(message));
    }
    change(&mut settings);
    settings.number += 1;
    sqlx::query("INSERT INTO settings (number, time, forced_runs) VALUES (?, ?, ?)")
        .bind(settings.number)
        .bind(now())
        .bind(settings.forced_runs as i64)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(settings)
}

#[async_trait]
impl ProjectSettings for SqliteStore {
    async fn force_run(&self, scope: &TenantScope, expected: i64) -> StoreResult<Settings> {
        let project = self.project(scope, false).await?;
        Ok(change(&project, expected, |settings| settings.forced_runs += 1).await?)
    }
}
