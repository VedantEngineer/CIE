//! Everything that a semantic run may use (ADR 0024, section 1). The provider gets this value
//! and nothing else, and the stage may be skipped only if its fingerprint is the same.

use crate::process::ProcessLimits;
use crate::provider::{ProjectFile, SemanticError};
use cie_core::{Content, Fingerprint, Known, ProducerRef, Sorted};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::SystemTime;

/// A program that finds facts, as it names itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tool {
    pub name: String,
    /// The whole text, because two nightly builds can share their number.
    pub version: String,
}

/// A package of a lockfile that comes from outside the project.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub source: String,
}

/// What on this computer can change the result. Nothing else is seen (ADR 0021, section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Computer {
    /// Name of the Rust toolchain that every program of the run is given. Absent without rustup.
    pub toolchain: Known<String>,
    /// All that `rustc` says about its version.
    pub rust: Known<String>,
    /// Whether the sources of the standard library are there.
    pub standard_library: Known<bool>,
    /// Hash of each settings file that Cargo reads for this user.
    pub cargo_config_toml: Known<String>,
    pub cargo_config: Known<String>,
    /// Whether each package has been downloaded.
    pub packages: Sorted<LockedPackage, bool>,
}

impl Computer {
    /// Nothing was looked up, for a provider that needs nothing of the computer.
    pub fn unused() -> Self {
        Self {
            toolchain: Known::Absent,
            rust: Known::Absent,
            standard_library: Known::Absent,
            cargo_config_toml: Known::Absent,
            cargo_config: Known::Absent,
            packages: Sorted::default(),
        }
    }

    fn has_unknown(&self) -> bool {
        let Self {
            toolchain,
            rust,
            standard_library,
            cargo_config_toml,
            cargo_config,
            packages: _,
        } = self;
        standard_library.is_unknown()
            || [toolchain, rust, cargo_config_toml, cargo_config]
                .iter()
                .any(|value| value.is_unknown())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SemanticInput {
    /// Code, and files that code mentions. See `needed_files`.
    pub files: Sorted<String, Content>,
    pub indexer: Tool,
    /// In the order given, because a project without a sign of platform-specific code is
    /// indexed only for the first.
    pub platforms: Vec<String>,
    pub limits: ProcessLimits,
    pub computer: Computer,
    /// Raised to run the stage again although nothing seems to have changed.
    pub forced_runs: u64,
}

impl Fingerprint for SemanticInput {
    const DOMAIN: &'static str = "cie:input:semantic";
}

impl SemanticInput {
    /// Who signs what the run finds.
    pub fn producer(&self) -> ProducerRef {
        ProducerRef::new(&self.indexer.name, &self.indexer.version)
    }

    /// Whether something could not be read. The result is then not final.
    pub fn has_unknown(&self) -> bool {
        self.computer.has_unknown()
    }
}

/// When something was last changed, for what CIE can neither copy nor hold still. Compared before
/// and after a run, they show a change that was taken back. They are no part of the input: a
/// folder that was only copied would make good results useless.
pub type Marks = Sorted<PathBuf, Known<SystemTime>>;

/// What a run uses, and the marks from when this was looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub input: SemanticInput,
    pub marks: Marks,
}

impl Observation {
    /// Whether a run between the two used nothing but this input, as far as CIE can see.
    pub fn held_until(&self, after: &Self) -> bool {
        let unknown = self.input.has_unknown() || self.marks.values().any(Known::is_unknown);
        self == after && !unknown
    }
}

/// Files that can make Cargo, rustup or rust-analyzer run a chosen program or
/// download a toolchain. They are left out.
fn is_tool_config(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let mut parts = path.split('/');
    let file = path.rsplit('/').next().unwrap_or_default();
    parts.any(|part| part == ".cargo")
        || matches!(
            file,
            "rust-toolchain"
                | "rust-toolchain.toml"
                | "rust-analyzer.toml"
                | ".rust-analyzer.toml"
                | "rust-project.json"
                | ".rust-project.json"
        )
}

fn is_code(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or_default();
    file.ends_with(".rs") || matches!(file, "Cargo.toml" | "Cargo.lock")
}

/// File names that Rust code or a manifest mentions, as in `include_str!("../a.md")`.
fn mentioned_names<'a>(project: &[ProjectFile<'a>]) -> BTreeSet<&'a str> {
    let others = project.iter().filter(|file| !is_code(file.path));
    let names: BTreeSet<&str> = others
        .filter_map(|file| file.path.rsplit('/').next())
        .collect();
    let mut found = BTreeSet::new();
    for file in project.iter().filter(|file| is_code(file.path)) {
        let text = String::from_utf8_lossy(file.bytes);
        let words = text.split(['"', '\'', '/', '\\']);
        found.extend(words.filter_map(|word| names.get(word)));
    }
    found
}

/// The files that an indexer may read: code, and files that code mentions. A project can hold
/// thousands of others, such as documents and images.
pub fn needed_files(project: &[ProjectFile]) -> Result<Sorted<String, Content>, SemanticError> {
    let mentioned = mentioned_names(project);
    let needed = project.iter().filter(|file| {
        let name = file.path.rsplit('/').next().unwrap_or_default();
        (is_code(file.path) || mentioned.contains(name)) && !is_tool_config(file.path)
    });
    let files = needed.map(|file| (file.path.to_owned(), Content(file.bytes.to_vec())));
    Ok(Sorted::new(files)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(files: &[(&str, &str)]) -> Vec<String> {
        let files: Vec<ProjectFile> = files
            .iter()
            .map(|(path, text)| ProjectFile {
                path,
                bytes: text.as_bytes(),
            })
            .collect();
        needed_files(&files).unwrap().keys().cloned().collect()
    }

    #[test]
    fn code_and_what_code_mentions_is_needed() {
        let files = [
            (
                "src/lib.rs",
                "const A: &str = include_str!(\"../docs/used.md\");",
            ),
            ("docs/used.md", ""),
            ("docs/other.md", ""),
            ("Cargo.toml", "[lib]\npath = 'src/odd.in'"),
            ("src/odd.in", ""),
        ];
        let expected = ["Cargo.toml", "docs/used.md", "src/lib.rs", "src/odd.in"];
        assert_eq!(paths(&files), expected);
    }

    #[test]
    fn settings_of_tools_are_left_out() {
        // Mentioned by the code, so that only the rule for tools can leave them out.
        let text = r#""config.toml" "config" "rust-toolchain.toml" "rust-analyzer.toml""#;
        let files = [
            "src/lib.rs",
            ".cargo/config.toml",
            ".cargo/hidden.rs",
            "sub/.Cargo/config",
            "rust-toolchain.toml",
            "sub/rust-analyzer.toml",
        ]
        .map(|path| (path, text));
        assert_eq!(paths(&files), ["src/lib.rs"]);
    }

    #[test]
    fn a_path_given_twice_is_an_error() {
        let file = ProjectFile {
            path: "src/lib.rs",
            bytes: b"",
        };
        assert!(needed_files(&[file, file]).is_err());
    }
}
