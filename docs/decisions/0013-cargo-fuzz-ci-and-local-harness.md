# ADR 0013: Parser fuzzing uses cargo-fuzz on Linux CI; seeded harness locally

- Status: Accepted (Phase 2 follow-up)
- Date: 2026-12-24

## Context
Phase 2 added a deterministic seeded fuzz/stress harness (crates/cie-parsing/tests/fuzz.rs, ADR-0012) because cargo-fuzz was not available locally. Follow-up review asked for the actual reason and for a scheduled cargo-fuzz job.

Tree-sitter is C code compiled by the cc crate during normal builds; that works in this environment. The actual blocker for cargo-fuzz on this Windows dev host is missing LLVM/libFuzzer toolchain support and the cargo-fuzz binary (libFuzzer-based targets require a supported clang/libFuzzer setup; cargo-fuzz is not installed here). The seeded harness therefore remains the portable local/CI cargo test safety net.

## Decision
- Keep crates/cie-parsing/tests/fuzz.rs as the deterministic, seed-controlled local stress harness (runs in cargo test --workspace).
- Add a libFuzzer target at `fuzz/fuzz_targets/parse_rust.rs` (cie-parsing-fuzz, parse_rust) that feeds arbitrary bytes through RustAdapter with tight parse limits and asserts the adapter conformance invariants.
- Add .github/workflows/fuzz.yml: scheduled weekly (and manual dispatch) on ubuntu-latest, installs nightly + cargo-fuzz, and runs `cargo +nightly fuzz run parse_rust --target x86_64-unknown-linux-gnu -- -max_total_time=300 -rss_limit_mb=4096` (fixed time budget).
- Pass `--target x86_64-unknown-linux-gnu` explicitly: cargo-fuzz defaults to `x86_64-unknown-linux-musl` on Linux, and `-Zsanitizer=address` fails there with "sanitizer is incompatible with statically linked libc" (plus missing `core`/`std`/`alloc` for the target). The glibc target has the nightly rust-std component by default.

## Consequences
- CI gets real coverage-guided fuzzing on Linux without requiring LLVM/libFuzzer on Windows developer machines.
- The local deterministic harness still reproduces failures by seed/iteration count and runs under normal tests.
- If a libFuzzer crash is found, the failing input is minimized/replayed through the same adapter conformance path and added as a regression test.
