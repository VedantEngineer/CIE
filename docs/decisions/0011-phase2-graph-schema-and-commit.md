# ADR 0011: Phase 2 graph schema and atomic commit contract

- Status: Accepted (Phase 2)
- Date: 2026-12-23
- Amended by: RFC 0003, ADR 0021, ADR 0022 (Phase 5)

## Context
RFC 0001 §9.1 requires persistence for `entity`, `entity_version`,
`relationship`, `relationship_version` and `evidence`; every storage trait takes
`TenantScope`, `tenant_id` leads every primary key, and PostgreSQL is the system
of record. Phase 2 must persist the syntax batch without relaxing the frozen
validation invariants (evidence required on every relationship, canonical
allowlist, endpoints exist at the revision, no implicit grade upgrade).

## Decision
- `migrations/0003_phase2_graph.sql` is additive and runs via the explicit
  `cie_graph::migrate(&PgPool)` entrypoint. `tenant_id` leads every new primary
  key; foreign keys scope `(tenant_id, project_id, ...)` together. No applied
  migration is changed.
- `cie-graph` (Persistence layer) owns the `GraphStore` trait and
  `PostgresGraphStore` implementing it. Every method takes `&TenantScope` and an
  explicit `&RevisionId`; there is no implicit latest revision.
- `commit_extraction` normalises (`cie-entities::normalize_batch`), validates
  (`cie-relationships::validate_batch`) and inserts in one SQL transaction:
  `evidence`, `entity`, `entity_version`, `relationship`,
  `relationship_version`, `relationship_evidence`. All inserts are
  `ON CONFLICT DO NOTHING`, so re-committing the same batch for the same revision
  is a zero-new-row no-op. `GraphCommitStats` reports new rows per table.
- `entity_version` and `relationship_version` carry the `RevisionId` plus
  `valid_from`/`valid_to`, so a query can load the exact facts for a revision
  without reading unversioned state. `load_entities`, `load_relationships` and
  `load_evidence` are revision-scoped and `tenant_id`-scoped.
- A successful syntax commit advances `revision.readiness` from `pending` to
  `syntax_ready` only; it never downgrades a later stage.
- `filter_relationships` delegates to `cie_relationships::select_by_grade`:
  `min_grade` filters static grades only, and runtime relationships are governed
  solely by `RuntimeMode` (`Exclude` default, `Include`, `Only`).

## Consequences
- Invalid batches fail atomically with no partial graph state.
- Later phases (semantic, documents, incremental sync) can extend the same
  versioned tables with stronger evidence records; promotion remains explicit
  through new evidence, never an in-place grade overwrite.
- Cross-batch endpoints are checked against entity kinds already persisted in
  the tenant/project scope, enabling incremental commits in Phase 5.
