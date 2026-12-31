//! Runs `rust-analyzer scip` on a private copy of a revision (ADR 0014, ADR 0016).

use crate::process::{CommandRunner, ProcessError, ProcessLimits};
use crate::resolve::{SemanticInput, SemanticOutput, resolve};
use crate::scip::Index;
use cie_core::ProducerRef;
use prost::Message;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const RUST_ANALYZER_PRODUCER: &str = "cie-rust-analyzer-scip";
/// Platforms indexed unless configured otherwise, whatever platform CIE runs on.
pub const DEFAULT_TARGETS: [&str; 3] = [
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "x86_64-apple-darwin",
];
const MAX_INDEX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SemanticError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("cannot prepare the project copy: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsafe project path: {0:?}")]
    UnsafePath(String),
    #[error("index is larger than {MAX_INDEX_BYTES} bytes")]
    IndexTooLarge,
    #[error("unreadable index: {0}")]
    Decode(#[from] prost::DecodeError),
}

/// A file of the revision, source or not.
#[derive(Debug, Clone, Copy)]
pub struct ProjectFile<'a> {
    /// Project-relative, `/`-separated.
    pub path: &'a str,
    pub bytes: &'a [u8],
}

/// Resolves definitions and references for one language.
pub trait SemanticProvider: Send + Sync {
    /// Must be registered as a verifier for its facts to be accepted.
    fn id(&self) -> ProducerRef;

    /// Everything that the result depends on besides CIE's own code, as named values in a
    /// fixed order. Does not run the analysis.
    fn inputs(&self, project: &[ProjectFile]) -> Result<Vec<(String, String)>, SemanticError>;

    fn analyze(
        &self,
        project: &[ProjectFile],
        input: &SemanticInput,
    ) -> Result<SemanticOutput, SemanticError>;
}

#[derive(Debug, Clone)]
pub struct RustAnalyzerProvider {
    program: PathBuf,
    limits: ProcessLimits,
    version: String,
    targets: Vec<String>,
}

impl RustAnalyzerProvider {
    /// Finds out the version of `program`, which becomes part of the producer
    /// identity, because another version may resolve differently.
    pub fn detect(
        program: impl Into<PathBuf>,
        limits: ProcessLimits,
    ) -> Result<Self, SemanticError> {
        let program = program.into();
        let args = ["--version".to_owned()];
        let out = CommandRunner::new().run(&program, &args, &std::env::temp_dir(), &[], &limits)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let version = text.split_whitespace().nth(1).unwrap_or("unknown");
        Ok(Self {
            program,
            limits,
            version: version.to_owned(),
            targets: DEFAULT_TARGETS.map(str::to_owned).to_vec(),
        })
    }

    /// Replaces the build targets, given as Rust target triples. They need not be
    /// installed. Each adds one run of the indexer.
    pub fn with_targets(mut self, targets: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.targets = targets.into_iter().map(Into::into).collect();
        self
    }

    /// One index for each target, in order. They run at the same time, each with its
    /// own process limits. A project without a sign of platform-specific code is the
    /// same on every target, so it is indexed only for the first.
    pub fn index(&self, project: &[ProjectFile]) -> Result<Vec<Index>, SemanticError> {
        let needed = match names_a_platform(project) {
            true => self.targets.len(),
            false => 1,
        };
        std::thread::scope(|scope| {
            let runs: Vec<_> = self
                .targets
                .iter()
                .take(needed)
                .map(|target| scope.spawn(|| self.index_target(project, target)))
                .collect();
            runs.into_iter()
                .map(|run| match run.join() {
                    Ok(index) => index,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        })
    }

    fn index_target(&self, project: &[ProjectFile], target: &str) -> Result<Index, SemanticError> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        write_project(&root, project)?;
        let config = temp.path().join("config.json");
        std::fs::write(&config, indexer_config(&self.program, target))?;
        let output = temp.path().join("index.scip");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let args = [
            "scip".to_owned(),
            text(&root),
            "--output".to_owned(),
            text(&output),
            "--config-path".to_owned(),
            text(&config),
            "--num-threads".to_owned(),
            "2".to_owned(),
        ];
        // Untrusted manifests must not cause downloads.
        let env = [("CARGO_NET_OFFLINE".to_owned(), "true".to_owned())];
        CommandRunner::new().run(&self.program, &args, &root, &env, &self.limits)?;
        if std::fs::metadata(&output)?.len() > MAX_INDEX_BYTES {
            return Err(SemanticError::IndexTooLarge);
        }
        Ok(Index::decode(std::fs::read(&output)?.as_slice())?)
    }
}

impl SemanticProvider for RustAnalyzerProvider {
    fn id(&self) -> ProducerRef {
        let version = format!("{}+{}", env!("CARGO_PKG_VERSION"), self.version);
        ProducerRef::new(RUST_ANALYZER_PRODUCER, version)
    }

    fn inputs(&self, project: &[ProjectFile]) -> Result<Vec<(String, String)>, SemanticError> {
        let mentioned = mentioned_names(project);
        let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
        let read = project
            .iter()
            .filter(|file| is_code(file.path) || mentioned.contains(name(file.path).as_str()));
        let mut out: Vec<(String, String)> = read
            .map(|file| {
                let hash = blake3::hash(file.bytes).to_hex().to_string();
                (format!("file:{}", file.path), hash)
            })
            .collect();
        out.sort();
        let mut add = |name: &str, value: String| out.push((name.to_owned(), value));
        add("indexer", self.id().to_string());
        add("targets", self.targets.join(" "));
        add("limits", format!("{:?}", self.limits));
        for (name, value) in crate::computer::inputs(project, &self.limits) {
            add(name, value);
        }
        Ok(out)
    }

    fn analyze(
        &self,
        project: &[ProjectFile],
        input: &SemanticInput,
    ) -> Result<SemanticOutput, SemanticError> {
        Ok(resolve(input, &self.index(project)?, &self.id()))
    }
}

/// Whether any Rust file or manifest mentions a platform, in code or not. A false alarm
/// costs time only, so the words are broad.
fn names_a_platform(project: &[ProjectFile]) -> bool {
    const WORDS: [&str; 15] = [
        "target_", "[target", "::os::", "windows", "win32", "winapi", "unix", "linux", "libc",
        "macos", "darwin", "apple", "android", "wasm", "bsd",
    ];
    project
        .iter()
        .filter(|file| file.path.ends_with(".rs") || file.path.ends_with("Cargo.toml"))
        .any(|file| {
            let text = String::from_utf8_lossy(file.bytes).to_ascii_lowercase();
            WORDS.iter().any(|word| text.contains(word))
        })
}

/// `rust-analyzer scip` builds and runs build scripts and procedural macros even
/// when both are disabled in its configuration. Only replacing the build command
/// stops it, so it is replaced by one that prints a version (ADR 0014).
fn indexer_config(program: &Path, target: &str) -> String {
    serde_json::json!({
        "cargo": {
            "target": target,
            "buildScripts": {
                "enable": false,
                "overrideCommand": [program.to_string_lossy(), "--version"],
            },
        },
        "procMacro": { "enable": false },
    })
    .to_string()
}

/// Files that can make Cargo, rustup or rust-analyzer run a chosen program or
/// download a toolchain. They are left out of the copy.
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

fn is_safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            // Windows drops trailing dots and spaces, so `.cargo.` is `.cargo`.
            .all(|part| !part.is_empty() && part != "." && !part.ends_with(['.', ' ']))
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

/// Writes what the indexer reads: code, and files that code mentions. A project can hold
/// thousands of others, such as documents and images.
fn write_project(root: &Path, project: &[ProjectFile]) -> Result<(), SemanticError> {
    std::fs::create_dir_all(root)?;
    let mentioned = mentioned_names(project);
    for file in project {
        if !is_safe_path(file.path) {
            return Err(SemanticError::UnsafePath(file.path.to_owned()));
        }
        let name = file.path.rsplit('/').next().unwrap_or_default();
        let needed = is_code(file.path) || mentioned.contains(name);
        if !needed || is_tool_config(file.path) {
            continue;
        }
        let path = root.join(file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, file.bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_mention_of_a_platform_needs_every_target() {
        let names = |path, text: &str| {
            let bytes = text.as_bytes();
            names_a_platform(&[ProjectFile { path, bytes }])
        };
        assert!(!names("src/lib.rs", "#[cfg(test)] mod tests {}"));
        assert!(!names("README.md", "Runs on Windows."));
        assert!(names("src/lib.rs", "#[cfg(windows)] fn f() {}"));
        assert!(names("src/lib.rs", "use std::os::fd::AsFd;"));
        assert!(names("src/lib.rs", "#[cfg(target_pointer_width = \"64\")]"));
        assert!(names("a/Cargo.toml", "[target.'cfg(any())'.dependencies]"));
    }

    #[test]
    fn the_copy_holds_code_and_what_code_mentions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let files = [
            (
                "src/lib.rs",
                "const A: &str = include_str!(\"../docs/used.md\");",
            ),
            ("docs/used.md", ""),
            ("docs/other.md", ""),
            ("Cargo.toml", "[lib]\npath = 'src/odd.in'"),
            ("src/odd.in", ""),
        ]
        .map(|(path, text)| ProjectFile {
            path,
            bytes: text.as_bytes(),
        });
        write_project(temp.path(), &files).expect("write");
        for file in &files {
            let expected = file.path != "docs/other.md";
            assert_eq!(
                temp.path().join(file.path).exists(),
                expected,
                "{}",
                file.path
            );
        }
    }

    #[test]
    fn the_copy_stays_inside_and_leaves_out_tool_configuration() {
        let temp = tempfile::tempdir().expect("tempdir");
        for path in [
            "../x",
            "/x",
            "a/../x",
            "C:/x",
            "a\\..\\x",
            "",
            "a//b",
            ".cargo./config",
        ] {
            let file = ProjectFile { path, bytes: b"" };
            let result = write_project(temp.path(), &[file]);
            assert!(
                matches!(result, Err(SemanticError::UnsafePath(_))),
                "{path}"
            );
        }
        let files = [
            "src/lib.rs",
            ".cargo/config.toml",
            "sub/.Cargo/config",
            "rust-toolchain.toml",
            "sub/rust-analyzer.toml",
        ]
        // Mentioned by the code, so that only the rule for tools can leave them out.
        .map(|path| ProjectFile {
            path,
            bytes: br#""config.toml" "config" "rust-toolchain.toml" "rust-analyzer.toml""#,
        });
        write_project(temp.path(), &files).expect("write");
        assert!(temp.path().join("src/lib.rs").exists());
        for file in &files[1..] {
            assert!(!temp.path().join(file.path).exists(), "{}", file.path);
        }
    }
}
