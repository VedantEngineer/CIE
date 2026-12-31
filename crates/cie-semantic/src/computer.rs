//! Looks up what on this computer can change the result of rust-analyzer: the toolchain, Cargo's
//! settings and the packages that Cargo has downloaded.

use crate::input::{Computer, LockedPackage};
use crate::process::{CommandRunner, ProcessError, ProcessLimits};
use cie_core::{Content, DuplicateKey, Known, Sorted};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Every program of a run uses this Rust, whatever is chosen meanwhile.
const TOOLCHAIN: &str = "RUSTUP_TOOLCHAIN";

fn folder(variable: &str, default: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(variable) {
        return Some(path.into());
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(default))
}

fn ask(
    program: &str,
    arguments: &[&str],
    toolchain: &Known<String>,
    limits: &ProcessLimits,
) -> Known<String> {
    let arguments: Vec<String> = arguments.iter().map(|text| (*text).to_owned()).collect();
    let folder = std::env::temp_dir();
    let environment = environment(toolchain);
    let run = CommandRunner::new().run(program, &arguments, &folder, &environment, limits);
    match run {
        Ok(run) => Known::Value(String::from_utf8_lossy(&run.stdout).trim().to_owned()),
        Err(ProcessError::NotFound(_)) => Known::Absent,
        Err(_) => Known::Unknown,
    }
}

/// What makes a program of the run use the toolchain that was found before it.
pub fn environment(toolchain: &Known<String>) -> Vec<(String, String)> {
    let name = toolchain.value();
    name.map(|name| (TOOLCHAIN.to_owned(), name.clone()))
        .into_iter()
        .collect()
}

/// The toolchain that rustup would choose now.
pub fn active_toolchain(limits: &ProcessLimits) -> Known<String> {
    let found = ask(
        "rustup",
        &["show", "active-toolchain"],
        &Known::Absent,
        limits,
    );
    // `stable-x86_64-pc-windows-msvc (default)`
    found.map(|text| {
        let line = text.lines().next().unwrap_or_default();
        line.split(" (")
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    })
}

/// Sub-folders of `parent`; Cargo has one for each registry.
fn folders(parent: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

/// Every package of the lockfiles that comes from outside.
fn locked<'a>(files: impl Iterator<Item = (&'a String, &'a Content)>) -> BTreeSet<LockedPackage> {
    let mut out = BTreeSet::new();
    for (_, content) in files.filter(|(path, _)| path.rsplit('/').next() == Some("Cargo.lock")) {
        let text = String::from_utf8_lossy(&content.0);
        // Its content is part of the input, so a broken one needs nothing more here.
        let Ok(lock) = text.parse::<toml::Table>() else {
            continue;
        };
        let packages = lock.get("package").and_then(|list| list.as_array());
        out.extend(packages.into_iter().flatten().filter_map(|package| {
            let field = |name: &str| Some(package.get(name)?.as_str()?.to_owned());
            Some(LockedPackage {
                name: field("name")?,
                version: field("version")?,
                source: field("source")?,
            })
        }));
    }
    out
}

/// Whether each package is there. Of a Git source, only the folder of its commit can be looked
/// for.
fn packages(
    locked: BTreeSet<LockedPackage>,
    cargo: &Path,
) -> Result<Sorted<LockedPackage, bool>, DuplicateKey> {
    let sources = folders(&cargo.join("registry/src"));
    let archives = folders(&cargo.join("registry/cache"));
    let checkouts: Vec<PathBuf> = folders(&cargo.join("git/checkouts"))
        .iter()
        .flat_map(|repository| folders(repository))
        .collect();
    let is_there = |package: &LockedPackage| match package.source.strip_prefix("git+") {
        Some(git) => {
            let commit = git.rsplit('#').next().unwrap_or_default();
            checkouts.iter().any(|path| {
                let folder = path.file_name().and_then(|name| name.to_str());
                folder.is_some_and(|folder| commit.starts_with(folder))
            })
        }
        None => {
            let folder = format!("{}-{}", package.name, package.version);
            let archive = format!("{folder}.crate");
            sources.iter().any(|path| path.join(&folder).is_dir())
                || archives.iter().any(|path| path.join(&archive).is_file())
        }
    };
    Sorted::new(locked.into_iter().map(|package| {
        let there = is_there(&package);
        (package, there)
    }))
}

fn file_hash(path: &Path) -> Known<String> {
    match std::fs::read(path) {
        Ok(bytes) => Known::Value(blake3::hash(&bytes).to_hex().to_string()),
        Err(error) if error.kind() == ErrorKind::NotFound => Known::Absent,
        Err(_) => Known::Unknown,
    }
}

/// Looks everything up for a run with `toolchain`.
pub fn look_up(
    files: &Sorted<String, Content>,
    toolchain: Known<String>,
    limits: &ProcessLimits,
) -> Result<Computer, DuplicateKey> {
    let (rust, sysroot) = std::thread::scope(|scope| {
        let rust = scope.spawn(|| ask("rustc", &["-vV"], &toolchain, limits));
        let sysroot = ask("rustc", &["--print", "sysroot"], &toolchain, limits);
        (rust.join().unwrap_or(Known::Unknown), sysroot)
    });
    let standard_library = sysroot.map(|path| {
        Path::new(&path)
            .join("lib/rustlib/src/rust/library")
            .is_dir()
    });
    let cargo = folder("CARGO_HOME", ".cargo").unwrap_or_default();
    Ok(Computer {
        rust,
        standard_library,
        cargo_config_toml: file_hash(&cargo.join("config.toml")),
        cargo_config: file_hash(&cargo.join("config")),
        packages: packages(locked(files.iter()), &cargo)?,
        toolchain,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_changes_the_packages() {
        let cargo = tempfile::tempdir().unwrap();
        let lock = r#"
            [[package]]
            name = "own"
            version = "0.1.0"
            [[package]]
            name = "serde"
            version = "1.0.2"
            source = "registry+https://github.com/rust-lang/crates.io-index"
            [[package]]
            name = "forked"
            version = "0.3.0"
            source = "git+https://example.invalid/forked#0123456789abcdef"
        "#;
        let content = Content(lock.as_bytes().to_vec());
        // Two workspaces of one project can use the same packages.
        let paths = ["Cargo.lock".to_owned(), "sub/Cargo.lock".to_owned()];
        let locked = || locked(paths.iter().map(|path| (path, &content)));
        let before = packages(locked(), cargo.path()).unwrap();
        assert_eq!(before.values().collect::<Vec<_>>(), [&false, &false]);
        let registry = cargo.path().join("registry/src/index-1/serde-1.0.2");
        std::fs::create_dir_all(registry).unwrap();
        let checkout = cargo.path().join("git/checkouts/forked-1/0123456");
        std::fs::create_dir_all(checkout).unwrap();
        let after = packages(locked(), cargo.path()).unwrap();
        assert_eq!(after.values().collect::<Vec<_>>(), [&true, &true]);
    }

    #[test]
    fn a_settings_file_can_be_empty_absent_or_unreadable() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        assert_eq!(file_hash(&path), Known::Absent);
        std::fs::write(&path, "").unwrap();
        assert!(matches!(file_hash(&path), Known::Value(_)));
        // A folder cannot be read as a file.
        assert_eq!(file_hash(folder.path()), Known::Unknown);
    }
}
