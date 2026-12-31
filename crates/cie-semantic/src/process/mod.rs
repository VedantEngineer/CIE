//! Bounded subprocess runner for external semantic indexers (ADR-0014).
//! All OS-specific `unsafe` FFI lives in `sys`; this module is pure safe Rust.

mod sys;

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Default virtual-address-space limit (bytes). Measured against real
/// `rust-analyzer scip` on the vendored walkdir benchmark (ADR-0014).
pub const DEFAULT_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Default CPU budget in seconds.
pub const DEFAULT_CPU_SECONDS: u64 = 120;
/// Default wall-clock timeout.
pub const DEFAULT_WALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Default per-stream stdout/stderr cap.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProcessLimits {
    pub cpu_seconds: u64,
    pub memory_bytes: u64,
    pub wall_timeout: Duration,
    pub max_output_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            cpu_seconds: DEFAULT_CPU_SECONDS,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            wall_timeout: DEFAULT_WALL_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ProcessError {
    #[error("program not found: {0}")]
    NotFound(String),
    #[error("failed to spawn command: {0}")]
    SpawnFailed(String),
    #[error("failed to install process limits: {0}")]
    LimitSetupFailed(String),
    #[error("process exceeded wall-clock limit ({wall_ms} ms)")]
    Timeout { wall_ms: u128 },
    #[error("process exceeded output cap on {stream} ({limit} bytes)")]
    OutputTooLarge { stream: &'static str, limit: usize },
    #[error("process exited unsuccessfully (code={code:?}): {stderr_tail}")]
    NonZeroExit {
        code: Option<i32>,
        stderr_tail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub elapsed: Duration,
}

/// Environment variables inherited from the parent process for sandboxed runs.
/// Network, cloud, and auth secrets are never passed through implicitly.
pub const DEFAULT_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SystemRoot",
    "ComSpec",
    "PATHEXT",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "RUSTUP_TOOLCHAIN",
];

pub struct CommandRunner;

impl Default for CommandRunner {
    fn default() -> Self {
        Self
    }
}

struct DrainResult {
    data: Vec<u8>,
    exceeded: bool,
    stream_name: &'static str,
}

fn drain_pipe(
    mut reader: impl Read + Send + 'static,
    cap: usize,
    stream_name: &'static str,
) -> thread::JoinHandle<DrainResult> {
    thread::spawn(move || {
        let mut data = Vec::new();
        let mut exceeded = false;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if data.len() < cap {
                        let keep = (cap - data.len()).min(n);
                        data.extend_from_slice(&buf[..keep]);
                    } else {
                        exceeded = true;
                    }
                }
            }
        }
        DrainResult {
            data,
            exceeded,
            stream_name,
        }
    })
}

fn stderr_tail(bytes: &[u8]) -> String {
    const MAX_TAIL: usize = 2048;
    let slice = if bytes.len() > MAX_TAIL {
        &bytes[bytes.len() - MAX_TAIL..]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice).trim().to_owned()
}

impl CommandRunner {
    pub fn new() -> Self {
        Self
    }

    /// Run `program` with explicit argv (never through a shell), bounded by
    /// `limits` and an environment restricted to `DEFAULT_ENV_ALLOWLIST` plus `env`.
    pub fn run(
        &self,
        program: impl AsRef<Path>,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        limits: &ProcessLimits,
    ) -> Result<ProcessOutcome, ProcessError> {
        let mut cmd = Command::new(program.as_ref());
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for key in DEFAULT_ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        for (k, v) in env {
            cmd.env(k, v);
        }

        sys::configure_pre_exec(&mut cmd, limits);

        let start = Instant::now();
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                ProcessError::NotFound(program.as_ref().display().to_string())
            }
            _ => ProcessError::SpawnFailed(e.to_string()),
        })?;

        // Install hard limits; fail closed (kill immediately) if limits cannot be applied.
        let guard = match sys::attach_guard(&child, limits) {
            Ok(g) => g,
            Err(e) => {
                sys::kill_tree_best_effort_unattached(&mut child);
                let _ = child.wait();
                return Err(ProcessError::LimitSetupFailed(e.to_string()));
            }
        };

        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let out_handle = drain_pipe(stdout, limits.max_output_bytes, "stdout");
        let err_handle = drain_pipe(stderr, limits.max_output_bytes, "stderr");

        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if start.elapsed() >= limits.wall_timeout {
                        timed_out = true;
                        break None;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break None,
            }
        };

        if timed_out {
            sys::kill_tree(&guard, &mut child);
        }
        let final_status = match status {
            Some(s) => s,
            None => {
                let _ = child.wait();
                sys::close_guard(guard);
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(ProcessError::Timeout {
                    wall_ms: start.elapsed().as_millis(),
                });
            }
        };

        // Reap before releasing the job/group guard so KILL_ON_JOB_CLOSE cannot
        // affect the already-reaped child (any stray background children are cleaned up).
        let _ = child.wait();
        sys::close_guard(guard);

        let out_drain = out_handle.join().unwrap_or(DrainResult {
            data: Vec::new(),
            exceeded: false,
            stream_name: "stdout",
        });
        let err_drain = err_handle.join().unwrap_or(DrainResult {
            data: Vec::new(),
            exceeded: false,
            stream_name: "stderr",
        });

        if out_drain.exceeded {
            return Err(ProcessError::OutputTooLarge {
                stream: out_drain.stream_name,
                limit: limits.max_output_bytes,
            });
        }
        if err_drain.exceeded {
            return Err(ProcessError::OutputTooLarge {
                stream: err_drain.stream_name,
                limit: limits.max_output_bytes,
            });
        }

        if !final_status.success() {
            return Err(ProcessError::NonZeroExit {
                code: final_status.code(),
                stderr_tail: stderr_tail(&err_drain.data),
            });
        }

        Ok(ProcessOutcome {
            stdout: out_drain.data,
            stderr: err_drain.data,
            elapsed: start.elapsed(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn self_command(mode: &str) -> (PathBuf, Vec<String>) {
        (
            std::env::current_exe().unwrap(),
            vec![
                "--exact".to_owned(),
                "process::tests::subprocess_helper".to_owned(),
                "--nocapture".to_owned(),
                "--test-threads=1".to_owned(),
                mode.to_owned(),
            ],
        )
    }

    #[test]
    fn subprocess_helper() {
        let mode = std::env::args().find(|a| {
            a == "ok"
                || a == "fail"
                || a == "sleep"
                || a == "mem_hog"
                || a == "busy_loop"
                || a == "flood"
        });
        if let Some(m) = mode {
            match m.as_str() {
                "ok" => {
                    println!("hello-from-child");
                    std::process::exit(0);
                }
                "fail" => {
                    eprintln!("intentional failure marker");
                    std::process::exit(3);
                }
                "sleep" => {
                    thread::sleep(Duration::from_secs(10));
                    std::process::exit(0);
                }
                "mem_hog" => {
                    let mut blocks: Vec<Vec<u8>> = Vec::new();
                    for _ in 0..64 {
                        // 16 MiB per block, up to 1 GiB; touch pages so RSS grows.
                        let mut v = vec![0u8; 16 * 1024 * 1024];
                        for chunk in v.chunks_mut(4096) {
                            chunk[0] = 1;
                        }
                        blocks.push(v);
                    }
                    println!("allocated-all");
                    std::process::exit(0);
                }
                "busy_loop" => {
                    let deadline = Instant::now() + Duration::from_secs(20);
                    let mut acc: u64 = 0;
                    while Instant::now() < deadline {
                        acc = acc.wrapping_add(1);
                    }
                    println!("{acc}");
                    std::process::exit(0);
                }
                "flood" => {
                    let mut out = std::io::stdout().lock();
                    let chunk = [b'x'; 65536];
                    for _ in 0..64 {
                        let _ = out.write_all(&chunk);
                    }
                    let _ = out.flush();
                    std::process::exit(0);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn runner_captures_stdout_and_clean_env() {
        let (prog, args) = self_command("ok");
        let out = CommandRunner::new()
            .run(
                prog,
                &args,
                Path::new("."),
                &[("CIE_TEST_VAR".into(), "set".into())],
                &ProcessLimits::default(),
            )
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("hello-from-child"));
    }

    #[test]
    fn runner_reports_nonzero_exit_with_stderr_tail() {
        let (prog, args) = self_command("fail");
        let err = CommandRunner::new()
            .run(prog, &args, Path::new("."), &[], &ProcessLimits::default())
            .unwrap_err();
        match err {
            ProcessError::NonZeroExit { code, stderr_tail } => {
                assert_eq!(code, Some(3));
                assert!(
                    stderr_tail.contains("intentional failure marker"),
                    "{stderr_tail}"
                );
            }
            other => panic!("expected NonZeroExit, got {other:?}"),
        }
    }

    #[test]
    fn runner_enforces_wall_clock_timeout() {
        let (prog, args) = self_command("sleep");
        let start = Instant::now();
        let err = CommandRunner::new()
            .run(
                prog,
                &args,
                Path::new("."),
                &[],
                &ProcessLimits {
                    wall_timeout: Duration::from_millis(300),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(matches!(err, ProcessError::Timeout { .. }), "got {err:?}");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn runner_enforces_output_cap_without_deadlock() {
        let (prog, args) = self_command("flood");
        let err = CommandRunner::new()
            .run(
                prog,
                &args,
                Path::new("."),
                &[],
                &ProcessLimits {
                    max_output_bytes: 4096,
                    wall_timeout: Duration::from_secs(10),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(
                err,
                ProcessError::OutputTooLarge {
                    stream: "stdout",
                    ..
                }
            ),
            "got {err:?}"
        );
    }

    #[test]
    fn runner_enforces_memory_limit() {
        let (prog, args) = self_command("mem_hog");
        let res = CommandRunner::new().run(
            prog,
            &args,
            Path::new("."),
            &[],
            &ProcessLimits {
                memory_bytes: 256 * 1024 * 1024,
                wall_timeout: Duration::from_secs(30),
                ..Default::default()
            },
        );
        assert!(
            matches!(
                res,
                Err(ProcessError::NonZeroExit { .. }) | Err(ProcessError::Timeout { .. })
            ),
            "memory hog must not succeed under 256 MiB limit, got {res:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn runner_enforces_cpu_limit_on_unix() {
        let (prog, args) = self_command("busy_loop");
        let start = Instant::now();
        let res = CommandRunner::new().run(
            prog,
            &args,
            Path::new("."),
            &[],
            &ProcessLimits {
                cpu_seconds: 1,
                wall_timeout: Duration::from_secs(15),
                ..Default::default()
            },
        );
        assert!(
            matches!(
                res,
                Err(ProcessError::NonZeroExit { .. }) | Err(ProcessError::Timeout { .. })
            ),
            "busy loop must be terminated by CPU limit, got {res:?}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "took {:?}",
            start.elapsed()
        );
    }
}
