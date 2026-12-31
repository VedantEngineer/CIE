//! Runs `rust-analyzer scip` on a private copy of a revision (ADR 0014, ADR 0016).

use crate::computer;
use crate::input::{Observation, SemanticInput, Tool, needed_files};
use crate::process::{CommandRunner, ProcessError, ProcessLimits};
use crate::scip::Index;
use cie_core::{Content, DuplicateKey, Known, Sorted};
use prost::Message;
use std::path::{Path, PathBuf};

pub const RUST_ANALYZER_PRODUCER: &str = "rust-analyzer";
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
    #[error("the input is ambiguous: {0}")]
    Duplicate(#[from] DuplicateKey),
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

/// Finds definitions and references for one language. It only reports what it found; the
/// resolver decides what is accepted.
pub trait SemanticProvider: Send + Sync {
    /// Under which name it may state facts. The input of a run names the same.
    fn name(&self) -> &str;

    /// Everything that a run now would use. Does not run the analysis. The tool is asked for its
    /// version each time, because it can be updated while CIE runs.
    fn observe(
        &self,
        project: &[ProjectFile],
        forced_runs: u64,
    ) -> Result<Observation, SemanticError>;

    /// The same after a run with `before`: every value and mark is looked up again.
    fn observe_again(&self, before: &Observation) -> Result<Observation, SemanticError>;

    /// Uses nothing but `input`. Gives one index for each platform it looked at.
    fn analyze(&self, input: &SemanticInput) -> Result<Vec<Index>, SemanticError>;
}

#[derive(Debug, Clone)]
pub struct RustAnalyzerProvider {
    program: PathBuf,
    limits: ProcessLimits,
    targets: Vec<String>,
}

impl RustAnalyzerProvider {
    /// Fails if `program` cannot be run.
    pub fn detect(
        program: impl Into<PathBuf>,
        limits: ProcessLimits,
    ) -> Result<Self, SemanticError> {
        let provider = Self {
            program: program.into(),
            limits,
            targets: DEFAULT_TARGETS.map(str::to_owned).to_vec(),
        };
        provider.version(&Known::Absent)?;
        Ok(provider)
    }

    fn version(&self, toolchain: &Known<String>) -> Result<String, SemanticError> {
        let args = ["--version".to_owned()];
        let env = computer::environment(toolchain);
        let folder = std::env::temp_dir();
        let out = CommandRunner::new().run(&self.program, &args, &folder, &env, &self.limits)?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Replaces the build targets, given as Rust target triples. They need not be
    /// installed. Each adds one run of the indexer.
    pub fn with_targets(mut self, targets: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.targets = targets.into_iter().map(Into::into).collect();
        self
    }

    fn look(
        &self,
        files: Sorted<String, Content>,
        toolchain: Known<String>,
        forced_runs: u64,
    ) -> Result<Observation, SemanticError> {
        let (version, computer) = std::thread::scope(|scope| {
            let version = scope.spawn(|| self.version(&toolchain));
            let computer = computer::look_up(&files, toolchain.clone(), &self.limits);
            let version = version.join();
            (
                version.unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                computer,
            )
        });
        let (computer, marks) = computer?;
        let input = SemanticInput {
            files,
            indexer: Tool {
                name: RUST_ANALYZER_PRODUCER.to_owned(),
                version: version?,
            },
            platforms: self.targets.clone(),
            limits: self.limits.clone(),
            computer,
            forced_runs,
        };
        Ok(Observation { input, marks })
    }

    fn index_target(&self, input: &SemanticInput, target: &str) -> Result<Index, SemanticError> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        write_project(&root, &input.files)?;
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
        let mut env = computer::environment(&input.computer.toolchain);
        // Untrusted manifests must not cause downloads.
        env.push(("CARGO_NET_OFFLINE".to_owned(), "true".to_owned()));
        CommandRunner::new().run(&self.program, &args, &root, &env, &input.limits)?;
        if std::fs::metadata(&output)?.len() > MAX_INDEX_BYTES {
            return Err(SemanticError::IndexTooLarge);
        }
        Ok(Index::decode(std::fs::read(&output)?.as_slice())?)
    }
}

impl SemanticProvider for RustAnalyzerProvider {
    fn name(&self) -> &str {
        RUST_ANALYZER_PRODUCER
    }

    fn observe(
        &self,
        project: &[ProjectFile],
        forced_runs: u64,
    ) -> Result<Observation, SemanticError> {
        let toolchain = computer::active_toolchain(&self.limits);
        self.look(needed_files(project)?, toolchain, forced_runs)
    }

    fn observe_again(&self, before: &Observation) -> Result<Observation, SemanticError> {
        let input = &before.input;
        let toolchain = input.computer.toolchain.clone();
        self.look(input.files.clone(), toolchain, input.forced_runs)
    }

    /// One index for each target, in order. They run at the same time, each with its
    /// own process limits. A project without a sign of platform-specific code is the
    /// same on every target, so it is indexed only for the first.
    fn analyze(&self, input: &SemanticInput) -> Result<Vec<Index>, SemanticError> {
        let needed = match names_a_platform(&input.files) {
            true => input.platforms.len(),
            false => 1,
        };
        std::thread::scope(|scope| {
            let targets = input.platforms.iter().take(needed);
            let runs: Vec<_> = targets
                .map(|target| scope.spawn(|| self.index_target(input, target)))
                .collect();
            runs.into_iter()
                .map(|run| match run.join() {
                    Ok(index) => index,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        })
    }
}

/// Whether any Rust file or manifest mentions a platform, in code or not. A false alarm
/// costs time only, so the words are broad.
fn names_a_platform(files: &Sorted<String, Content>) -> bool {
    const WORDS: [&str; 15] = [
        "target_", "[target", "::os::", "windows", "win32", "winapi", "unix", "linux", "libc",
        "macos", "darwin", "apple", "android", "wasm", "bsd",
    ];
    files
        .iter()
        .filter(|(path, _)| path.ends_with(".rs") || path.ends_with("Cargo.toml"))
        .any(|(_, content)| {
            let text = String::from_utf8_lossy(&content.0).to_ascii_lowercase();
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

fn is_safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            // Windows drops trailing dots and spaces, so `.cargo.` is `.cargo`.
            .all(|part| !part.is_empty() && part != "." && !part.ends_with(['.', ' ']))
}

fn write_project(root: &Path, files: &Sorted<String, Content>) -> Result<(), SemanticError> {
    std::fs::create_dir_all(root)?;
    for (path, content) in files.iter() {
        if !is_safe_path(path) {
            return Err(SemanticError::UnsafePath(path.clone()));
        }
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &content.0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(files: &[(&str, &str)]) -> Sorted<String, Content> {
        let content = |text: &str| Content(text.as_bytes().to_vec());
        Sorted::new(
            files
                .iter()
                .map(|(path, text)| ((*path).to_owned(), content(text))),
        )
        .unwrap()
    }

    #[test]
    fn only_a_mention_of_a_platform_needs_every_target() {
        let names = |path, text: &str| names_a_platform(&files(&[(path, text)]));
        assert!(!names("src/lib.rs", "#[cfg(test)] mod tests {}"));
        assert!(!names("README.md", "Runs on Windows."));
        assert!(names("src/lib.rs", "#[cfg(windows)] fn f() {}"));
        assert!(names("src/lib.rs", "use std::os::fd::AsFd;"));
        assert!(names("src/lib.rs", "#[cfg(target_pointer_width = \"64\")]"));
        assert!(names("a/Cargo.toml", "[target.'cfg(any())'.dependencies]"));
    }

    #[test]
    fn the_copy_is_the_input_and_stays_inside() {
        let temp = tempfile::tempdir().expect("tempdir");
        write_project(temp.path(), &files(&[("src/a/b.rs", "x")])).expect("write");
        assert_eq!(std::fs::read(temp.path().join("src/a/b.rs")).unwrap(), b"x");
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
            let result = write_project(temp.path(), &files(&[(path, "")]));
            assert!(
                matches!(result, Err(SemanticError::UnsafePath(_))),
                "{path}"
            );
        }
    }
}
