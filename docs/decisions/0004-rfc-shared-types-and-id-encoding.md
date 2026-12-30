# ADR 0004: RFC settles shared type locations and ID derivation encoding

- Status: Accepted (Phase 0 default, pending RFC approval)
- Date: 2026-12-20
- Amended by: RFC 0002 (proposed): `EntityKey` uses the qualified name only

## Context
The Phase 0 brief requires the RFC to settle: where shared query/response types and the `CodeIntelligence` trait live; where `ExtractionBatch`, `HybridQuery`, `Hit`, `TenantScope` live; exact ID derivation encoding; allowed endpoint kinds per relationship.

## Decision
- **Type locations:**
  - `cie-core`: canonical model, IDs, revision types, `TenantScope`, `ExtractionBatch`, query/request/response DTOs (`HybridQuery`, `Hit`, `ContextBundle`, query enums), and no I/O.
  - `cie-evidence`: grade/ceiling/promotion policy over core types.
  - `cie-sdk`: defines the `CodeIntelligence` trait and re-exports public model/query types from `cie-core` (and selected evidence types). No storage types.
  - Storage traits (`GraphStore`, `VectorStore`) live in their owning crates (`cie-graph`, `cie-indexing`) in the phases that need them; they take `&TenantScope` and use core DTOs.
- **ID derivation encoding (fixed):**
  - `id = blake3(domain || 0x00 || field1 || 0x00 || field2 || ...)` encoded as lowercase hex.
  - Domain strings are stable ASCII constants (`cie:tenant`, `cie:project`, `cie:artifact`, `cie:entity`, `cie:relationship`, `cie:evidence`).
  - Fields are UTF-8; integers are decimal; optional qualifier is empty string when absent but the qualifier field is always present for relationship IDs.
  - `EntityKey` uses `(project_id, entity_kind, qualified_name_or_symbol)` where `qualified_name_or_symbol` is the SCIP symbol when present, else the qualified name.
  - `ArtifactId` uses `(project_id, project_relative_path, content_hash)`.
  - `RelationshipId` uses `(kind, source_key, target_key, qualifier)`.
- **Allowed endpoint kinds:** defined per relationship kind in RFC 0001 table and enforced by `cie-relationships` validation.

## Consequences
- Prevents same-layer dependency leaks (API/SDK share types via core).
- Makes IDs deterministic and auditable across languages/runtimes.
- Requires a new RFC to change any encoding/domain/kind rule.
