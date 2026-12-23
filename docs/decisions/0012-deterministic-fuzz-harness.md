# ADR 0012: Deterministic parser fuzz/stress harness

- Status: Accepted (Phase 2)
- Date: 2026-12-23

## Context
The Phase 2 work order asks for a parser fuzz target. This environment has no
`clang`, `gcc`, `cl` or `cc` compiler and no `cargo-fuzz`, so `libfuzzer-sys`
cannot be built (ADR-0005 recorded the same toolchain constraint for `gix`).
Parser robustness still needs repeatable, automatable coverage in CI.

## Decision
- Add `crates/cie-parsing/tests/fuzz.rs`: a seeded, deterministic
  mutation-based harness over a corpus of grammar fragments and the pinned
  benchmark Rust sources, using a small xorshift64* PRNG with no new crate
  dependencies. `CIE_FUZZ_SEED` and `CIE_FUZZ_ITERS` allow reproducing a failure
  or scaling a stress run; defaults are seed `0x0C1E_2026` and 250 iterations.
- Each generated input passes through `assert_adapter_conformance`, asserting no
  panic, identical output across repeated runs, valid derived IDs, evidence
  grade ceiling, and non-dangling evidence. Fatal limit/UTF-8 errors and
  degraded partial batches are both accepted, but a degraded result must explain
  itself.
- Explicit limit tests cover `max_bytes`, `max_time_ms`, `max_nodes`, `max_depth`
  and invalid UTF-8.

## Consequences
- `cargo test --workspace` runs the harness in CI with a stable seed; no
  external fuzz runtime or C toolchain is needed.
- If `cargo-fuzz` becomes available later, the same corpus and conformance
  assertions can back a libFuzzer target without changing the parser contract.
