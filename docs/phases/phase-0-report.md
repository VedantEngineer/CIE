# Phase 0 Report — Canonical Knowledge Model & Architecture RFC

- Status: **Complete, including post-approval cleanup** (RFC 0001 approved with one applied change; ADRs 0001–0004 confirmed and frozen)
- Date: 2026-12-21
- Scope: Phase 0 only (no indexing, parsing, or storage logic)
- Trigger: the user issued `Execute Phase 1` after confirming the grade change and the `phase-0` tag.

## Approval state

- `docs/rfc/0001-canonical-model.md`: approved with the evidence-grade change below; the change is applied and the document is frozen.
- `docs/decisions/0001-0004`: confirmed and frozen. ADR-0002 was amended to match the grade change.
- Grade change explicitly confirmed by the user.
- `AGENTS.md` rule 11, default 2 and the reference summary were amended to the four-static-grades model; `docs/architecture.md` carries a header note that RFC 0001 is authoritative where the documents differ.
- The `phase-0` tag was created at the Phase 0 HEAD and then moved to include the cleanup commits.

## What was built

### Workspace / scaffolding
- Cargo workspace (`resolver = 2`, Rust edition 2024, stable toolchain) with **13 crates + 2 apps + 1 tooling crate**:
  - Crates: `cie-core`, `cie-evidence`, `cie-ingestion`, `cie-parsing`, `cie-semantic`, `cie-documents`, `cie-entities`, `cie-relationships`, `cie-graph`, `cie-indexing`, `cie-retrieval`, `cie-sync`, `cie-sdk`
  - Apps: `cie-api`, `cie-worker` (compiling stubs)
  - Tooling: `tools/depcheck` (dependency-direction CI check)
- `adapters/` layout: `languages/`, `repositories/`, `vector-stores/`, `document-formats/`, `domain-extensions/`.
- `migrations/` created (empty, for Phase 1+).
- `docs/architecture.md` (exported plan) and `AGENTS.md` (work order) at repo root.
- `.gitignore` ignores `target/`; `Cargo.lock` is committed.

### `cie-core` (no I/O)
- Typed ID newtypes: `TenantId`, `ProjectId`, `RevisionId`, `ArtifactId`, `EntityKey`, `RelationshipId`, `EvidenceId` (private inner values).
- Canonical model: `Artifact`, `Entity`, `Relationship`, `Evidence`, `ExtractionBatch`, `SourceSpan`, `ProducerRef`, `SymbolId`, `Attributes`.
- Enums: `ArtifactKind`, `EntityKind` (core + namespaced extension), `RelationshipKind` (core + namespaced extension), `EvidenceGrade` (**four static grades**), `EvidenceMethod`, `Language`, `RuntimeMode`.
- `Evidence.static_grade: Option<EvidenceGrade>` — `None` means runtime/operational evidence, tracked separately.
- `RelationshipKind::is_runtime()` marks `OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`.
- Revision types: `RevisionRef`, `RevisionKind`, `RevisionRange` (half-open), `ReadinessLevel`, `TenantScope`, `ResolvedRevision`.
- Deterministic ID derivation (blake3, domain-separated) per ADR-0004.
- `CieError` invariants: invalid range, grade ceiling, missing evidence, invalid ref/id.

### `cie-evidence`
- `ProducerRegistration` (producer identity + static ceiling + verifier flag).
- `effective_static_grade()` — strongest **static** evidence only; runtime evidence ignored.
- `has_runtime_evidence()` — independent runtime presence check.
- `enforce_static_grade_ceiling()` — rejects static ceiling exceed / unverified `Verified`; runtime evidence is exempt.
- `can_promote_static()` — no implicit promotion; runtime evidence never promotes.
- `default_static_ceiling_for_method()` mapping, with `RuntimeObservation => None`.

### Evidence grade change (approved, applied, frozen)

Static ordering: `Inferred < Structural < Declared < Verified` (`0 < 1 < 2 < 3`).
`Operational` is **not** in the ordering; it is runtime evidence and never raises effective static grade.

| Grade | Rank | Class | Produced by | Example |
|---|---:|---|---|---|
| Inferred | 0 | Static | Heuristic / LLM / unverified assertion | Name-based test match |
| Structural | 1 | Static | Syntax-tree analysis | Function contained in module |
| Declared | 2 | Static | Manifest/lockfile/explicit doc reference | Cargo dependency, explicit doc link |
| Verified | 3 | Static | Compiler/semantic index resolution | SCIP-resolved call/definition |
| Operational | n/a | Runtime (separate) | Runtime observation with provenance | Deployment record / observed span |

Static minimum-grade filter (`min_grade` applies to static grades only):

| min_grade | Includes | Excludes |
|---|---|---|
| Inferred | Inferred, Structural, Declared, Verified | (none) |
| Structural | Structural, Declared, Verified | Inferred |
| Declared | Declared, Verified | Inferred, Structural |
| Verified | Verified only | Inferred, Structural, Declared |

Runtime selection is orthogonal to `min_grade`:

| runtime mode | Static relationships | Runtime relationships |
|---|---|---|
| `Exclude` (default) | Returned when they pass `min_grade` | Never returned |
| `Include` | Returned when they pass `min_grade` | Returned (runtime evidence tracked separately) |
| `Only` | Never returned | Returned |

### Dependency-direction CI check
- `tools/depcheck` reads `cargo metadata` and enforces downward-only layer dependencies
  (Foundation → Provenance → Producers → Derivation → Persistence → Sync+Query → Entry; Tooling isolated).
- Flags unknown workspace crates, adapter-crate deps, and all same-layer deps.
- **No same-layer exception.** Shared query/response DTOs live in `cie-core`; `CodeIntelligence` lives in `cie-sdk`
  and uses core DTOs. `cie-api`/`cie-worker` depend downward on `cie-sdk`/`cie-core` — no exception needed.
- Deliberate bad-dependency test (verified): adding `cie-graph` (Persistence) to `cie-parsing` (Producers) failed with
  `cie-parsing (Producers) depends on cie-graph (Persistence) which violates downward-only dependency rule` (exit 1); reverted.

### CI pipeline (`.github/workflows/ci.yml`)
`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`,
`depcheck`, `cargo deny check`, `cargo audit`.

### RFC / ADRs
- `docs/rfc/0001-canonical-model.md` — canonical model, relationship taxonomy + allowed endpoint kinds,
  evidence rules, versioning, ID derivation encoding, interface placement/sketches. Frozen after the applied change.
- `docs/decisions/0001-entity-identity-rename-supersedes.md`
- `docs/decisions/0002-declared-evidence-grade.md` (amended: four static grades + separate runtime evidence)
- `docs/decisions/0003-v1-scope-defaults.md`
- `docs/decisions/0004-rfc-shared-types-and-id-encoding.md`

### Benchmark
- `tests/benchmark/repo/greeter` — smoke fixture (modules, function call, test), kept intentionally.
- `tests/benchmark/walkdir` — real benchmark, vendored source at pinned commit
  `4f26be4d450910916ea11533b2efc52b9a6483bc` (tag `2.5.0`, 2024-03-01),
  from https://github.com/BurntSushi/walkdir.
  - Licenses vendored unchanged: `LICENSE-MIT`, `UNLICENSE`, `COPYING`;
    attribution (Copyright (c) 2015 Andrew Gallant) recorded in `tests/benchmark/README.md`.
  - Two real rename/move cases recorded with `SUPERSEDES` lineage and full parent/child SHAs:
    - Case 1: parent `5d16163ce67245d07df0f913847b5f7a4c4c02b6` → child `011973f170f581e897ce6753693240c32fd4b43a` (2019), **predates `2.5.0`**; `src/tests.rs` → `src/tests/old.rs`.
    - Case 2: parent `b6f7a7d11267fa9825d0994e4ab0ffb70edb3e68` → child `220ce532fcd0d92e2e1031e6130c3ae494605998` (2026), **does not predate `2.5.0`**; `src/os/unix/metadata.rs` → `metadata/common.rs` and `metadata/linux.rs` → `metadata/statx.rs`.
    - Minimal before/after snapshots vendored under `walkdir/renames/{rename-1-tests,rename-2-unix-metadata}/{before,after}/` so tests never touch the network.
  - **Exhaustively labeled files:** `Cargo.toml`, `src/dent.rs`, `src/util.rs`, `src/tests/mod.rs`. Precision is scored only on these; all other files count toward recall only.
  - 57 entities, 42 relationships (including expected static grades, two ambiguous-symbol cases,
    doc-section-to-code `DOCUMENTS` edges, and opt-in runtime edges), and **12 queries evaluated at K=5 and K=10**.
- `tests/benchmark/ground_truth/` — greeter ground truth (6 entities, 6 relationships, 3 queries).

## Verification / metrics

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS |
| `cargo test --workspace` | PASS (unit + property tests) |
| `depcheck` on workspace | PASS (`depcheck: ok (16 workspace crates)`) |
| Depcheck fails on deliberate bad dependency | PASS (verified; see above) |
| `cargo deny check` | **PASS — exit code 0** — summary: `advisories ok, bans ok, licenses ok, sources ok` |
| `cargo audit` | **PASS — exit code 0** — summary: `Loaded 1667 security advisories (from C:\Users\vedan\.cargo\advisory-db)`; `Scanning Cargo.lock for vulnerabilities (100 crate dependencies)` |

`cargo-deny 0.22.3` and `cargo-audit 0.23.0` are installed locally and both commands were run locally, not just in CI.

### Ignored advisories / licenses

- `[advisories] ignore = []` — **no advisories ignored.**
- `[licenses] allow = ["MIT", "Apache-2.0", "Unicode-3.0"]` — these are allowed, not ignored exceptions.
  They cover the third-party dependency set (serde, blake3, thiserror, proptest, etc.).
- Workspace crates and apps are `UNLICENSED` and `publish = false`; `private.ignore = true` excludes them
  from third-party license checking. This is a scope exclusion for unpublished internal crates, not a waived
  third-party license.
- `unused-allowed-license = "allow"` is set so allowed licenses not currently present are not reported as errors.
- `[bans] multiple-versions = "warn"` and `wildcards = "allow"` (workspace path deps are intentional);
  these produce warnings, not failures.
- `[sources] unknown-registry = "deny"`, `unknown-git = "warn"`, `allow-git = []` — no git sources present.

Property/invariant tests added: ID determinism (unit + proptest), revision-range invariants (proptest),
static grade-ceiling / no-implicit-promotion / effective-static-grade selection including runtime-evidence
exclusion.

Benchmark metrics: not applicable for Phase 0 (no extraction/retrieval implementation). Baseline to be
measured in Phases 2–4.

## Deviations from plan

1. **Rename case is from history, not the pinned tree.** Case 1 predates `2.5.0`; case 2 is later and is not an
   ancestor of the pinned commit. Ground truth marks those entities as historical and vendors minimal before/after
   snapshots for both. This is intentional: the rename case requires history, which a single pinned checkout cannot provide.
2. **Stub crates have no workspace deps yet.** To satisfy `-D warnings`/unused-dep lint at Phase 0, stub
   crates/apps have no dependencies; real dependencies are added as each phase implements them (respecting depcheck).

## Exit criterion (Phase 0)

All Phase 0 deliverables, including the post-approval cleanup, are complete and every check above passes locally.
The RFC change is applied and documents are frozen; the `phase-0` tag includes the cleanup. Phase 1 was then started
on the user's explicit `Execute Phase 1` trigger.
