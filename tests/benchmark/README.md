# Benchmark fixtures

Ground truth is hand-labeled for benchmark evaluation; it is not an exhaustive
index of the fixture repository. All queries are evaluated with **Recall@5** and
**Recall@10**.

## `repo/greeter/` (smoke fixture)

- Small local Rust crate used for Phase 0 smoke tests (modules, a function call,
  and a test).
- Ground truth:
  - `ground_truth/entities.json` (6 entities)
  - `ground_truth/relationships.json` (6 relationships with expected grades)
  - `ground_truth/queries.json` (3 lookup/context/impact queries)

Kept deliberately so the pipeline has a tiny, fully understood fixture alongside
the real benchmark, which is added in a separate commit.

### Grade semantics used by this fixture

- Static grades: `Inferred < Structural < Declared < Verified`.
- `min_grade` applies to static grades only.
- `runtime = Exclude` (default) | `Include` | `Only` selects runtime
  relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`); they never raise
  a fact's effective static grade.
