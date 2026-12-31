//! Where the file of a project stands, and which places are refused.

use crate::{Result, StoreError, StoreOptions};
use cie_core::TenantScope;
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Paths {
    pub database: PathBuf,
    /// Held by the one program that runs the stages.
    pub lock: PathBuf,
    /// Shared by every program that has the project open.
    pub open: PathBuf,
    /// The three files of a restore (see `copies.rs`): what comes, what was, and a mark that
    /// the restore counts.
    pub new: PathBuf,
    pub old: PathBuf,
    pub restore: PathBuf,
}

/// Adds to a whole file name, as SQLite does for `-wal`.
pub fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

/// Makes sure that new and renamed files of the folder of `path` are on the disk. Windows
/// offers no such call.
pub fn sync_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        File::open(folder)?.sync_all()?;
    }
    let _ = path;
    Ok(())
}

fn is_identifier(text: &str) -> bool {
    let digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    text.len() == 64 && text.bytes().all(digit)
}

fn refuse_link(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(data) if data.file_type().is_symlink() => Err(StoreError::Link(path.to_owned())),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Finds the place of a project. Creates folder and lock files only if `create` is set.
pub fn locate(options: &StoreOptions, scope: &TenantScope, create: bool) -> Result<Paths> {
    let (tenant, project) = (scope.tenant_id.as_str(), scope.project_id.as_str());
    if !is_identifier(tenant) || !is_identifier(project) {
        return Err(StoreError::InvalidScope);
    }
    let folder = options.folder.join(tenant);
    let paths = Paths {
        database: folder.join(format!("{project}.db")),
        new: folder.join(format!("{project}.new")),
        old: folder.join(format!("{project}.old")),
        restore: folder.join(format!("{project}.restore")),
        lock: folder.join(format!("{project}.lock")),
        open: folder.join(format!("{project}.open")),
    };
    if !refuse_link(&folder)? && !create {
        return Err(StoreError::UnknownProject);
    }
    create_folder(&folder)?;
    let files = [&paths.database, &paths.lock, &paths.open];
    for path in files
        .into_iter()
        .chain([&paths.new, &paths.old, &paths.restore])
    {
        refuse_link(path)?;
    }
    if !create && !paths.database.exists() && !paths.restore.exists() {
        return Err(StoreError::UnknownProject);
    }
    let real = std::fs::canonicalize(&folder)?;
    match drive(&real) {
        Drive::Local => {}
        Drive::Unknown if options.allow_unknown_drive => {}
        Drive::Unknown | Drive::Network => return Err(StoreError::NotLocal(folder)),
    }
    Ok(paths)
}

#[cfg(unix)]
fn create_folder(folder: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)
}

#[cfg(not(unix))]
fn create_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)
}

/// Opens a file and creates it if needed, on Unix for its owner alone.
pub fn open_file(path: &Path) -> std::io::Result<File> {
    private(OpenOptions::new().create(true).truncate(false), path)
}

/// The same for a file that must not be there yet.
pub fn new_file(path: &Path) -> std::io::Result<File> {
    private(OpenOptions::new().create_new(true), path)
}

fn private(options: &mut OpenOptions, path: &Path) -> std::io::Result<File> {
    options.read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options.open(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drive {
    Local,
    Network,
    Unknown,
}

/// The full path of a folder on a network drive begins with `\\server`, also if the drive
/// has a letter.
#[cfg(windows)]
fn drive(real: &Path) -> Drive {
    use std::path::{Component, Prefix};
    match real.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => Drive::Local,
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => Drive::Network,
            _ => Drive::Unknown,
        },
        _ => Drive::Unknown,
    }
}

#[cfg(target_os = "linux")]
fn drive(real: &Path) -> Drive {
    match (std::fs::read_to_string("/proc/self/mounts"), real.to_str()) {
        (Ok(mounts), Some(real)) => drive_in(&mounts, real),
        _ => Drive::Unknown,
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn drive(_: &Path) -> Drive {
    Drive::Unknown
}

/// The kind of drive that `path` is on, by the list of `/proc/self/mounts`.
#[cfg(any(target_os = "linux", test))]
fn drive_in(mounts: &str, path: &str) -> Drive {
    const LOCAL: [&str; 16] = [
        "bcachefs", "btrfs", "exfat", "ext2", "ext3", "ext4", "f2fs", "fuseblk", "jfs", "ntfs3",
        "overlay", "ramfs", "tmpfs", "vfat", "xfs", "zfs",
    ];
    const NETWORK: [&str; 12] = [
        "9p",
        "afs",
        "ceph",
        "cifs",
        "fuse.glusterfs",
        "fuse.rclone",
        "fuse.sshfs",
        "gfs2",
        "nfs",
        "nfs4",
        "ocfs2",
        "smb3",
    ];
    let mut best = ("", 0);
    for line in mounts.lines() {
        let mut parts = line.split(' ').skip(1);
        let (Some(point), Some(kind)) = (parts.next(), parts.next()) else {
            continue;
        };
        let point = point.replace("\\040", " ").replace("\\011", "\t");
        let point = point.replace("\\012", "\n").replace("\\134", "\\");
        let root = point.trim_end_matches('/');
        let inside = path
            .strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        // Of two mounts at one place, the later one is what a program sees.
        if inside && root.len() + 1 >= best.1 {
            best = (kind, root.len() + 1);
        }
    }
    if LOCAL.contains(&best.0) {
        Drive::Local
    } else if NETWORK.contains(&best.0) {
        Drive::Network
    } else {
        Drive::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_innermost_mount_decides() {
        let mounts = "/dev/sda1 / ext4 rw 0 0\nsrv:/x /data nfs4 rw 0 0\n\
                      /dev/sdb /data/fast xfs rw 0 0\nC: /mnt/c 9p rw 0 0\n\
                      x /my\\040disk weirdfs rw 0 0\nt /over ext4 rw 0 0\nn /over cifs rw 0 0\n";
        for (path, kind) in [
            ("/home/me", Drive::Local),
            ("/data", Drive::Network),
            ("/data/slow", Drive::Network),
            ("/database", Drive::Local),
            ("/data/fast/x", Drive::Local),
            ("/mnt/c/Users", Drive::Network),
            ("/my disk/x", Drive::Unknown),
            ("/over/x", Drive::Network),
        ] {
            assert_eq!(drive_in(mounts, path), kind, "{path}");
        }
        assert_eq!(drive_in("", "/x"), Drive::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_are_recognised() {
        assert_eq!(drive(Path::new(r"\\?\C:\data")), Drive::Local);
        assert_eq!(drive(Path::new(r"\\?\UNC\server\share\x")), Drive::Network);
        assert_eq!(drive(Path::new(r"\\server\share\x")), Drive::Network);
    }
}
