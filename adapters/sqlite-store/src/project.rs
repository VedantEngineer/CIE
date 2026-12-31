//! One open project: its locks, its connections, and the version of its tables.

use crate::folder::{self, Paths, open_file};
use crate::{Result, StoreError, StoreOptions, copies, events, settings};
use cie_core::{ProjectId, TenantId, TenantScope};
use cie_evidence::Permissions;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Connection, Row, Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

const READERS: u32 = 4;
const WRITER_CACHE_KB: i64 = 32 * 1024;
const READER_CACHE_KB: i64 = 8 * 1024;
/// How long a writer waits for its turn.
pub const PATIENCE: Duration = Duration::from_secs(5);

/// The same for a finished result. Whoever writes as long as this must have hung.
const LONG_PATIENCE: Duration = Duration::from_secs(300);

/// Another connection writes, or in this program one has waited long for its turn.
fn is_busy(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|error| error.code());
    let code = code.and_then(|code| code.parse::<i64>().ok());
    matches!(error, sqlx::Error::PoolTimedOut) || code.is_some_and(|code| code & 0xff == 5)
}

pub struct Project {
    scope: TenantScope,
    writer: SqlitePool,
    readers: SqlitePool,
    paths: Paths,
    /// Says to other programs that the project is open. Dropped after the connections.
    _open: File,
}

pub fn bytes(hex: &str) -> Result<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16).map(|digit| digit as u8);
    let pair = |pair: &[u8]| Some(digit(pair[0])? << 4 | digit(*pair.get(1)?)?);
    let bytes: Option<Vec<u8>> = hex.as_bytes().chunks(2).map(pair).collect();
    match bytes {
        Some(bytes) if bytes.len() == 32 => Ok(bytes),
        _ => Err(StoreError::Refused(format!("{hex} is not an identifier"))),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn known_version() -> i64 {
    MIGRATIONS.iter().map(|m| m.version).max().unwrap_or(0)
}

fn options(paths: &Paths) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(&paths.database)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .foreign_keys(true)
        .busy_timeout(PATIENCE)
}

/// A connection counts only with all its settings, whatever opened it.
async fn verify(connection: &mut SqliteConnection, reads_only: bool) -> Result<()> {
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *connection)
        .await?;
    if mode != "wal" {
        return Err(StoreError::Setting("journal_mode"));
    }
    let query_only = i64::from(reads_only);
    for (name, sql, wanted) in [
        ("synchronous", "PRAGMA synchronous", 2),
        ("foreign_keys", "PRAGMA foreign_keys", 1),
        ("query_only", "PRAGMA query_only", query_only),
    ] {
        let value: i64 = sqlx::query_scalar(sql).fetch_one(&mut *connection).await?;
        if value != wanted {
            return Err(StoreError::Setting(name));
        }
    }
    Ok(())
}

fn pool(paths: &Paths, reads_only: bool) -> SqlitePool {
    let cache = if reads_only {
        READER_CACHE_KB
    } else {
        WRITER_CACHE_KB
    };
    let mut options = options(paths).pragma("cache_size", format!("-{cache}"));
    if reads_only {
        options = options.pragma("query_only", "ON");
    }
    SqlitePoolOptions::new()
        .max_connections(if reads_only { READERS } else { 1 })
        .min_connections(0)
        .idle_timeout(Duration::from_secs(60))
        .acquire_timeout(Duration::from_secs(30))
        .after_connect(move |connection, _| {
            Box::pin(async move {
                let checked = verify(connection, reads_only).await;
                checked.map_err(|error| sqlx::Error::Configuration(error.into()))
            })
        })
        // A question that was here before may have set a time limit.
        .before_acquire(|connection, _| {
            Box::pin(async move {
                connection.lock_handle().await?.remove_progress_handler();
                Ok(true)
            })
        })
        .connect_lazy_with(options)
}

/// The version of the tables, 0 for an empty file.
async fn version(connection: &mut SqliteConnection) -> Result<i64> {
    let sql = "SELECT count(*) FROM sqlite_schema WHERE name = 'project'";
    let tables: i64 = sqlx::query_scalar(sql).fetch_one(&mut *connection).await?;
    if tables == 0 {
        return Ok(0);
    }
    let version = sqlx::query_scalar("SELECT version FROM project")
        .fetch_optional(connection)
        .await?;
    Ok(version.unwrap_or(0))
}

/// Tries until `PATIENCE` is over, because another program may be creating the project.
async fn lock(
    file: &File,
    attempt: fn(&File) -> std::result::Result<(), TryLockError>,
) -> Result<()> {
    let start = std::time::Instant::now();
    loop {
        match attempt(file) {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(error)) => return Err(error.into()),
            Err(TryLockError::WouldBlock) if start.elapsed() >= PATIENCE => {
                return Err(StoreError::InUse);
            }
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

/// Opens a lock file and takes it for this program alone.
pub async fn exclusively(path: &Path) -> Result<File> {
    let file = open_file(path)?;
    lock(&file, File::try_lock).await?;
    Ok(file)
}

/// Whose project a file holds, and the version of its tables. `None` if it holds none. Writes
/// nothing, and does not see changes that still stand in a `-wal` beside it.
pub async fn whose(database: &Path) -> Result<Option<(TenantScope, i64)>> {
    let options = SqliteConnectOptions::new()
        .filename(database)
        .read_only(true)
        .immutable(true);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    let found = async {
        let version = version(&mut connection).await?;
        if version == 0 {
            return Ok(None);
        }
        let sql = "SELECT tenant, project FROM project";
        let row = sqlx::query(sql).fetch_one(&mut connection).await?;
        let scope = TenantScope::new(
            TenantId::from_raw(hex(row.try_get(0)?)),
            ProjectId::from_raw(hex(row.try_get(1)?)),
        );
        Ok(Some((scope, version)))
    };
    let found = found.await;
    connection.close().await?;
    found
}

impl Project {
    /// Opens nothing yet, and checks nothing.
    pub fn over(paths: Paths, scope: &TenantScope, open: File) -> Self {
        Self {
            scope: scope.clone(),
            writer: pool(&paths, false),
            readers: pool(&paths, true),
            paths,
            _open: open,
        }
    }

    pub async fn open(options: &StoreOptions, scope: &TenantScope, create: bool) -> Result<Self> {
        let paths = folder::locate(options, scope, create)?;
        let open = open_file(&paths.open)?;
        loop {
            lock(&open, File::try_lock_shared).await?;
            if copies::is_unfinished(&paths)? {
                open.unlock()?;
                lock(&open, File::try_lock).await?;
                let _runner = exclusively(&paths.lock).await?;
                // Another program may have done it while this one waited.
                if copies::is_unfinished(&paths)? {
                    copies::finish_other(&paths, scope).await?;
                }
                open.unlock()?;
                continue;
            }
            copies::clean_other(&paths)?;
            if !create && !paths.database.exists() {
                return Err(StoreError::UnknownProject);
            }
            let known = known_version();
            let found = Self::found_version(&paths).await?;
            if found > known {
                return Err(StoreError::OtherVersion { found, known });
            }
            if found == known {
                break;
            }
            // Only with the project for itself alone may a program change the tables.
            open.unlock()?;
            lock(&open, File::try_lock).await?;
            Self::update(&paths, scope).await?;
            open.unlock()?;
        }
        let project = Self::over(paths, scope, open);
        project.read().await?;
        Ok(project)
    }

    pub async fn found_version(paths: &Paths) -> Result<i64> {
        if !paths.database.exists() {
            return Ok(0);
        }
        let mut connection = SqliteConnection::connect_with(&options(paths)).await?;
        let found = version(&mut connection).await;
        connection.close().await?;
        found
    }

    async fn update(paths: &Paths, scope: &TenantScope) -> Result<()> {
        let _runner = exclusively(&paths.lock).await?;
        drop(open_file(&paths.database)?);
        let writer = pool(paths, false);
        let done = Self::migrate(&writer, scope).await;
        writer.close().await;
        done
    }

    async fn migrate(writer: &SqlitePool, scope: &TenantScope) -> Result<()> {
        // Another program may have done it while this one waited.
        let found = version(&mut *writer.acquire().await?).await?;
        if found >= known_version() {
            return Ok(());
        }
        MIGRATIONS.run(writer).await?;
        // With the version, so that a program that stops in between does both again.
        let mut transaction = writer.begin().await?;
        let has_changed = settings::update(&mut transaction, Permissions::standard()).await?;
        let sql = "INSERT INTO project (one, tenant, project, version) VALUES (1, ?, ?, ?) \
                   ON CONFLICT (one) DO UPDATE SET version = excluded.version";
        sqlx::query(sql)
            .bind(bytes(scope.tenant_id.as_str())?)
            .bind(bytes(scope.project_id.as_str())?)
            .bind(known_version())
            .execute(&mut *transaction)
            .await?;
        // Results of before may answer no more, or a migration has emptied the facts.
        let sql = "SELECT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'event') \
                   AND NOT EXISTS (SELECT 1 FROM result)";
        let is_emptied: bool = sqlx::query_scalar(sql).fetch_one(&mut *transaction).await?;
        let has_own_numbers = events::has_own_numbers(&mut transaction).await?;
        if has_changed || is_emptied || !has_own_numbers {
            events::begin_anew(&mut transaction).await?;
        }
        Ok(transaction.commit().await?)
    }

    /// Brings the tables to the version of this program, which must have the project for itself.
    pub async fn update_tables(&self) -> Result<()> {
        Self::migrate(&self.writer, &self.scope).await
    }

    pub fn scope(&self) -> &TenantScope {
        &self.scope
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// A connection of its own, for what must not share one.
    pub async fn connect(&self, wait: Duration) -> Result<SqliteConnection> {
        let options = options(&self.paths).busy_timeout(wait);
        Ok(SqliteConnection::connect_with(&options).await?)
    }

    pub async fn close(&self) {
        self.readers.close().await;
        self.writer.close().await;
    }

    /// Every transaction first makes sure that it is in the right file.
    async fn guard(&self, connection: &mut SqliteConnection) -> Result<()> {
        let row = sqlx::query("SELECT tenant, project, version FROM project")
            .fetch_one(connection)
            .await?;
        let own = [
            &self.scope.tenant_id.as_str(),
            &self.scope.project_id.as_str(),
        ];
        for (at, own) in own.into_iter().enumerate() {
            if hex(row.try_get::<&[u8], _>(at)?) != *own {
                let file = format!("{}.db", self.scope.project_id.as_str());
                return Err(StoreError::OtherProject(file.into()));
            }
        }
        let (found, known) = (row.try_get(2)?, known_version());
        if found != known {
            return Err(StoreError::OtherVersion { found, known });
        }
        Ok(())
    }

    /// All reading in it sees one state of the file.
    pub async fn read(&self) -> Result<Transaction<'static, Sqlite>> {
        let mut transaction = self.readers.begin().await?;
        self.guard(&mut transaction).await?;
        Ok(transaction)
    }

    /// For the program that runs the stages: tries again as long as others write. What took
    /// minutes to compute must not be lost because it had to wait.
    pub async fn write_patiently(&self) -> Result<Transaction<'static, Sqlite>> {
        let start = std::time::Instant::now();
        loop {
            match self.write().await {
                Err(StoreError::Database(error))
                    if is_busy(&error) && start.elapsed() < LONG_PATIENCE => {}
                done => return done,
            }
        }
    }

    pub async fn write(&self) -> Result<Transaction<'static, Sqlite>> {
        let mut transaction = self.writer.begin_with("BEGIN IMMEDIATE").await?;
        self.guard(&mut transaction).await?;
        Ok(transaction)
    }
}

pub fn json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|error| StoreError::Refused(error.to_string()))
}
