//! What on this computer can change the result of rust-analyzer: the toolchain, Cargo's settings
//! and the packages that Cargo has downloaded. Nothing else is seen (ADR 0021, section 6).

use crate::process::{CommandRunner, ProcessLimits};
use crate::provider::ProjectFile;
use std::path::{Path, PathBuf};

fn folder(variable: &str, default: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(variable) {
        return Some(path.into());
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(default))
}

fn rustc(argument: &[&str], limits: &ProcessLimits) -> Option<String> {
    let arguments: Vec<String> = argument.iter().map(|text| (*text).to_owned()).collect();
    let folder = std::env::temp_dir();
    let run = CommandRunner::new().run(Path::new("rustc"), &arguments, &folder, &[], limits);
    Some(String::from_utf8_lossy(&run.ok()?.stdout).trim().to_owned())
}

/// Sub-folders of `parent`; Cargo has one for each registry.
fn folders(parent: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

/// One line for each package of the lockfiles that comes from outside, with a mark whether it
/// is there. Of a Git source, only the folder of its commit can be looked for.
fn packages(project: &[ProjectFile], cargo: &Path) -> String {
    let sources = folders(&cargo.join("registry/src"));
    let archives = folders(&cargo.join("registry/cache"));
    let checkouts: Vec<PathBuf> = folders(&cargo.join("git/checkouts"))
        .iter()
        .flat_map(|repository| folders(repository))
        .collect();
    let mut lines = Vec::new();
    for file in project {
        if file.path.rsplit('/').next() != Some("Cargo.lock") {
            continue;
        }
        let text = String::from_utf8_lossy(file.bytes);
        let Ok(lock) = text.parse::<toml::Table>() else {
            continue;
        };
        let packages = lock.get("package").and_then(|list| list.as_array());
        for package in packages.into_iter().flatten() {
            let field = |name: &str| package.get(name).and_then(|value| value.as_str());
            let (Some(name), Some(version), Some(source)) =
                (field("name"), field("version"), field("source"))
            else {
                continue;
            };
            let there = match source.strip_prefix("git+") {
                Some(git) => {
                    let commit = git.rsplit('#').next().unwrap_or_default();
                    checkouts.iter().any(|path| {
                        let folder = path.file_name().and_then(|name| name.to_str());
                        folder.is_some_and(|folder| commit.starts_with(folder))
                    })
                }
                None => {
                    let folder = format!("{name}-{version}");
                    let archive = format!("{folder}.crate");
                    sources.iter().any(|path| path.join(&folder).is_dir())
                        || archives.iter().any(|path| path.join(&archive).is_file())
                }
            };
            lines.push(format!("{name} {version} {source} {there}"));
        }
    }
    lines.sort();
    lines.dedup();
    lines.join("\n")
}

pub fn inputs(project: &[ProjectFile], limits: &ProcessLimits) -> Vec<(&'static str, String)> {
    let version = rustc(&["-vV"], limits).unwrap_or_default();
    let sysroot = rustc(&["--print", "sysroot"], limits).unwrap_or_default();
    let library = Path::new(&sysroot).join("lib/rustlib/src/rust/library");
    let cargo = folder("CARGO_HOME", ".cargo").unwrap_or_default();
    let settings = ["config.toml", "config"].map(|name| {
        let bytes = std::fs::read(cargo.join(name));
        bytes.map_or(String::new(), |bytes| {
            blake3::hash(&bytes).to_hex().to_string()
        })
    });
    vec![
        ("rust", version),
        ("standard library", library.is_dir().to_string()),
        ("cargo settings", settings.join(" ")),
        ("packages", packages(project, &cargo)),
    ]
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
        let project = [ProjectFile {
            path: "Cargo.lock",
            bytes: lock.as_bytes(),
        }];
        let before = packages(&project, cargo.path());
        assert_eq!(before.lines().count(), 2, "{before}");
        assert!(before.lines().all(|line| line.ends_with("false")));
        let registry = cargo.path().join("registry/src/index-1/serde-1.0.2");
        std::fs::create_dir_all(registry).unwrap();
        let checkout = cargo.path().join("git/checkouts/forked-1/0123456");
        std::fs::create_dir_all(checkout).unwrap();
        let after = packages(&project, cargo.path());
        assert!(after.lines().all(|line| line.ends_with("true")), "{after}");
    }
}
