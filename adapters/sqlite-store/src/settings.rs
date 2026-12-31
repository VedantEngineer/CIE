//! The settings of a project. A row is never changed, so the file shows what counted when.

use crate::events::{Change, Concerned, change};
use crate::project::json;
use crate::revisions::now;
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::TenantScope;
use cie_evidence::Permissions;
use cie_sync::{ProjectSettings, Settings, StoreResult};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

async fn newest(connection: &mut SqliteConnection) -> Result<Option<(Settings, bool)>> {
    let sql = "SELECT number, forced_runs, permissions, standard FROM settings \
               ORDER BY number DESC LIMIT 1";
    let row = sqlx::query(sql).fetch_optional(connection).await?;
    let Some(row) = row else { return Ok(None) };
    let permissions = serde_json::from_str(row.try_get(2)?)
        .map_err(|error| StoreError::Damaged(format!("the permissions: {error}")))?;
    let settings = Settings {
        number: row.try_get(0)?,
        forced_runs: row.try_get::<i64, _>(1)? as u64,
        permissions,
    };
    Ok(Some((settings, row.try_get(3)?)))
}

pub async fn load(connection: &mut SqliteConnection) -> Result<Settings> {
    let settings = newest(connection).await?.map(|(settings, _)| settings);
    settings.ok_or_else(|| StoreError::Damaged("the project has no settings".into()))
}

async fn add(connection: &mut SqliteConnection, settings: &Settings) -> Result<()> {
    let sql = "INSERT INTO settings (number, time, forced_runs, permissions, standard) \
               VALUES (?, ?, ?, ?, ?)";
    sqlx::query(sql)
        .bind(settings.number)
        .bind(now())
        .bind(settings.forced_runs as i64)
        .bind(json(&settings.permissions)?)
        .bind(settings.permissions == Permissions::standard())
        .execute(connection)
        .await?;
    Ok(())
}

/// Gives a new project `standard`, and also one that still has the standard of an older CIE. What
/// its owner has set stays. Says whether anything has changed.
pub async fn update(connection: &mut SqliteConnection, standard: Permissions) -> Result<bool> {
    let settings = match newest(connection).await? {
        None => Settings {
            number: 1,
            forced_runs: 0,
            permissions: standard,
        },
        Some((old, true)) if old.permissions != standard => Settings {
            number: old.number + 1,
            permissions: standard,
            ..old
        },
        Some(_) => return Ok(false),
    };
    add(connection, &settings).await?;
    Ok(true)
}

/// Adds settings made of the present ones, which must still have the number that the caller has
/// read.
struct NewSettings {
    expected: i64,
    /// `None` forces a run instead.
    permissions: Option<Permissions>,
}

#[async_trait]
impl Change for NewSettings {
    type Out = Settings;

    /// Results made with other permissions stop to answer.
    fn concerned(&self) -> Concerned {
        Concerned::All
    }

    fn is_patient(&self) -> bool {
        false
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<Settings> {
        let mut settings = load(transaction).await?;
        if settings.number != self.expected {
            let message = format!(
                "the settings have changed: number {} instead of {}",
                settings.number, self.expected
            );
            return Err(StoreError::Refused(message));
        }
        match &self.permissions {
            Some(permissions) => settings.permissions = permissions.clone(),
            None => settings.forced_runs += 1,
        }
        settings.number += 1;
        add(transaction, &settings).await?;
        Ok(settings)
    }
}

#[async_trait]
impl ProjectSettings for SqliteStore {
    async fn force_run(&self, scope: &TenantScope, expected: i64) -> StoreResult<Settings> {
        let project = self.project(scope, false).await?;
        let new = NewSettings {
            expected,
            permissions: None,
        };
        Ok(change(&project, &new).await?)
    }

    async fn set_permissions(
        &self,
        scope: &TenantScope,
        expected: i64,
        permissions: Permissions,
    ) -> StoreResult<Settings> {
        let project = self.project(scope, false).await?;
        let new = NewSettings {
            expected,
            permissions: Some(permissions),
        };
        Ok(change(&project, &new).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::known_version;
    use cie_core::Stage;
    use sqlx::Connection;

    /// Projects get a new table only together with a migration. So if this fails because the
    /// table has changed, add one, and then a line here. Never change an old line.
    #[test]
    fn another_standard_needs_a_migration() {
        let recorded = [(
            4,
            "8ae766f885df3b347f4a66d1a74353f8b6f6ed5737ab662426c45a0e233b95fd",
            "8c1a4e842643218fc3f77d3a0274645afe459c9d708380623472d6158bb75cb4",
        )];
        let print = |stage| Permissions::standard().fingerprint(stage).unwrap();
        let (syntax, semantic) = (print(Stage::Syntax), print(Stage::Semantic));
        let last = recorded.last().unwrap();
        assert_eq!((last.1, last.2), (&syntax[..], &semantic[..]));
        assert!(last.0 <= known_version());
        let versions = recorded.map(|(version, ..)| version);
        assert!(
            versions.is_sorted_by(|a, b| a < b),
            "one table for each migration"
        );
    }

    #[tokio::test]
    async fn a_new_standard_reaches_only_projects_with_the_old_one() {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let sql = "CREATE TABLE settings (number INTEGER PRIMARY KEY, time INTEGER, \
                   forced_runs INTEGER, permissions TEXT, standard INTEGER)";
        sqlx::query(sql).execute(&mut connection).await.unwrap();
        let standard = Permissions::standard;
        let newer = || Permissions::new(standard().all()[1..].to_vec()).unwrap();

        update(&mut connection, standard()).await.unwrap();
        update(&mut connection, standard()).await.unwrap();
        assert_eq!(load(&mut connection).await.unwrap().number, 1);
        update(&mut connection, newer()).await.unwrap();
        let found = load(&mut connection).await.unwrap();
        assert_eq!((found.number, &found.permissions), (2, &newer()));

        // For this program, the table is now one that the owner has set.
        update(&mut connection, standard()).await.unwrap();
        assert_eq!(load(&mut connection).await.unwrap(), found);
    }
}
