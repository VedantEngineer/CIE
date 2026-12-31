# ADR 0019: Stored coverage, one lockfile per workspace, and stale indexes

- Status: Accepted (2026-12-30)
- Date: 2026-12-30
- Amended by: ADR 0021, ADR 0022 (Phase 5)
- Amends: ADR 0011, ADR 0017, ADR 0018

Requirements of the project owner after the Phase 3 review.

## Context
- How much of a project was indexed was shown while indexing and then lost. A query could
  not tell "nothing calls this" from "the callers were never indexed".
- Only the `Cargo.lock` at the project root was read, although a repository can hold
  several independent Cargo workspaces.
- ADR 0018 changed the meaning of stored dependencies. Older indexes looked valid.

## Decision

### Coverage
- Coverage is stored per revision: files and indexed files for each package, the path of
  every source file that no index covered, and the number of calls in covered files that
  the index did not resolve.
- A traversal over relationships that come from the semantic index reports the coverage of
  its revision: complete, partial, or unknown if none was stored. It counts as complete
  only if every file was covered and every call resolved. `CONTAINS`, `IMPORTS` and `DEPENDS_ON` do not need the
  index, so a traversal over only these is not affected.

### Lockfiles
- A package uses the `Cargo.lock` of its own workspace. The workspace root is found as
  Cargo does: `package.workspace`, else the nearest manifest above with `[workspace]` that
  does not exclude the package, else the package itself.
- A lockfile anywhere else is ignored, as Cargo ignores it.

### Stale indexes
- Every indexed revision records the version of the graph's meaning,
  `GRAPH_MODEL_VERSION`. It is raised when the same source would give different entities or
  relationships that cannot be mixed with older ones.
- Reading or adding to a revision of another version fails with an error that says it must
  be indexed again. Nothing is answered from it.
- `discard_index` removes the stored facts of one stale revision so that it can be indexed
  again. It does nothing to a revision that is current. The source snapshot is kept.

## Consequences
- Every revision indexed before this change is stale.
- Projects with packages outside the indexed workspace always report partial coverage.
