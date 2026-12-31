# ADR 0006: Phase 1 revision identity, delta base and storage boundary

- Status: Accepted (Phase 1) — storage-boundary portion superseded by ADR-0008; identity/delta/blob decisions remain in force
- Date: 2026-12-21
- Amended by: RFC 0003, ADR 0021, ADR 0022 (Phase 5)

## Context
RFC 0001 freezes `ArtifactId` derivation and core typed IDs, but does not
define `RepositoryId` or `RevisionId` derivation. The Phase 1 work order needs
one row per repository, revision snapshots, and a `revision_manifest` stored as
a delta against a base revision. The plan also says adapters implement
crate-owned traits and no crate imports an adapter.

## Decision
- `RepositoryId` is an ingestion-local newtype derived as
  `hex(blake3("cie:repository" | tenant_id | project_id | repository_name))`.
  It is not added to the frozen core ID list.
- `RevisionId` is derived as
  `hex(blake3("cie:revision" | repository_id | source_reference |
  full_sorted_manifest_hash))`. Re-reading the same source tree at the same
  reference therefore resolves to the same revision ID.
- The base revision is the most recently ingested revision for the same
  repository. `revision_manifest` stores **only** added, modified and removed
  paths; a full manifest is reconstructed by walking the base chain.
- Artifact ID follows RFC 0001: `(project_id, project_relative_path,
  content_hash)`. Identical bytes at two paths produce two artifact rows and
  one `artifact_blob` row per project.
- Phase 1 revision/artifact SQL lives in `cie-ingestion`. `cie-graph` is a
  Phase 2 persistence crate and producers may not depend upward on it; moving
  this SQL would require changing the frozen dependency direction.
- `adapters/local-blob-store` is a workspace member in a new `Adapter` layer.
  Adapters may depend downward on crate-owned traits, and no other layer may
  depend on an adapter. `depcheck` enforces this.

## Consequences
- Re-ingesting an unchanged source is an exact no-op: the revision ID already
  exists and all insert statements use `ON CONFLICT DO NOTHING`.
- Incremental revision manifests stay small; full-tree reconstruction is a
  bounded walk over the base chain.
- Phase 2 can introduce `GraphStore` in `cie-graph` without invalidating Phase 1
  artifact identity.
- The adapter layer keeps concrete storage out of all crate APIs.
