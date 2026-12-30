# Phase 3 Report: Semantic Relationships and Dependency Graph

- Status: **Reviewed; the requested changes are in progress**
- Date: 2026-12-30
- Scope: Phase 3 only. No documents, search, incremental indexing, API or SDK.

## What was built

- **Syntax facts** (`cie-parsing`): positions of calls, trait implementations and
  supertraits. Trait methods without a body are now entities.
- **Cargo dependencies** (`cie-parsing::cargo_manifest`): packages, external
  dependencies and `DEPENDS_ON`, including renamed, optional, target-specific, path and
  workspace-inherited dependencies.
- **Semantic pass** (`cie-semantic`): the `SemanticProvider` trait, a `rust-analyzer`
  provider that indexes a private copy of the project, a SCIP reader, and the resolver
  that emits `CALLS`, `REFERENCES`, `DEFINES`, `IMPLEMENTS`, `EXTENDS`, `OVERRIDES` and
  `TESTS`.
- **Traversal** (`cie-graph`): `GraphStore::traverse` with limits on depth, fan-out,
  entities and time, and a report of each limit reached.

No migration was needed.

## Precision per grade

Measured on walkdir 2.5.0 by `crates/cie-graph-integration/tests/semantic.rs`.
"Labelled" means a person listed every correct relationship for the scored files, so a
wrong one is detected.

The project is indexed as Linux, Windows and macOS (x86-64) on every computer. The test
ran on a Windows host with rust-analyzer 1.101 and a Linux host with 1.100. Both gave the
same 1,540 relationships.

| Grade | Relationship | Correct | Basis |
|---|---|---|---|
| `Verified` | `CALLS` | 62 / 62 | Labelled, 4 files |
| `Verified` | `DEFINES` | 26 / 26 | Labelled, 3 files |
| `Verified` | `IMPLEMENTS` | 1 / 1 | Labelled, whole project |
| `Verified` | `OVERRIDES` | 1 / 1 | Labelled, whole project |
| `Structural` | `CONTAINS` | 30 / 30 | Labelled, 3 files |
| `Declared` | `DEPENDS_ON` | 3 / 3 | Labelled, `walkdir` package |
| `Inferred` | `CALLS` | 7 / 17 (41%) | Labelled, 4 files |
| `Inferred` | `TESTS` | not measured | 2 labels, both found |

Recall: every labelled call for the three platforms is found at `Verified` (62 of 62).
The 7 labelled calls for other platforms are found at `Inferred`.

The wrong `Inferred` calls are methods of the standard library, such as `clone`, `path`
and `file_type`, that share a name with a project method. They occur only in code
disabled on all three platforms.

**Not labelled:** 260 `REFERENCES` and the calls made from tests. A separate script
found that all 616 `Verified` calls are named in the calling function's own text. This
shows plausibility, not precision.
`EXTENDS` does not occur in walkdir and is covered by a unit test only.

## Traversal latency

PostgreSQL 16 in Docker on Windows, unoptimised build, both directions, 50 start
entities, default fan-out (50) and entity limit (500).

| Depth | walkdir p50 / p95 | 20,000 functions, 100,000 calls p50 / p95 |
|---|---|---|
| 1 | 13 / 35 ms | 15 / 18 ms |
| 2 | 58 / 94 ms | 46 / 55 ms |
| 3 | 102 / 118 ms | 224 / 255 ms |
| 4 | 107 / 119 ms | 238 / 284 ms |

The larger graph is generated, and at depth 3 and 4 it reaches the entity limit.
Indexing walkdir for three platforms takes about 14 s on Linux and longer on Windows,
resolving under 0.2 s and storing about 6 s.

## Test on real code

CIE indexed its own repository (158 files, 19,052 lines of Rust, 18 crates) with
`crates/cie-graph-integration/examples/index_project.rs`, on Windows, optimised build.

| Step | Time |
|---|---|
| Read files | 1 s |
| Parse | 0.5 s |
| Index with rust-analyzer, three platforms | 35 to 40 s |
| Resolve | 0.1 s |
| Store 34,000 rows | 37 s |

- rust-analyzer covered 60 of 82 Rust files. The other 22 belong to separate projects
  inside the repository: the walkdir fixture and the fuzz crate.
- In the 60 covered files, 37 of the calls stayed unresolved, and 836 `Verified` call
  relationships were found.
- On a Linux host with rust-analyzer 1.100 the result differed slightly: 849 `Verified`
  calls. The difference comes from how the two versions name code in test programs
  (ADR 0016). No difference was a wrong `Verified` call, and no call verified on Linux
  is missing on Windows; those are kept there as guesses.
- 30 `Verified` calls, spread evenly, were compared with their source lines. All matched.
- "What calls this function, directly or not?" took 24 ms for a function with 53 callers.

Problems it exposed, all fixed: traversal could time out right after indexing (ADR 0017);
`&raw.id` was taken for a syntax error by the old grammar; guesses linked unrelated
crates; and a call was lost when a file held only one function.

## A security problem found and fixed

ADR 0014 stated that build scripts and procedural macros of an indexed project never
run. That was wrong: `rust-analyzer scip` ignores the settings that disable them. The
provider now replaces the build command, and a test with a real build script and macro
proves that neither runs on rust-analyzer 1.100 and 1.101. No released version of CIE
indexed a project this way.

## Decisions

- [ADR 0016](../decisions/0016-semantic-resolution-and-manifests.md): semantic
  resolution and manifests.
- [ADR 0017](../decisions/0017-bounded-graph-traversal.md): traversal.
- ADR 0014 corrected; ADR 0010 amended.

## Deviations and limits

- Traversal uses one query per level instead of one recursive query (ADR 0017).
- Exact accuracy is measured on one small library. Workspaces much larger than CIE, and projects that rely on
  procedural macros or generated code, are untested.
- Indexing has resource limits but no network isolation, as planned for Phase 6.
- Storing writes one row at a time, about 1 ms each. It is the slowest step on a real
  project.
- Nothing joins the steps into a pipeline yet; the tests do it. The worker follows in
  Phase 6.

## Review (2026-12-30)

Decisions of the project owner:

1. The version is part of a dependency's identity, kept apart from the logical package
   ([ADR 0018](../decisions/0018-dependency-identity-and-query-defaults.md)).
2. ADR 0016 and ADR 0017 are accepted with conditions, stated in each.
3. `Inferred` relationships are kept but returned only on request.

Also requested: make the boundaries of projects that were not indexed visible, do not
claim accuracy beyond the small labelled sample, and store faster.

Still open: ADR 0015.
