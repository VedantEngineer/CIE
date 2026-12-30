# Phase 3 Report: Semantic Relationships and Dependency Graph

- Status: **Reviewed; the requested changes are made, awaiting approval**
- Date: 2026-12-30
- Scope: Phase 3 only. No documents, search, incremental indexing, API or SDK.

## What was built

- **Syntax facts** (`cie-parsing`): positions of calls, trait implementations and
  supertraits. Trait methods without a body are now entities.
- **Cargo dependencies** (`cie-parsing::cargo_manifest`): packages, resolved versions,
  dependency declarations and `DEPENDS_ON`, including renamed, optional, target-specific, path and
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
same 1,546 relationships.

| Grade | Relationship | Correct | Basis |
|---|---|---|---|
| `Verified` | `CALLS` | 62 / 62 | Labelled, 4 files |
| `Verified` | `DEFINES` | 26 / 26 | Labelled, 3 files |
| `Verified` | `IMPLEMENTS` | 1 / 1 | Labelled, whole project |
| `Verified` | `OVERRIDES` | 1 / 1 | Labelled, whole project |
| `Structural` | `CONTAINS` | 30 / 30 | Labelled, 3 files |
| `Declared` | `DEPENDS_ON` | 6 / 6 | Labelled, `walkdir` package |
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

**What these numbers do not show.** The labelled sample is 62 calls from one small
library. It gives no accuracy for other code. `Verified` means that a compiler-grade
tool resolved the relationship, not that it can never be wrong.

`EXTENDS` does not occur in walkdir and is covered by a unit test only.

## Traversal latency

PostgreSQL 16 in Docker on Windows, unoptimised build, both directions, 50 start
entities, default grade (no guesses), fan-out (50) and entity limit (500).

| Depth | walkdir p50 / p95 | 20,000 functions, 100,000 calls p50 / p95 |
|---|---|---|
| 1 | 11 / 28 ms | 14 / 16 ms |
| 2 | 40 / 76 ms | 40 / 45 ms |
| 3 | 77 / 92 ms | 188 / 233 ms |
| 4 | 87 / 92 ms | 192 / 203 ms |

The larger graph is generated, and at depth 3 and 4 it reaches the entity limit.
Indexing walkdir for three platforms takes about 14 s on Linux and longer on Windows,
resolving under 0.2 s and storing about 1.3 s.

## Test on real code

CIE indexed its own repository (160 files, 19,909 lines of Rust, 18 crates) with
`crates/cie-graph-integration/examples/index_project.rs`, on Windows, optimised build.

| Step | Time |
|---|---|
| Read files | 1 s |
| Parse | 0.5 s |
| Index with rust-analyzer, three platforms | 29 to 40 s |
| Resolve | 0.1 s |
| Store 36,000 rows | 3.2 s (37 s before the review) |

- rust-analyzer covered 61 of 83 Rust files (73%). The other 22 belong to separate
  projects inside the repository and have guesses only: `fuzz` (1 file), the walkdir
  fixture (18) and `tests/benchmark/repo` (3). `package_coverage` now reports this for
  every package, and `SemanticStats` lists the files.
- In the covered files, 48 calls stayed unresolved, and 915 `Verified` call
  relationships were found.
- Before the review, a Linux host with rust-analyzer 1.100 gave a slightly different
  result, 849 `Verified` calls instead of 836. The difference comes from how the two versions name code in test programs
  (ADR 0016). No difference was a wrong `Verified` call, and no call verified on Linux
  is missing on Windows; those are kept there as guesses.
- 30 `Verified` calls, spread evenly, were compared with their source lines. All matched.
- "What calls this function, directly or not?" took 22 ms and found
  55 callers, with a note that the depth limit left some out.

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
- Only the workspace at the project root is indexed by rust-analyzer. Other workspaces get
  their own lockfile versions, but guesses for calls.
- Two packages with the same name in different workspaces of one project share one
  `Package` entity.
- Nothing joins the steps into a pipeline yet; the tests do it. The worker follows in
  Phase 6.

## Review (2026-12-30)

Decisions of the project owner:

1. The version is part of a dependency's identity, kept apart from the logical package
   ([ADR 0018](../decisions/0018-dependency-identity-and-query-defaults.md)).
2. ADR 0016 and ADR 0017 are accepted with conditions, stated in each.
3. `Inferred` relationships are kept but returned only on request.

Also requested, and done:

- **Coverage.** The boundaries of projects that were not indexed are visible.
- **Claims.** No accuracy is claimed beyond the small labelled sample.
- **Storing** takes 3.2 s instead of 37 s for the same relationships. Rows are sent in
  groups (12.7 s). The rest was a hidden problem: on a new database PostgreSQL had no
  statistics and read the whole project for each foreign key check, so the time grew
  with the square of the project's size. Statistics are now gathered first.

Found while making these changes: when a project used two versions of one package under
different names, both could get the same version. Each declaration is now matched by its
own version requirement.

## Second review (2026-12-30)

[ADR 0019](../decisions/0019-coverage-lockfiles-and-stale-indexes.md) records three
requirements. All are implemented and tested:

1. Coverage is stored per revision, and every traversal that needs the index reports it.
2. Each Cargo workspace uses its own lockfile.
3. An index of an older graph model is stale: it answers nothing until it is discarded and
   indexed again. Every index made before this change is stale.

Speed was also requested. Before and after, same computer, optimised build, identical
relationships:

| Project | Step | Before | After |
|---|---|---|---|
| `smallvec` (no platform code) | Index | 19.4 s | 8.5 to 9.0 s |
| `bytesize` (no platform code) | Index | 10.7 s | 4.3 s |
| `lock_api` (no platform code) | Index | 10.8 s | 8.3 s |
| One small file and 4,000 documents | Read files | 57.8 s | 10.4 s |
| The same | Index | 38.4 s | 7.8 s |
| CIE itself (has platform code) | Index | 33 to 41 s | 32 to 34 s |

Single runs on a laptop vary by up to a factor of two with its temperature, so small
differences mean nothing. Nearly all remaining time is rust-analyzer itself, which always
reads the whole project. Reusing work between revisions is Phase 5.

Still open: ADR 0015.
