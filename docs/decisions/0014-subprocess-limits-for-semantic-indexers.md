# ADR 0014: Subprocess CPU, memory, and wall-clock limits for semantic indexers

- Status: Accepted (Phase 3)
- Date: 2026-12-24

## Context
Phase 3 runs external semantic indexers (starting with ust-analyzer scip) as sandboxed subprocesses. AGENTS.md requires CPU, memory, and wall-clock limits. The runner lives in cie-semantic; cie-worker invokes it (wiring deferred to Phase 6). The dev/CI environment is Windows; CI also runs on Linux.

## Decision
cie_semantic::process::CommandRunner enforces limits portably with a platform-specific hard-limit layer:

- **Wall clock (both):** spawn child, poll with 	ry_wait against a deadline (	okio time). On timeout kill the process (Unix: process group) and return Timeout. Stdout/stderr are drained through pipes with size caps to avoid deadlocks.
- **CPU (Linux):** set RLIMIT_CPU via pre_exec (setrlimit) to the configured CPU-seconds budget; kernel sends SIGXCPU then SIGKILL. Wall-clock remains a backstop.
- **CPU (Windows):** assign the child to a Job Object (CreateJobObjectW + SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_PROCESS_TIME / PerProcessUserTimeLimit in 100ns units) with KILL_ON_JOB_CLOSE. Job handle held for child lifetime. Wall-clock remains backstop.
- **Memory (Linux):** set RLIMIT_AS (and optionally RLIMIT_DATA) via pre_exec; runner reports limit/oom as limit failure.
- **Memory (Windows):** Job Object JOB_OBJECT_LIMIT_PROCESS_MEMORY / ProcessMemoryLimit (and job memory limit where needed). Exceeding limit fails allocations/terminates per job limits.
- **Isolation baseline (both):** no shell; explicit argv; explicit working directory; cleared/allowlisted env (only required toolchain vars plus caller allowlist); stdin null; stdout/stderr captured to files with size caps; non-zero exit is error with captured tail.
- **No network sandbox claim in Phase 3.** OS-level network denial is platform/tooling dependent; Phase 3 does not claim it. Stronger sandboxing (container/seccomp/AppContainer) is a Phase 6 hardening option.

## Consequences
- Same API/config on Windows and Linux; hard enforcement uses OS primitives where available, with wall-clock as universal backstop.
- Conservative defaults (CPU 120s, wall 180s, memory 2 GiB, output 16 MiB), configurable per run.
- Tests use a tiny fake command to assert timeout/exit handling without depending on rust-analyzer.
- Real rust-analyzer SCIP runs are bounded by the same runner (opt-in when tool present).
