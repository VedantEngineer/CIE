# Benchmark fixtures

Ground truth is hand-labeled for benchmark evaluation; it is not an exhaustive
index of either repository. All queries are evaluated with **Recall@5** and
**Recall@10**.

## `greeter/` (smoke fixture)

- Small local Rust crate used for Phase 0 smoke tests.
- Ground truth:
  - `ground_truth/entities.json`
  - `ground_truth/relationships.json`
  - `ground_truth/queries.json`

Kept deliberately so the pipeline has a tiny, fully understood fixture alongside
the real benchmark.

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

These are real rename/move commits in the repository history (not part of the
pinned 2.5.0 tree); ground truth records the `SUPERSEDES` lineage for them:

1. `011973f170f581e897ce6753693240c32fd4b43a` — "tests: restructure them"
   (2019-05-05): `src/tests.rs` -> `src/tests/old.rs` (similarity 99).
2. `220ce532fcd0d92e2e1031e6130c3ae494605998` — "chore: rejigger module
   definition" (2026-12-08): `src/os/unix/metadata.rs` ->
   `src/os/unix/metadata/common.rs` (99), and
   `src/os/unix/metadata/linux.rs` -> `src/os/unix/metadata/statx.rs` (100).

### Ground truth

- `walkdir/ground_truth/entities.json` — hand-labeled entities, including the
  historical paths for the two rename cases.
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
