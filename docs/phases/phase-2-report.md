# Phase 2 Report â€” AST Parsing and Entity Extraction

- Status: **Complete** (Gate A measured and passing; all quality gates green; no frozen decision changed)
- Date: 2026-12-23
- Scope: Phase 2 only (Rust syntax parsing, entity normalisation, relationship validation, graph persistence, parser fuzz/stress). No semantic relationships, documents, retrieval, incremental sync, API or SDK logic.
- Trigger: the user issued `Execute Phase 2 from AGENTS.md. Phase 1 was approved.`

## What was built

### `cie-parsing` (Producers layer)
- `LanguageAdapter` trait (RFC 0001 Â§9.2): `id() -> ProducerRef`,
  `supported_languages()`, `extract(&SourceArtifact, &ExtractionContext) ->
  Result<AdapterOutput, AdapterError>`, `max_grade() -> EvidenceGrade`.
- `SourceArtifact`, `ExtractionContext` (with `valid_from`, `crate_name`,
  `ParseLimits`), `AdapterOutput` (`batch`, `degraded`, `errors`, `stats`),
  `AdapterStats`, and `AdapterError` (`SizeLimit`, `TimeLimit`, `MemoryBudget`,
  `InvalidUtf8`, `Parser`).
- `RustAdapter` on `tree-sitter` 0.24 + `tree-sitter-rust` 0.23
  (ADR-0010 + follow-up): emits `Module`, `Type`, `Function`, `Test` entities and
  `CONTAINS` / `IMPORTS` relationships with `Structural` `SyntaxTree` evidence.
  **Extracted today (definitions only):** inline modules, type definitions
  (`struct`/`enum`/`trait`/`union`/`type`), free function definitions (any
  visibility, incl. private/`pub(crate)`), inherent impl methods, trait-impl
  method definitions, trait default-method definitions (bodies only;
  `function_signature_item` declarations excluded), nested function definitions
  inside function/method bodies, and `#[test]` items as `Test`.
  `#[cfg(...)]` duplicates get stable qualifiers. **Not extracted/resolved in
  Phase 2 (Phase 3):** CALLS/REFERENCES/IMPLEMENTS/DEFINES, type resolution,
  macro-generated items, cross-artifact symbol resolution.
- Error tolerance and limits: syntax errors produce a `degraded` partial batch
  with an explanatory `errors` entry; `ParseLimits` bounds size (8 MiB), time
  (2000 ms), visited nodes (200 000) and depth (256). Fatal errors are distinct
  from degraded parses; one bad artifact cannot abort a revision.
- Shared `conformance` suite (`assert_adapter_conformance`,
  `assert_error_tolerance`) checking determinism, derived IDs, revision scope,
  evidence grade ceiling, non-dangling evidence and error tolerance.
- Golden snapshot test (`tests/golden.rs` + `tests/golden/rust_sample.txt`),
  Gate A benchmark test (`tests/benchmark.rs`), and deterministic seeded
  fuzz/stress harness (`tests/fuzz.rs`, ADR-0012).

### `cie-entities` and `cie-relationships` (Derivation layer)
- `cie-entities::normalize_batch`: validates qualified names and revision
  ranges, recomputes `EntityKey`, `EvidenceId` and `RelationshipId` from the
  canonical RFC encodings, enforces method grade ceilings, and deterministically
  merges duplicate entities, relationships and evidence. `NormalizationStats`
  records merge counts.
- `cie-relationships`: canonical RFC 0001 Â§4 allowlist (`allowed_endpoints`,
  `is_endpoint_allowed`, including dynamic `SUPERSEDES` and runtime kinds),
  `validate_batch` rejecting dangling endpoints/evidence, unknown evidence IDs,
  wrong revisions, grade-ceiling violations and invalid ranges, and merging
  duplicate relationships; `select_by_grade` implements `min_grade` (static
  grades only) plus `RuntimeMode` (`Exclude` default, `Include`, `Only`).

### `cie-graph` (Persistence layer) and migration
- `GraphStore` trait and `PostgresGraphStore` (`crates/cie-graph/src/graph.rs`):
  `commit_extraction`, `load_entities`, `load_relationships`, `load_evidence`,
  all taking `&TenantScope` and an explicit `&RevisionId`; `GraphCommitStats`
  and `filter_relationships` (ADR-0011).
- `commit_extraction` normalises, validates against known entity kinds, and
  inserts into `evidence`, `entity`, `entity_version`, `relationship`,
  `relationship_version`, `relationship_evidence` in one transaction with
  `ON CONFLICT DO NOTHING` (idempotent). Readiness advances `pending` â†’
  `syntax_ready` only.
- `migrations/0003_phase2_graph.sql` is additive (no BOM, no changes to applied
  migrations); `tenant_id` leads every primary key; run explicitly via
  `cie_graph::migrate(&PgPool)`.
- `cie-core::ids::canonical_evidence_ref` implements the RFC 0001 Â§5 reference
  locator formatter, re-exported by `cie-evidence`; ID derivation uses it in
  both `cie-parsing` and `cie-entities`/`cie-relationships`.

### Integration test
- `adapters/local-blob-store/tests/graph.rs` runs the full vertical slice on
  the vendored walkdir benchmark: local-filesystem ingest â†’ Rust parse â†’
  normalise/validate â†’ PostgreSQL graph commit â†’ scoped reads, grade filtering,
  readiness check, tenant isolation, re-commit idempotence and atomic rejection
  of an invalid batch.

## Verification / metrics

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS |
| `cargo test --workspace` | PASS â€” 55 tests across 41 test binaries, including 3 PostgreSQL integration tests |
| `depcheck` on workspace | PASS â€” `depcheck: ok (17 workspace crates)` |
| `cargo deny check` | PASS â€” `advisories ok, bans ok, licenses ok, sources ok` |
| `cargo audit` | PASS â€” `Loaded 1685 security advisories`; `Scanning Cargo.lock for vulnerabilities (334 crate dependencies)` |

### Gate A: deterministic IDs and correct entities on the benchmark
Measured by `crates/cie-parsing/tests/benchmark.rs::walkdir_entity_extraction_meets_gate_a`
(walkdir 2.5.0, pinned sources; precision scored on exhaustively labeled files):

| Metric | Value |
|---|---|
| Entities / relationships / evidence | `126 / 119 / 162` |
| Label recall | `0.882` (`45/51`) |
| Exhaustive-file precision | `1.000` (`0` false positives) |
| Missing labels | `["Function:walkdir::WalkDir::into_iter"]` (trait method, out of ADR-0010 syntax surface) |
| Degraded files | `[]` |
| Evidence grade / method | `100% Structural` / `SyntaxTree` |
| Relationship kinds | `CONTAINS`, `IMPORTS`, all with evidence |
| Determinism | Identical `ExtractionBatch` across repeated extraction runs; fixed evidence/entity/relationship IDs |

Golden snapshot (`crates/cie-parsing/tests/golden/rust_sample.txt`) locks 9
entities, 9 relationships (`CONTAINS`, `IMPORTS`) and 11 `Structural` evidence
records on a representative Rust source file. Shared conformance suite passes
on the largest benchmark source file plus the error-tolerance corpus.

Parser fuzz/stress (`crates/cie-parsing/tests/fuzz.rs`): seed `0x0C1E_2026`,
14 corpus seeds, 250 mutations (`18` clean, `232` degraded, `0` panics or
conformance violations), plus explicit limit checks for `max_bytes`,
`max_time_ms`, `max_nodes`, `max_depth` and invalid UTF-8.

End-to-end PostgreSQL graph test (`adapters/local-blob-store/tests/graph.rs`):
18 Rust sources parsed (2 intentionally partial rename-fixture files degraded
and isolated), `237` entities, `220` relationships, `311` evidence records,
`1445` new graph rows on first commit, **`0` new rows on re-commit**, all
loaded rows revision- and tenant-scoped with structural evidence and readiness
`syntax_ready`; invalid batch rejected atomically.

## ADRs added

- `0010-rust-syntax-surface-and-parse-limits.md` â€” syntax surface, cfg
  disambiguation, `ParseLimits`, `AdapterOutput.degraded` semantics.
- `0011-phase2-graph-schema-and-commit.md` â€” additive Phase 2 schema,
  `GraphStore` trait, transactional idempotent commit, readiness progression.
- `0012-deterministic-fuzz-harness.md` â€” seeded mutation harness in place of
  `cargo-fuzz` (no C toolchain / LLVM in this environment).

## Deviations from plan

1. **Deterministic mutation harness instead of `cargo-fuzz`** â€” `libfuzzer-sys`
   cannot be built without `clang`/`gcc`/`cl` (same toolchain constraint as
   ADR-0005); recorded in ADR-0012. The harness is runnable by
   `cargo test -p cie-parsing --test fuzz` with reproducible seed/iteration
   controls.
2. **Narrow syntax surface** â€” Phase 2 emits plain `pub` + `#[test]` items and
   plain-`pub` inherent methods only; trait-impl methods, private helpers and
   out-of-line `mod foo;` edges are deferred to Phase 3's semantic resolution.
   Recorded in ADR-0010; the single missing benchmark label
   (`WalkDir::into_iter`) is a trait method and is tracked for Phase 3.
3. **Canonical evidence formatter placed in `cie-core`** â€” an initial draft
   placed `canonical_evidence_ref` in `cie-evidence`; corrected to
   `cie_core::ids::canonical_evidence_ref` (re-exported by `cie-evidence`) to
   match RFC 0001 Â§5 exactly. The RFC itself was not changed.
4. **Gate A threshold** â€” AGENTS.md states Gate A qualitatively ("deterministic
   IDs and correct entities"); the benchmark test asserts recall â‰¥ 0.85 and
   exhaustive precision â‰¥ 0.90 so the gate is machine-checkable. Measured
   `0.882` / `1.000`.

## Open questions (for later phases, not blockers)

- **Phase 3 semantic closure of the missing label.** `WalkDir::into_iter` comes
  from `impl Iterator for WalkDir`; SCIP-backed `IMPLEMENTS`/`DEFINES` should
  close this gap. Confirm at Phase 3 whether trait-impl methods should become
  `Function` entities with `Structural` syntax evidence or only `Verified`
  semantic edges.
- **Cross-artifact `IMPORTS` resolution.** The Rust adapter currently resolves
  `crate::`/`self::`/`super::` imports to modules in the same artifact;
  Phase 3/5 should resolve imports across artifacts and external crates
  (`ExternalDependency`).
- **Graph commit concurrency and retained revisions.** Phase 2 commits one
  revision at a time with `ON CONFLICT DO NOTHING`; Phase 5 must define
  invalidation/compaction of `entity_version`/`relationship_version` rows when
  workspace overlay revisions are replaced, without rewriting applied schema
  migrations.
- **Carried forward from Phase 1:** `git:<sha>` resolution when ingestion rules
  change, manifest-delta checkpoint threshold, symlinks/submodules, and
  production PostgreSQL TLS before deployment (Phase 6).

## State at phase end

All Phase 2 deliverables are complete, Gate A is measured and passing, ADRs
0010â€“0012 are recorded, every quality gate is green, and the working tree is
committed on top of `phase-1`. Phase 3 (semantic relationships and dependency
graph) is **not started** and requires explicit approval.

