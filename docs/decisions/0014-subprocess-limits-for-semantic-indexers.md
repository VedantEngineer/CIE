# ADR 0014: Subprocess CPU, memory, and wall-clock limits for semantic indexers

- Status: Accepted (Phase 3, amended with measured RLIMIT_AS and unsafe-module confinement)
- Date: 2026-12-24 (amended 2026-12-29)

> **Correction (2026-12-30).** Finding 3 below and the claim that build scripts and
> procedural macros never run were wrong. `rust-analyzer scip` ignores
> `buildScripts.enable` and `procMacro.enable` and ran both; the outputs were identical
> because the settings had no effect. The provider now also replaces the build command
> (`cargo.buildScripts.overrideCommand`) with one that only prints a version. The test
> `indexing_never_runs_project_code` proves with a real project that neither runs, on
> rust-analyzer 1.100 (Linux) and 1.101 (Windows). `.cargo/`, `rust-toolchain*`,
> `rust-analyzer.toml` and `rust-project.json` are left out of the indexed copy,
> because they can also choose a program to run. CI now installs `rust-analyzer` and
> fails if it is missing.

## Context

Phase 3 runs external semantic indexers (`rust-analyzer scip`) as sandboxed subprocesses. AGENTS.md requires CPU, memory, and wall-clock limits, and untrusted input rules require parsers and indexers to get size, time, and memory limits. The runner lives in `cie-semantic`; `cie-worker` invokes it from Phase 6. CI runs on `ubuntu-latest`; developer hosts run Windows and WSL Linux.

`rust-analyzer` and the limits it relies on have no pure safe-Rust standard API on either platform. AGENTS.md allows `#![forbid(unsafe_code)]` exceptions only for thin, ADR-justified FFI wrappers. Phase 3 review also required:
1. confining unsafe (`pre_exec`, Job Objects) to one small tested module;
2. checking `RLIMIT_AS` against a real `rust-analyzer scip` run on walkdir before choosing a value;
3. disabling build scripts and proc-macro expansion for the SCIP run, and recording the effect on macro-generated items in an ADR.

## Decision

### Runner and platform enforcement

`cie_semantic::process::CommandRunner` enforces limits portably with a platform-specific hard-limit layer:

- **Wall clock (both):** spawn child, poll `try_wait` against a deadline (`std::time::Instant`). On timeout kill the whole process tree (Unix: process group; Windows: Job Object + `TerminateJobObject`) and return `ProcessError::Timeout`. Stdout/stderr are drained concurrently on worker threads and capped in memory (draining continues after cap so the pipe never deadlocks; exceeding the cap returns `OutputTooLarge`).
- **CPU (Unix):** set `RLIMIT_CPU` via `pre_exec` (`setrlimit`) to `cpu_seconds`; the kernel sends SIGXCPU then SIGKILL. Wall-clock remains a backstop. Child is placed in a new process group with safe std `CommandExt::process_group(0)` so timeout kills grandchildren too.
- **CPU (Windows):** assign the child to a Job Object (`CreateJobObjectW` + `SetInformationJobObject` with `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`, `JOB_OBJECT_LIMIT_PROCESS_TIME` / `PerProcessUserTimeLimit` in 100 ns units) with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Job handle is held by an RAII `ChildGroupGuard` until the child has been reaped. Wall-clock remains a backstop.
- **Memory (Unix):** set `RLIMIT_AS` via `pre_exec` (`setrlimit`). Allocation failure in the child produces a non-zero exit (`NonZeroExit`) or signal termination.
- **Memory (Windows):** Job Object `JOB_OBJECT_LIMIT_PROCESS_MEMORY` (`ProcessMemoryLimit`). Exceeding it causes allocation failure in the child.
- **Fail closed:** if `attach_guard` (job creation/assignment on Windows) fails after spawn, the child is killed and reaped immediately and the run returns `ProcessError::LimitSetupFailed` rather than running unbounded.
- **Isolation baseline (both):** no shell; explicit argv; explicit working directory; `env_clear()` plus an explicit allowlist (`PATH`, `HOME`, `USERPROFILE`, `TMPDIR`/`TEMP`/`TMP`, `SystemRoot`, `ComSpec`, `PATHEXT`, `RUSTUP_HOME`, `CARGO_HOME`, `RUSTUP_TOOLCHAIN`) and caller-supplied `env` pairs; stdin null. Secrets, tokens, and unrelated host environment variables are not inherited.
- **No network sandbox claim in Phase 3.** OS-level network denial is platform/tooling dependent; Phase 3 does not claim it. The Phase 6 exit criterion (no hosted indexing of untrusted repositories until semantic indexers run in an isolated environment: no network, read-only source mount, non-root user) remains the requirement before untrusted code is indexed in hosted environments.

### Unsafe-code confinement

`cie-semantic` uses `#![deny(unsafe_code)]` at its crate root (not `forbid`, which cannot be overridden in a submodule). Unsafe code is confined to exactly one small module, `crates/cie-semantic/src/process/sys.rs` (`#![allow(unsafe_code)]`, ~180 lines). Every other module of `cie-semantic` inherits `deny(unsafe_code)`.

Rules inside `sys.rs`:
- Unix `pre_exec` closure captures only `Copy` integers and calls only `libc::setrlimit` (async-signal-safe, no allocation, no locks, no Rust destructors).
- Windows uses `ChildGroupGuard` owning a single `HANDLE`, closed exactly once in `Drop` via `CloseHandle`.
- `process` tests cover clean exit, non-zero exit with stderr tail, wall-clock timeout, output-cap without deadlock, memory-limit enforcement (256 MiB limit against a ~1 GiB allocator), and (Unix-only) CPU-limit enforcement.

### Measured `RLIMIT_AS` on `rust-analyzer scip` (walkdir)

Measured with `/usr/bin/time -v` and `ulimit -v` under WSL Ubuntu (rust-analyzer 1.100.0, Linux x86_64), working directory `tests/benchmark/walkdir` (pinned 2.5.0), command `rust-analyzer scip . --num-threads 2 [--config-path /tmp/ra-nobuild.json] --output <out>`:

| Mode | `RLIMIT_AS` (`ulimit -v`, KiB) | Outcome | Max RSS (KiB) | Wall time | SCIP size / SHA-256 |
|---|---|---|---|---|---|
| no build scripts / no proc macros | 2,097,152 (2 GiB) | **FAIL** (exit 134; thread-spawn panic during cache priming) | 509,160 | 2.96 s | none |
| no build scripts / no proc macros | 3,145,728 (3 GiB) | **OK** (exit 0) | 674,344 | 4.39 s | 477,519 B / `0f4fe1567957812ecb8c9255a580098c7f11026b2d956ecea537f76c4b24b91c` |
| default (build scripts + proc macros on) | 3,145,728 (3 GiB) | **OK** (exit 0) | 673,688 | 4.43 s | 477,519 B / `0f4fe1567957812ecb8c9255a580098c7f11026b2d956ecea537f76c4b24b91c` |
| no build scripts / no proc macros (no `ulimit` cap, 1st run with 2 threads) | unlimited | **OK** (exit 0) | ~674,000 | ~4.6 s | 477,519 B (same SHA-256) |

Findings:
1. `rust-analyzer` reserves large virtual address space for threads during cache priming: 2 GiB `RLIMIT_AS` fails even though resident memory stays under 510 MiB.
2. 3 GiB succeeds reliably. Default `memory_bytes` is therefore **4 GiB (`4_294_967_296` bytes)** (~33% headroom over 3 GiB) and default `num_threads` for the SCIP run is **2** (also keeps virtual thread-stack reservations low and deterministic).
3. The config file disables build scripts and proc-macro expansion via:
   `{"rust-analyzer.cargo.buildScripts.enable": false, "rust-analyzer.procMacro.enable": false}` passed with `--config-path`. Note: in rust-analyzer 1.100, `--disable-build-scripts` and `--disable-proc-macros` CLI flags are **not** supported on the `scip` subcommand (passing them fails with exit code 2 `unexpected flag`); `--config-path` is the supported mechanism.

### Effect of disabling build scripts and proc macros on macro-generated items

Disabling build scripts and proc-macro expansion means `rust-analyzer` **never executes untrusted build scripts (`build.rs`) or proc-macro dynamic libraries** while indexing. The trade-off is recall of code that only exists after compilation-time expansion:

- **Not affected:** handwritten items outside macro invocations (functions, structs, enums, traits, modules, `use` items) and non-`proc_macro` declarative macros that rust-analyzer expands internally (`macro_rules!`, e.g. walkdir's `itry!`) are still indexed. For walkdir — which has no `build.rs` and no proc-macro dependencies — the SCIP output is byte-identical with build scripts and proc macros disabled (same byte size and SHA-256 above).
- **Omitted from the SCIP symbol graph:** items synthesized by proc-macro derive or attribute macros (e.g. `#[tokio::main]`-generated async wrapper bodies, `#[derive(Serialize, Deserialize)]` `impl` blocks and their methods, `#[async_trait]`-rewritten trait methods) do not appear as separate `DEFINES`/bodies in SCIP. Handwritten `impl` or function headers annotated with an attribute remain visible, but references to methods generated only by a proc macro may resolve only to an incomplete symbol or be missing.
- **Build-script `OUT_DIR` code omitted:** `include!(concat!(env!("OUT_DIR"), ...))` cannot resolve without build-script `OUT_DIR` values, so types/functions defined only in `OUT_DIR` generated files (e.g. `tonic`/`prost` gRPC types) are missing from the semantic index.
- **Grading consequence:** semantic edges derived from SCIP stay at `Verified` for what SCIP resolves, but the SCIP index is a *partial* semantic index for proc-macro-heavy or `OUT_DIR`-generating crates. Missing semantic edges are a recall limitation, not a precision one; name-based or syntactic fallbacks must never be promoted to `Verified` to fill those gaps. Phase 6 sandboxing (no network, read-only source, non-root) is still required before any future policy could re-enable build scripts/proc macros on untrusted code.

### Defaults summary

`ProcessLimits::default()`:
- `cpu_seconds`: 120
- `memory_bytes`: 4 GiB (`4_294_967_296` bytes) — measured above
- `wall_timeout`: 180 s
- `max_output_bytes`: 16 MiB per stream (stdout and stderr capped separately)

## Consequences

- Same `CommandRunner` API and behavior on Windows and Unix; hard limits use OS primitives, wall-clock is the universal backstop, and pipe draining never deadlocks on verbose children.
- `cie-semantic` restricts unsafe code to `process::sys`; the confinement and its rationale are documented and reviewed here.
- Proc-macro-heavy crates will lose some semantic relationships (documented above and reported per grade on the walkdir benchmark); this is deliberate to avoid executing untrusted build scripts or proc macros in Phase 3.
- Real `rust-analyzer` integration tests are opt-in (skipped when `rust-analyzer` is absent or not opted in via environment variable) so CI does not depend on `rust-analyzer` being preinstalled on runners.
