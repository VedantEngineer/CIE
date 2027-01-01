# Benchmark fixtures

Ground truth is hand-labeled for benchmark evaluation. All queries are evaluated
with **Recall@5** and **Recall@10**. Only the files listed under
[Exhaustive labeling](#exhaustive-labeling-and-precision-scope) are fully
labeled; everywhere else the labels are a sample, not a complete index.

## `repo/greeter/` (smoke fixture)

- Small local Rust crate used for Phase 0 smoke tests.
- Ground truth:
  - `ground_truth/entities.json`
  - `ground_truth/relationships.json`
  - `ground_truth/queries.json`

Kept deliberately so the pipeline has a tiny, fully understood fixture alongside
the real benchmark.

## `revisions/` (one package in six states)

Written for this repository, to compare an index that follows the changes with a new one. Each
folder holds the whole package `shapes`.

| State | What is new |
|---|---|
| 1 | Two methods `area` with the same name, links from a document |
| 2 | The type of a parameter on the third line of a header |
| 3 | A second function `half`, so a name in the document has two meanings |
| 4 | A module and a function have new names |
| 5 | Code for one platform only |
| 6 | A file is gone, a trait brings another `area`, the document has fewer links |

## `walkdir/` (real benchmark)

- Source: https://github.com/BurntSushi/walkdir
- Pinned release tag: `2.5.0`
- Pinned commit (the commit named by the `2.5.0` tag):
  `4f26be4d450910916ea11533b2efc52b9a6483bc` (2024-03-01, "2.5.0")
- License: **MIT OR Unlicense** (dual licensed). The upstream license files are
  vendored unchanged:
  - `walkdir/LICENSE-MIT`
  - `walkdir/UNLICENSE`
  - `walkdir/COPYING` (upstream license notice)
- Attribution: Copyright (c) 2015 Andrew Gallant. Upstream `README.md` and
  `Cargo.toml` are vendored with the source at the pinned commit.

### Rename/move cases from upstream history

`2.5.0` is dated **2024-03-01**. For each rename, "parent" is the commit before
the rename (the "before" tree) and "child" is the rename commit itself (the
"after" tree).

| Case | Parent SHA (before) | Child SHA (after) | Predates `2.5.0`? | Move |
|---|---|---|---|---|
| 1 — tests restructure | `5d16163ce67245d07df0f913847b5f7a4c4c02b6` | `011973f170f581e897ce6753693240c32fd4b43a` | **Yes** (child authored 2019-05-05, committed 2019-07-20) | `src/tests.rs` → `src/tests/old.rs` (R099); module split into `src/tests/mod.rs` |
| 2 — unix metadata | `b6f7a7d11267fa9825d0994e4ab0ffb70edb3e68` | `220ce532fcd0d92e2e1031e6130c3ae494605998` | **No** (2026-12-08; child is not an ancestor of the pinned commit) | `src/os/unix/metadata.rs` → `src/os/unix/metadata/common.rs` (R099), `src/os/unix/metadata/linux.rs` → `src/os/unix/metadata/statx.rs` (R100) |

Minimal before/after snapshots are vendored under
`walkdir/renames/rename-1-tests/{before,after}/` and
`walkdir/renames/rename-2-unix-metadata/{before,after}/`. They contain only the
renamed files plus the immediately relevant `mod.rs` files, copied verbatim from
the parent and child commits listed above; a test checks their git blob IDs.
The two copies of the old test file use the Rust 2015 `try!` macro and parse as
degraded. **Tests run entirely from these
local snapshots and never touch the network.**

### Exhaustive labeling and precision scope

The following pinned-tree files are **exhaustively labeled** — every entity and
every in-scope relationship in them has a ground-truth entry:

- `Cargo.toml` (package and all declared external dependencies)
- `src/dent.rs` (module, `DirEntry`, `DirEntryExt`, and all seven `DirEntry` methods)
- `src/util.rs` (module and all three cfg-gated `device_num` definitions)
- `src/tests/mod.rs` (module and both module declarations)

**Precision is scored only on results whose source file is in that set.**
Entities and relationships from all other files (`src/lib.rs`, `src/error.rs`,
`src/tests/recursive.rs`, historical rename snapshots, and anything else) are
labeled as a sample: they count toward **recall only** and are never penalised
as false positives.

### Exhaustive `CALLS` labels

Every call from `src/dent.rs`, `src/error.rs`, `src/lib.rs` and `src/util.rs` to a
function defined in walkdir is labeled, one edge per caller and callee. Calls to
other crates, calls through closure parameters and calls written inside macro
definitions are out of scope. A `cfg` field marks edges that exist only on some
platforms; score only those active for the indexed target.

The Windows edges were compared with a `rust-analyzer scip` index on 2026-12-30
and matched exactly (50 of 50, ignoring `cfg` suffixes). The Unix and other
edges come from reading the source only.

### Ground truth

- `walkdir/ground_truth/entities.json` — hand-labeled entities, including the
  historical paths for the two rename cases and the exhaustive-file set.
- `walkdir/ground_truth/relationships.json` — expected **static** grades;
  runtime relationships are marked `"class": "runtime"` and are selected by
  `query.runtime`, not by `min_grade`.
- `walkdir/ground_truth/queries.json` — 12 queries (symbol lookup, ambiguous
  symbols, context, impact, dependencies, renames, tests and doc-reference
  queries), evaluated at K=5 and K=10.

### Grade semantics used by this fixture

- Static grades: `Inferred < Structural < Declared < Verified`.
- `min_grade` applies to static grades only.
- `runtime = Exclude` (default) | `Include` | `Only` selects runtime
  relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`); they never raise
  a fact's effective static grade.

### Results

`results` holds the measurements with the embedding model of Phase 4, and `results/phase-5` those of
the [Phase 5 report](../../docs/phases/phase-5-report.md). The example `measure` of
`cie-graph-integration` makes the latter; its first lines say how.
