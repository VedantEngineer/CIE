//! Looks up what on this computer can change the result of rust-analyzer: the toolchain, Cargo's
//! settings and the packages that Cargo has downloaded.

use crate::input::{Computer, LockedPackage, Marks};
use crate::process::{CommandRunner, ProcessError, ProcessLimits};
use cie_core::{Content, DuplicateKey, Known, Sorted};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

/// Where Cargo keeps what it has downloaded.
struct Downloads {
    /// Unpacked packages and their archives. Cargo has a folder for each registry.
    sources: Vec<PathBuf>,
    archives: Vec<PathBuf>,
    /// One folder for each repository, and in it one for each commit.
    repositories: Vec<PathBuf>,
    commits: Vec<PathBuf>,
}

impl Downloads {
    fn new(cargo: &Path) -> Self {
        let repositories = folders(&cargo.join("git/checkouts"));
        Self {
            sources: folders(&cargo.join("registry/src")),
            archives: folders(&cargo.join("registry/cache")),
            commits: repositories.iter().flat_map(|path| folders(path)).collect(),
            repositories,
        }
    }

    /// The places where the package lies: its archives, or else its folders. Of a Git source,
    /// only the folder of its commit can be looked for.
    fn places(&self, package: &LockedPackage) -> Vec<PathBuf> {
        if let Some(git) = package.source.strip_prefix("git+") {
            let commit = git.rsplit('#').next().unwrap_or_default();
            let is_commit = |path: &&PathBuf| {
                let folder = path.file_name().and_then(|name| name.to_str());
                folder.is_some_and(|folder| commit.starts_with(folder))
            };
            return self.commits.iter().filter(is_commit).cloned().collect();
        }
        let folder = format!("{}-{}", package.name, package.version);
        let archive = format!("{folder}.crate");
        let below = |parents: &[PathBuf], name: &str| -> Vec<PathBuf> {
            let paths = parents.iter().map(|parent| parent.join(name));
            paths.filter(|path| path.exists()).collect()
        };
        let archives = below(&self.archives, &archive);
        match archives.is_empty() {
            true => below(&self.sources, &folder),
            false => archives,
        }
    }

    /// Whether each package is there, and what to watch during the run.
    fn look_up(
        &self,
        locked: BTreeSet<LockedPackage>,
        cargo: &Path,
    ) -> (Vec<(LockedPackage, bool)>, BTreeSet<PathBuf>) {
        let (mut packages, mut watched) = (Vec::new(), BTreeSet::new());
        for package in locked {
            let places = self.places(&package);
            packages.push((package, !places.is_empty()));
            if !places.is_empty() {
                watched.extend(places);
                continue;
            }
            // It could appear in one of these and vanish again.
            watched
                .extend(["registry/src", "registry/cache", "git/checkouts"].map(|p| cargo.join(p)));
            let parents = [&self.sources, &self.archives, &self.repositories];
            watched.extend(parents.into_iter().flatten().cloned());
        }
        (packages, watched)
    }
}

fn mark(path: &Path) -> Known<SystemTime> {
    match std::fs::metadata(path).and_then(|data| data.modified()) {
        Ok(time) => Known::Value(time),
        Err(error) if error.kind() == ErrorKind::NotFound => Known::Absent,
        Err(_) => Known::Unknown,
    }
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
) -> Result<(Computer, Marks), DuplicateKey> {
    let (rust, sysroot) = std::thread::scope(|scope| {
        let rust = scope.spawn(|| ask("rustc", &["-vV"], &toolchain, limits));
        let sysroot = ask("rustc", &["--print", "sysroot"], &toolchain, limits);
        (rust.join().unwrap_or(Known::Unknown), sysroot)
    });
    let cargo = folder("CARGO_HOME", ".cargo").unwrap_or_default();
    let sysroot = sysroot.map(PathBuf::from);
    in_folders(files, toolchain, rust, sysroot, &cargo)
}

fn in_folders(
    files: &Sorted<String, Content>,
    toolchain: Known<String>,
    rust: Known<String>,
    sysroot: Known<PathBuf>,
    cargo: &Path,
) -> Result<(Computer, Marks), DuplicateKey> {
    let settings = ["config.toml", "config"].map(|name| cargo.join(name));
    let (packages, mut watched) = Downloads::new(cargo).look_up(locked(files.iter()), cargo);
    watched.extend(settings.clone());
    // `rustup` replaces this list with every update. Another toolchain than one of rustup has
    // none, and of it only the version is seen.
    watched.extend(
        sysroot
            .value()
            .map(|path| path.join("lib/rustlib/components")),
    );
    let marks = watched.into_iter().map(|path| {
        let mark = mark(&path);
        (path, mark)
    });
    let marks = Sorted::new(marks)?;
    let [cargo_config_toml, cargo_config] = settings.map(|path| file_hash(&path));
    let computer = Computer {
        toolchain,
        rust,
        standard_library: sysroot.map(|path| path.join("lib/rustlib/src/rust/library").is_dir()),
        cargo_config_toml,
        cargo_config,
        packages: Sorted::new(packages)?,
    };
    Ok((computer, marks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    const LOCK: &str = r#"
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

    fn look(folder: &Path) -> (Computer, Marks) {
        // Two workspaces of one project can use the same packages.
        let files = ["Cargo.lock", "sub/Cargo.lock"];
        let files = files.map(|path| (path.to_owned(), Content(LOCK.into())));
        let sysroot = Known::Value(folder.join("rust"));
        let files = Sorted::new(files).unwrap();
        let rust = Known::Value("1".into());
        in_folders(&files, Known::Absent, rust, sysroot, &folder.join("cargo")).unwrap()
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_download_changes_the_packages() {
        let folder = tempfile::tempdir().unwrap();
        let there = |computer: &Computer| computer.packages.values().copied().collect::<Vec<_>>();
        assert_eq!(there(&look(folder.path()).0), [false, false]);
        let cargo = folder.path().join("cargo");
        fs::create_dir_all(cargo.join("registry/src/index-1/serde-1.0.2")).unwrap();
        fs::create_dir_all(cargo.join("git/checkouts/forked-1/0123456")).unwrap();
        assert_eq!(there(&look(folder.path()).0), [true, true]);
    }

    #[test]
    fn a_settings_file_can_be_empty_absent_or_unreadable() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        assert_eq!(file_hash(&path), Known::Absent);
        fs::write(&path, "").unwrap();
        assert!(matches!(file_hash(&path), Known::Value(_)));
        // A folder cannot be read as a file.
        assert_eq!(file_hash(folder.path()), Known::Unknown);
    }

    /// Everything that ends as it was, so that the values alone show nothing.
    #[test]
    fn marks_show_a_change_that_was_taken_back() {
        let folder = tempfile::tempdir().unwrap();
        let at = |path: &str| folder.path().join(path);
        let archive = "cargo/registry/cache/index-1/serde-1.0.2.crate";
        write(&at("cargo/config.toml"), "[net]");
        write(&at("rust/lib/rustlib/components"), "rustc");
        write(&at(archive), "archive");
        // `forked` is missing, so its repository is watched.
        fs::create_dir_all(at("cargo/git/checkouts/forked-1")).unwrap();
        type Change<'a> = Box<dyn Fn() + 'a>;
        let again = |path: &str, text: &str| {
            let (path, text) = (at(path), text.to_owned());
            Box::new(move || {
                write(&path, "other");
                write(&path, &text);
            }) as Change
        };
        let changes: [(&str, Change); 6] = [
            ("settings", again("cargo/config.toml", "[net]")),
            (
                "an update of Rust",
                again("rust/lib/rustlib/components", "rustc"),
            ),
            ("a package", again(archive, "archive")),
            (
                "a download",
                Box::new(|| {
                    let commit = at("cargo/git/checkouts/forked-1/0123456");
                    fs::create_dir(&commit).unwrap();
                    fs::remove_dir(&commit).unwrap();
                }),
            ),
            (
                "a new repository",
                Box::new(|| {
                    let repository = at("cargo/git/checkouts/other");
                    fs::create_dir(&repository).unwrap();
                    fs::remove_dir(&repository).unwrap();
                }),
            ),
            ("nothing", Box::new(|| ())),
        ];
        for (name, change) in changes {
            let (before, marks) = look(folder.path());
            // Some file systems count time in steps of several milliseconds.
            std::thread::sleep(Duration::from_millis(30));
            change();
            let (after, marks_after) = look(folder.path());
            assert_eq!(before, after, "{name}");
            assert_eq!(marks == marks_after, name == "nothing", "{name}");
        }
    }
}
