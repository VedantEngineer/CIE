# ADR 0008: Move ingestion persistence to `cie-graph` (supersedes ADR-0006 storage boundary)

- Status: Accepted (Phase 1 follow-up)
- Date: 2026-12-21
- Amended by: RFC 0003, ADR 0022 (Phase 5)
- Supersedes: the "Phase 1 revision/artifact SQL lives in `cie-ingestion`" and
  "migrate via `Ingestor`" decisions in ADR-0006. The identity/delta/blob-adapter
  decisions in ADR-0006 remain in force.

## Context
ADR-0006 placed Phase 1 SQL in `cie-ingestion` to avoid a producer-to-persistence
dependency. That solved the dependency direction but violated the layer
responsibility: `cie-ingestion` is a Producers-layer crate and must not own SQL or
`sqlx`. The migration entrypoint was also coupled to the ingestor.

## Decision
- `cie-ingestion` owns the `IngestionStore` trait (plus `CommitIngestion`,
  `IngestionContext`, `IngestOutcome`) and the `Ingestor` orchestration. It has
  **no `sqlx` dependency**.
- `cie-graph` (Persistence layer) implements `PostgresIngestionStore` and owns
  the PostgreSQL SQL for artifacts/revisions/manifests/skips. It depends downward
  on `cie-ingestion` to implement the trait — allowed by depcheck.
- Migrations run through an explicit `cie_graph::migrate(&PgPool)` entrypoint.
  Callers (tests, binaries, worker) run migrations before ingesting; the ingestor
  never runs migrations.
- Per-revision skipped files are persisted in `revision_skip` (migration
  `0002_revision_skip.sql`) so skip reasons are auditable, not only in-memory.

## Consequences
- No `sqlx` in any Producers-layer crate.
- Storage can be swapped by implementing `IngestionStore`; PostgreSQL remains the
  system of record.
- The explicit migrate entrypoint makes schema rollout visible and keeps
  `Ingestor` side-effect free beyond the store contract.
