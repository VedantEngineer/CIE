//! Copies a project file while CIE runs, and puts a copy in its place (ADR 0022, section 10).

use crate::folder::{self, Paths, open_file, sync_folder, with_ending};
use crate::project::{PATIENCE, Project, exclusively, known_version, whose};
use crate::{Result, StoreError, StoreOptions, check, events};
use cie_core::TenantScope;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

/// What belongs to a database besides itself.
const SIDES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Contents of `<project>.restore`: whether the project had a file before.
const REPLACES: &str = "replaces\n";
const IS_NEW: &str = "is new\n";

/// Everything that a restore does to files goes through this, so that a test can stop it
/// before each step, as if the program had been killed.
#[derive(Default)]
struct Disk {
    /// How many steps are left; `None` for all.
    left: Option<u32>,
}

impl Disk {
    fn step(&mut self) -> Result<()> {
        match &mut self.left {
            Some(0) => Err(std::io::Error::from(ErrorKind::Interrupted).into()),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<()> {
        self.step()?;
        std::fs::rename(from, to)?;
        Ok(sync_folder(to)?)
    }

    fn remove(&mut self, path: &Path) -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        self.step()?;
        match std::fs::remove_file(path) {
            // Two programs can clean up at the same moment.
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(sync_folder(path)?),
        }
    }

    fn remove_database(&mut self, path: &Path) -> Result<()> {
        // The database goes last. As long as it is there, the other files are its own.
        for side in SIDES {
            self.remove(&with_ending(path, side))?;
        }
        self.remove(path)
    }

    fn write(&mut self, path: &Path, text: &str) -> Result<()> {
        self.step()?;
        let mut file = open_file(path)?;
        // A program can be killed between these two.
        self.step()?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        Ok(sync_folder(path)?)
    }
}

/// SQLite's own check of a file that nobody writes to. Leaves no other files beside it.
async fn check_copy(path: &Path) -> Result<()> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(true);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    let found = integrity(&mut connection).await;
    connection.close().await?;
    found
}

async fn integrity(connection: &mut SqliteConnection) -> Result<()> {
    let query = sqlx::query_scalar("PRAGMA integrity_check");
    let found: Vec<String> = query.fetch_all(connection).await?;
    match found.first() {
        Some(first) if first != "ok" => Err(StoreError::Damaged(first.clone())),
        _ => Ok(()),
    }
}

fn must_be_free(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => {
            let message = format!("{} is already there", path.display());
            Err(StoreError::Refused(message))
        }
    }
}

/// Writes one state of the project to `target`. Others may write meanwhile.
pub async fn copy(project: &Project, target: &Path) -> Result<()> {
    must_be_free(target)?;
    let part = with_ending(target, ".part");
    must_be_free(&part)?;
    // Made here, because SQLite would not make it private.
    drop(folder::new_file(&part)?);
    let done = async {
        let name = part.to_str().ok_or_else(|| {
            let message = format!("{} is not valid Unicode", part.display());
            StoreError::Refused(message)
        })?;
        let mut connection = project.connect(PATIENCE).await?;
        let made = sqlx::query("VACUUM INTO ?").bind(name);
        let made = made.execute(&mut connection).await;
        connection.close().await?;
        made?;
        check_copy(&part).await?;
        open_file(&part)?.sync_all()?;
        must_be_free(target)?;
        std::fs::rename(&part, target)?;
        Ok(sync_folder(target)?)
    };
    let done = done.await;
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// Puts a copy in the place of the project, which may also have no file yet. What the project
/// got since the copy was made is lost.
pub async fn restore(options: &StoreOptions, scope: &TenantScope, copy: &Path) -> Result<()> {
    restore_with(options, scope, copy, &mut Disk::default()).await
}

async fn restore_with(
    options: &StoreOptions,
    scope: &TenantScope,
    copy: &Path,
    disk: &mut Disk,
) -> Result<()> {
    let _source = File::open(copy)?;
    let paths = folder::locate(options, scope, true)?;
    let _open = exclusively(&paths.open).await?;
    let _runner = exclusively(&paths.lock).await?;
    if is_unfinished(&paths)? {
        finish(&paths, scope, disk).await?;
    }
    clean(&paths, disk)?;
    let had_file = paths.database.exists();
    // One that cannot be read is what a restore is for.
    if let (true, Ok(found)) = (had_file, Project::found_version(&paths).await) {
        let known = known_version();
        if found > known {
            return Err(StoreError::OtherVersion { found, known });
        }
    }
    disk.step()?;
    if let Err(error) = prepare(&paths, scope, copy).await {
        clean(&paths, disk)?;
        return Err(error);
    }
    disk.write(&paths.restore, if had_file { REPLACES } else { IS_NEW })?;
    match finish(&paths, scope, disk).await? {
        None => Ok(()),
        Some(error) => Err(error),
    }
}

/// Makes `<project>.new` from the copy: the tables of this CIE, checked, and with new events.
async fn prepare(paths: &Paths, scope: &TenantScope, copy: &Path) -> Result<()> {
    let beside = ["-wal", "-journal"].map(|ending| with_ending(copy, ending));
    let has_data = |path: &&std::path::PathBuf| path.metadata().is_ok_and(|data| data.len() > 0);
    if let Some(newest) = beside.iter().find(has_data) {
        let message = format!(
            "{} is in use, or was not made by CIE: its newest changes are in {}",
            copy.display(),
            newest.display()
        );
        return Err(StoreError::Refused(message));
    }
    let (from, to) = (copy.to_owned(), paths.new.clone());
    let copied = tokio::task::spawn_blocking(move || {
        let mut to = folder::new_file(&to)?;
        std::io::copy(&mut File::open(from)?, &mut to)?;
        to.sync_all()
    });
    copied.await.map_err(std::io::Error::other)??;
    // Before anything is written to it.
    belongs(&paths.new, scope).await?;
    let new = Paths {
        database: paths.new.clone(),
        ..paths.clone()
    };
    let project = Project::over(new, scope, open_file(&paths.open)?);
    let done = async {
        project.update_tables().await?;
        let found = check::check(&project).await?;
        if !found.is_empty() {
            let more = found.len().saturating_sub(3);
            let mut text = found.into_iter().take(3).collect::<Vec<_>>().join("; ");
            if more > 0 {
                text.push_str(&format!("; and {more} more"));
            }
            return Err(StoreError::Damaged(text));
        }
        // Readers must notice, also those who have read every event of this copy.
        let mut transaction = project.write().await?;
        events::begin_anew(&mut transaction).await?;
        Ok(transaction.commit().await?)
    };
    let done = done.await;
    project.close().await;
    done?;
    if SIDES
        .iter()
        .any(|side| with_ending(&paths.new, side).exists())
    {
        let message = "the restored file could not be closed";
        return Err(StoreError::Refused(message.into()));
    }
    Ok(open_file(&paths.new)?.sync_all()?)
}

/// Whether the file is sound, belongs to this project, and is not of a newer CIE.
async fn belongs(database: &Path, scope: &TenantScope) -> Result<()> {
    if !database.exists() {
        return Err(StoreError::Damaged("the file is missing".into()));
    }
    let Some((owner, found)) = whose(database).await? else {
        return Err(StoreError::Refused("this is no project of CIE".into()));
    };
    let known = known_version();
    if owner != *scope {
        return Err(StoreError::OtherProject(database.to_owned()));
    }
    if found > known {
        return Err(StoreError::OtherVersion { found, known });
    }
    check_copy(database).await
}

/// Whether a restore began that now has to come to its end.
pub fn is_unfinished(paths: &Paths) -> Result<bool> {
    match std::fs::read_to_string(&paths.restore) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Ends a restore that another program began and did not survive. Needs both locks.
pub async fn finish_other(paths: &Paths, scope: &TenantScope) -> Result<()> {
    let mut disk = Disk::default();
    // If the restored file is no good, the old one is back, and that is an answer too.
    finish(paths, scope, &mut disk).await?;
    clean(paths, &mut disk)
}

/// Removes what a program left that was killed before its restore counted, or after its end.
/// Nobody else can be restoring, because that needs the project for itself alone.
pub fn clean_other(paths: &Paths) -> Result<()> {
    clean(paths, &mut Disk::default())
}

fn clean(paths: &Paths, disk: &mut Disk) -> Result<()> {
    disk.remove_database(&paths.new)?;
    disk.remove_database(&paths.old)
}

fn rename_database(from: &Path, to: &Path, endings: [&str; 4], disk: &mut Disk) -> Result<()> {
    for ending in endings {
        let from = with_ending(from, ending);
        if from.exists() {
            disk.rename(&from, &with_ending(to, ending))?;
        }
    }
    Ok(())
}

/// Goes on from wherever a restore stands. Returns why the old file is back, if it is.
async fn finish(paths: &Paths, scope: &TenantScope, disk: &mut Disk) -> Result<Option<StoreError>> {
    let had_file = match std::fs::read_to_string(&paths.restore)?.as_str() {
        REPLACES => true,
        IS_NEW => false,
        // Killed while writing it, so nothing was renamed yet.
        _ => {
            disk.remove(&paths.restore)?;
            return Ok(None);
        }
    };
    if paths.new.exists() {
        rename_database(
            &paths.database,
            &paths.old,
            ["", SIDES[0], SIDES[1], SIDES[2]],
            disk,
        )?;
        disk.rename(&paths.new, &paths.database)?;
    }
    let found = belongs(&paths.database, scope).await;
    match found {
        Ok(()) => {
            disk.remove(&paths.restore)?;
            disk.remove_database(&paths.old)?;
            Ok(None)
        }
        Err(error) => {
            give_back(paths, had_file, disk)?;
            Ok(Some(error))
        }
    }
}

fn give_back(paths: &Paths, had_file: bool, disk: &mut Disk) -> Result<()> {
    let is_given_back = had_file && !paths.old.exists();
    if !is_given_back && paths.database.exists() {
        disk.remove_database(&paths.database)?;
    }
    if had_file && paths.old.exists() {
        // The database last: until then it is clear that the other files are its own.
        rename_database(
            &paths.old,
            &paths.database,
            [SIDES[0], SIDES[1], SIDES[2], ""],
            disk,
        )?;
    }
    disk.remove(&paths.restore)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteStore;
    use cie_core::{ProjectId, TenantId};
    use cie_ingestion::RevisionStore;
    use cie_ingestion::ids::content_hash;
    use cie_sync::Events;
    use std::path::PathBuf;

    fn scope() -> TenantScope {
        let id = |c: char| c.to_string().repeat(64);
        TenantScope::new(TenantId::from_raw(id('a')), ProjectId::from_raw(id('b')))
    }

    /// Which of these contents the project has.
    async fn contents(store: &SqliteStore) -> String {
        let mut out = String::new();
        for text in ["1", "2"] {
            let hash = content_hash(text.as_bytes());
            if store.content(&scope(), &hash).await.is_ok() {
                out.push_str(text);
            }
        }
        out
    }

    /// A project with both contents, if it should exist, and a copy with only the first one.
    async fn setup(folder: &Path, exists: bool) -> PathBuf {
        let copy = folder.join("copy");
        let store = SqliteStore::new(folder.join("data"));
        store.store_contents(&scope(), &[b"1"]).await.unwrap();
        store.copy(&scope(), &copy).await.unwrap();
        store.store_contents(&scope(), &[b"2"]).await.unwrap();
        store.close().await;
        if !exists {
            std::fs::remove_dir_all(folder.join("data")).unwrap();
        }
        copy
    }

    fn paths(folder: &Path) -> Paths {
        let options = SqliteStore::new(folder.join("data")).options;
        folder::locate(&options, &scope(), true).unwrap()
    }

    fn files(folder: &Path) -> Vec<String> {
        let tenant = folder.join("data").join("a".repeat(64));
        let mut out: Vec<String> = std::fs::read_dir(tenant)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .map(|name| name.replace(&"b".repeat(64), ""))
            .collect();
        out.sort();
        out
    }

    /// Stops the restore before each of its steps. Whoever opens the project next finds the old
    /// or the new state, whole.
    #[tokio::test]
    async fn a_restore_that_is_killed_leaves_the_old_or_the_new_state() {
        for exists in [true, false] {
            let mut seen = Vec::new();
            for left in 0.. {
                let folder = tempfile::tempdir().unwrap();
                let copy = setup(folder.path(), exists).await;
                let store = SqliteStore::new(folder.path().join("data"));
                let mut disk = Disk { left: Some(left) };
                let done = restore_with(&store.options, &scope(), &copy, &mut disk).await;
                let state = match store.check(&scope()).await {
                    Ok(found) => {
                        assert_eq!(found, Vec::<String>::new(), "{left}");
                        contents(&store).await
                    }
                    Err(StoreError::UnknownProject) if !exists => "none".into(),
                    Err(error) => panic!("{left}: {error}"),
                };
                store.close().await;
                let mut left_over = files(folder.path());
                left_over.retain(|name| ![".db", ".lock", ".open"].contains(&name.as_str()));
                if state != "none" {
                    assert_eq!(left_over, Vec::<String>::new(), "{left}");
                }
                seen.push(state);
                if done.is_ok() {
                    break;
                }
            }
            let old = if exists { "12" } else { "none" };
            assert!(seen.len() > 5, "{seen:?}");
            assert_eq!(seen.first().unwrap(), old);
            assert_eq!(seen.last().unwrap(), "1");
            seen.dedup();
            assert_eq!(seen, [old, "1"], "only the step that counts decides");
        }
    }

    /// The restored file is damaged after it was checked, and the program is killed before each
    /// step in which the old file comes back.
    #[tokio::test]
    async fn a_restored_file_that_is_no_good_gives_way_to_the_old_one() {
        for exists in [true, false] {
            for left in 0.. {
                let folder = tempfile::tempdir().unwrap();
                let copy = setup(folder.path(), exists).await;
                let paths = paths(folder.path());
                if exists {
                    // As if a killed program had left them. Their database must get them back.
                    std::fs::write(with_ending(&paths.database, "-wal"), "").unwrap();
                }
                prepare(&paths, &scope(), &copy).await.unwrap();
                std::fs::write(&paths.new, "x".repeat(9_000)).unwrap();
                std::fs::write(with_ending(&paths.new, "-shm"), "x").unwrap();
                let mark = if exists { REPLACES } else { IS_NEW };
                std::fs::write(&paths.restore, mark).unwrap();
                let mut disk = Disk { left: Some(left) };
                let done = finish(&paths, &scope(), &mut disk).await;
                let store = SqliteStore::new(folder.path().join("data"));
                match store.check(&scope()).await {
                    Ok(found) => {
                        assert!(exists && found.is_empty(), "{left}: {found:?}");
                        assert_eq!(contents(&store).await, "12", "{left}");
                    }
                    Err(StoreError::UnknownProject) if !exists => {}
                    Err(error) => panic!("{left}: {error}"),
                }
                store.close().await;
                assert!(!paths.restore.exists() && !paths.old.exists());
                if let Ok(reason) = done {
                    assert!(reason.is_some());
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn the_same_copy_twice_begins_events_twice() {
        let folder = tempfile::tempdir().unwrap();
        let copy = setup(folder.path(), true).await;
        let store = SqliteStore::new(folder.path().join("data"));
        let mut generations = Vec::new();
        for _ in 0..3 {
            let at = store.event_position(&scope()).await.unwrap();
            assert_eq!(at.number, 0);
            generations.push(at.generation);
            store.restore(&scope(), &copy).await.unwrap();
        }
        generations.sort();
        generations.dedup();
        assert_eq!(generations.len(), 3);
    }
}
