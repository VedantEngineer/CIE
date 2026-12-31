# ADR 0010: Rust syntax surface and parser safety limits

- Status: Accepted (Phase 2)
- Date: 2026-12-23
- Amended by: ADR 0021 (Phase 5)
- Amended by: RFC 0002: trait-impl methods are named `Type::<Trait>::method`

> **Changed by [ADR 0016](0016-semantic-resolution-and-manifests.md):** trait methods
> declared without a body are now emitted as `Function` entities.

## Context
Phase 2 requires a Tree-sitter Rust adapter producing `Module`, `Type`,
`Function` and `Test` entities plus `CONTAINS` and `IMPORTS` relationships at
`Structural` grade. The plan also requires error-tolerant parsing, a `degraded`
flag, size/time/memory limits, per-file failure isolation, and a parser fuzz
target. The frozen RFC leaves the exact syntax surface of a syntax-only adapter
unspecified, and the development environment has no `clang`/`gcc`/`cl` or
`cargo-fuzz`, so LLVM libFuzzer targets cannot be built here.

## Decision
- The Rust adapter (`cie-parsing::RustAdapter`) emits plain `pub` items and
  `#[test]` functions, plus plain-`pub` inherent methods. `pub(crate)`,
  `pub(super)`, `pub(in ...)` and non-`pub` items, trait-impl methods, and
  `function_signature_item` declarations are skipped. A syntax adapter cannot
  reliably resolve trait dispatch, so keeping trait impls out avoids misleading
  `CALLS`/`IMPLEMENTS` claims at Structural grade.
- `#[cfg(...)]` duplicates receive stable qualifiers (`::unix`, `::windows`,
  `::other`, or a normalized/hashed cfg slug) so keys are deterministic and
  distinct.
- `module_path_from_file` maps `src/lib.rs` and `src/main.rs` to the crate root,
  `src/a/mod.rs`/`src/a.rs` to `<crate>::a`, `src/a/b.rs` to `<crate>::a::b`,
  and `tests/x.rs` to `<crate>::tests::x`. Out-of-line `mod foo;` declarations
  are not emitted as `CONTAINS` edges; they are resolved to their owning file
  module in a cross-artifact pass rather than dangling when the file is absent.
- `LanguageAdapter::extract` returns `Result<AdapterOutput, AdapterError>`:
  fatal `AdapterError` for size/time/UTF-8 failures and a `degraded`
  `AdapterOutput` with a partial batch for syntax errors or exhausted node/depth
  budgets. `errors` always explains a degraded result.
- `ParseLimits` bounds bytes (8 MiB), wall-clock time (2000 ms), visited nodes
  (200 000) and nesting depth (256). Byte/node/depth caps bound tree-sitter's
  allocations indirectly; tree-sitter does not expose an allocator hook.
- All evidence is `EvidenceMethod::SyntaxTree` at `EvidenceGrade::Structural`,
  with IDs derived from `cie_core::ids::canonical_evidence_ref` (RFC 0001 §5)
  and provenance `cie-rust-tree-sitter@<crate version>`.

## Consequences
- Phase 2 syntax scope is intentionally narrow: `Owner` and remaining semantic
  relationships, external dependencies and tests-to-function links arrive in
  Phase 3; document links in Phase 4.
- Inputs cannot make the parser allocate unbounded memory or spin indefinitely;
  per-file failure isolation prevents one bad artifact from aborting a revision.
- Determinism and evidence conformance are enforced by a shared conformance
  suite (`cie_parsing::conformance`) used by the golden and benchmark tests.
