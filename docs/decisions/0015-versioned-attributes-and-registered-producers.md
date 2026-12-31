# ADR 0015: Per-revision attributes and registered producers in the graph store

- Status: Accepted (2026-12-30)
- Date: 2026-12-30
- Amended by: ADR 0021, ADR 0022, ADR 0024 (Phase 5)

## Context
- `signature` and `symbol` were stored on `entity`, and `attrs` on `relationship`,
  with `ON CONFLICT DO NOTHING`. Every later revision showed the first value seen.
- `load_relationships` returned evidence IDs from other revisions.
- The store validated batches with no producer registrations, so it rejected all
  `Verified` evidence, including from a real semantic indexer.

## Decision
- `migrations/0004_versioned_attributes.sql` adds these columns to
  `entity_version` and `relationship_version` and copies existing values. The old
  columns stay but are no longer read or written; a later migration may drop them.
- If an entity version already exists, a commit may fill in a missing `symbol` or
  `signature`. It never replaces a known value.
- `load_relationships` returns only evidence of the requested revision.
- `PostgresGraphStore::with_producers` takes the trusted registrations. They come
  from the composition root and never from a batch. `new` registers none, so
  `Verified` stays rejected by default.

## Consequences
- Signature changes between revisions are visible, which impact analysis needs.
- For revisions indexed before this migration, the copied value is the first one
  seen and may be wrong. Re-indexing does not correct it, because known values are
  kept; such a project must be rebuilt.
- The binary that wires up the semantic indexer must register it.
