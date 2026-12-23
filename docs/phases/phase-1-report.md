# Phase 1 Report — Repository Ingestion and Artifact Management

- Status: **Complete** (all Phase 1 gates pass locally; no frozen decision changed)
- Date: 2026-12-21
- Scope: Phase 1 only (ingestion, artifacts, revisions, blobs). No parsing, entities, relationships, graph, retrieval or API logic.
- Trigger: the user issued `Execute Phase 1` after approving and freezing Phase 0.

## What was built

### `cie-ingestion` (producers layer, owns the traits)
- `SourceConnector` trait: `id()` and `collect(scope, source) -> ChangeSet`. Async via `async-trait`; `Send + Sync`.
- `SourceRef` with two variants: `Git { name, path, rev }` and `LocalFilesystem { name, root, workspace_id }`.
- `ChangeSet` (sorted, deterministic): `repository_id`, `source_kind`, `reference`, `files`, `skipped`.
- `SourceFile` (path, bytes, kind, language, generated, vendored) and `SkippedFile` (path, reason).
- **Git connector** (`GitConnector`) using `gix` (ADR-0005): resolves `rev` to a full SHA, peels to a commit, traverses the tree breadth-first, ingests regular blobs only. No network. Resolved SHA becomes `RevisionRef::Git { sha }`.
- **Local-filesystem connector** (`LocalFilesystemConnector`): walks a mutable tree without following links, produces a `RevisionRef::Workspace { id }` overlay.
- `BlobStore` trait and `verify_hash` validation, so `put` always stores bytes under their BLAKE3 hash.
- `IngestionStore` trait (owned here): `load_context` + `commit` (idempotent). `Ingestor` orchestrates hashing/rules/blob writes and commits through the trait. No `sqlx`, no migrations.
- `IngestOutcome` with `is_noop()` and per-row created counters (including `new_skip_rows`); `IngestRules`, `SkipReason`, `PathDecision`.
- Ingestion-local `RepositoryId` newtype (ADR-0006): the frozen core ID list is unchanged.

### Determinism and identity (ADR-0006)
- Shared domain-separated encoding `hex(blake3(domain || 0x00 || field1 || 0x00 || ...))`.
- `RepositoryId = hash("cie:repository", tenant_id, project_id, name)`.
- `RevisionId = hash("cie:revision", repository_id, source_reference, full_sorted_manifest_hash)`; re-reading the same tree at the same reference resolves to the same revision.
- `ArtifactId` follows RFC 0001: `(project_id, project-relative path, content hash)` — identical bytes at two paths are two artifacts.
- Full manifest is the sorted path→content-hash map; `revision_manifest` stores only `added`, `modified`, `removed` relative to the previous revision, and full manifests are reconstructed by walking the base-revision chain.

### Path, size and secret rules (ADR-0007)
- Default 8 MiB per-file cap; skipped as `too_large`.
- Ignored dirs/files (`.git`, `target`, `node_modules`, …; `.DS_Store`, `*.swp`, `*.tmp`), secret-path patterns (`.env*`, `*.pem`, `*.key`, …), vendored dirs and generated paths recorded as artifact labels.
- Paths normalised to `/` separators; absolute paths and `..` escapes rejected before hashing.
- Both connectors and the ingestor apply the same rules, so a manually built `ChangeSet` cannot bypass them.

### Migrations / persistence
- migrations/0001_ingestion.sql: 	enant, project, 
epository, 
evision, rtifact_blob, rtifact, 
evision_manifest.
- migrations/0002_revision_skip.sql: 
evision_skip persists per-revision skipped paths and reasons.
- 	enant_id leads every primary key (row-level security can be layered later); foreign keys scope project/repository/revision together.
- cie-graph provides PostgresIngestionStore (implements IngestionStore) and explicit cie_graph::migrate(&PgPool). Runtime sqlx queries; no compile-time DB macros.

### Local blob adapter (`adapters/local-blob-store`, ADR-0006)
- New workspace member in a new `Adapter` layer. Implements `cie-ingestion`'s `BlobStore` trait with a content-addressed filesystem layout `root/<tenant_id>/<project_id>/<hash>`.
- Idempotent `put` (no rewrite when the hash exists), `get`, hash verification, and a scoped layout that keeps tenants/projects isolated.
- No crate imports the adapter; only the integration tests wire it. `depcheck` enforces this.

### `depcheck`
- Added an `Adapter` layer: may depend downward on any crate-owned trait, but **no other layer may depend on an adapter** (adapters are leaves). No same-layer dependencies remain.
- Now reports `depcheck: ok (17 workspace crates)`.

## Verification / metrics

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS |
| `cargo test --workspace` | PASS — includes 2 PostgreSQL integration tests (`tests/ingestion.rs`, 5.91s) |
| `depcheck` on workspace | PASS — `depcheck: ok (17 workspace crates)` |
| `cargo deny check` | PASS — `advisories ok, bans ok, licenses ok, sources ok` (exit 0) |
| `cargo audit` | PASS — exit 0; `Loaded 1667 security advisories`; `Scanning Cargo.lock for vulnerabilities (330 crate dependencies)` |

Integration tests use an ephemeral `postgres:16-alpine` container (or `TEST_DATABASE_URL` when supplied) and exercise both connectors plus the ingestor. Tests never touch the network for source data.

## Exit criteria (Phase 1)

Both exit criteria are measured by `adapters/local-blob-store/tests/ingestion.rs::local_filesystem_ingest_is_idempotent_and_shares_blobs`:

1. **Re-ingesting an unchanged repository changes nothing.** After the first ingest, a second ingest returns `is_noop() == true`, the same `RevisionId`, and row counts remain at `revision = 1`, `revision_manifest = 2`, `artifact = 2`, `artifact_blob = 1`. The second Git-tree ingest is also a no-op.
2. **Identical bytes at two paths are two artifacts sharing one stored blob.** Two paths with the same bytes yield `new_artifact_rows = 2` and `new_blob_rows = 1`; DB counts are `artifact = 2` and `artifact_blob = 1`, with one on-disk blob at the shared hash.

A changed tree additionally produces a delta of exactly one `modified`, one `added` and one `removed` manifest row, with `base_revision_id` pointing at the first revision.

## ADRs added

- `0005-git-reads-with-gix.md` — pure-Rust Git reads; no C toolchain/FFI needed.
- `0006-phase-1-revision-and-storage-boundaries.md` — repository/revision identity, base-delta policy, Phase 1 SQL in `cie-ingestion`, local blob adapter as an `Adapter` layer leaf.
- `0007-ingestion-path-and-size-policy.md` — ignore/size/secret-path/label defaults.

## Deviations from plan

1. **`gix` instead of `git2`** — no C compiler is available; recorded in ADR-0005.
2. **Phase 1 revision/artifact SQL kept in `cie-ingestion`** — `cie-graph` is Phase 2 and producers may not depend upward; recorded in ADR-0006. Moving it would require changing the frozen dependency direction.
3. **Runtime SQL instead of `sqlx::query!` macros** — avoids requiring a live DB at build time; uses `sqlx::migrate!`.
4. **`sqlx` uses `tls-none`** — the default `tls-rustls` feature pulled `ring`/`webpki` licenses (ISC, BSD-3-Clause, CDLA-Permissive-2.0) outside the approved license allow-list. Ephemeral PostgreSQL is local and needs no TLS. See open questions.
5. **License allow-list extended** for `Zlib` (foldhash/zlib-rs) and `MPL-2.0` (uluru via gix-pack). Both are permissive/well-known and enter unmodified via `gix`; no advisories were ignored.

## Follow-up (post-approval, before Phase 2)

- Moved PostgreSQL ingestion persistence out of `cie-ingestion` into `cie-graph` (`PostgresIngestionStore` implementing the `IngestionStore` trait owned by `cie-ingestion`). `cie-ingestion` has no `sqlx` dependency. Migrations run via explicit `cie_graph::migrate(&PgPool)`, not inside the ingestor. (ADR-0008 supersedes the storage-boundary portion of ADR-0006.)
- Persisted per-revision skipped files/reasons in `revision_skip` (migration `0002_revision_skip.sql`); re-ingest of an existing revision writes no skip rows.
- License allow-list additions (`Zlib`, `MPL-2.0`) recorded in ADR-0009.
- Vendored walkdir benchmark ingest (`tests/benchmark/walkdir`, `LocalFilesystemConnector` default rules): **30 files ingested, 0 skipped, 30 artifact rows, 28 blob rows, 30 manifest rows, 0 skip rows**. Re-ingest was a no-op with the same revision ID (`noop=true`, `same_revision=true`, revision count remained 1).

## Open questions (for later phases, not blockers)

- **Production DB TLS.** Phase 1 uses `tls-none` for local test PostgreSQL. Before any hosted deployment, choose an approved TLS backend for `sqlx` and extend the license policy if needed (Phase 6). Phase 6 exit requires no deployment without TLS to PostgreSQL.
- **Symlinks/submodules.** Phase 1 ingests regular blobs only; whether benchmark queries need symlink/submodule contents should be decided in Phase 2+.
- **(Phase 5) Unique resolution rule for `git:<sha>` when ingestion rules change.** `RevisionId` currently includes the source reference and full manifest hash. If ignore/size/secret rules change, the same Git SHA can produce a different manifest and thus a different revision ID; conversely, callers may expect `git:<sha>` to resolve uniquely. Phase 5 must define the resolution rule (e.g. resolve by `(repository, revision_ref, rules_version/config_hash)` or treat rule changes as a new ingestion epoch) and how `RevisionRef::Git` lookups behave.
- **(Phase 5) Manifest-delta chain depth / checkpoint snapshots.** `revision_manifest` stores deltas against a base revision and full manifests are reconstructed by walking the base chain. Long linear histories will deepen the chain. Phase 5 should add periodic checkpoint snapshots (e.g. every N revisions or when chain depth exceeds a threshold) so manifest reconstruction is bounded; record the chosen threshold in an ADR.

## State at phase end

All deliverables complete, both exit criteria measured and passing, ADRs recorded, and every quality gate green. The `phase-0` tag is unchanged. Phase 2 (AST parsing and entity extraction) is **not started** and requires explicit approval.
