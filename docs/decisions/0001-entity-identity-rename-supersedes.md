# ADR 0001: Entity identity across renames/moves uses SUPERSEDES lineage

- Status: Accepted (Phase 0 default, pending RFC approval)
- Date: 2026-12-20
- Amended by: RFC 0003, ADR 0023 (Phase 5)
- Amended by: RFC 0002: the key uses the qualified name only, never the symbol

## Context
The plan leaves entity identity across renames/moves as an open question. CIE needs stable `EntityKey`s so history and impact analysis can survive refactors, but Git/file renames can change qualified names and paths.

## Decision
- `EntityKey` is derived from `(project_id, entity_kind, qualified_name_or_symbol)` (see RFC 0001 ID derivation).
- A rename or move creates a **new** `EntityKey` when the qualified name or defining symbol identity changes.
- The new entity is linked to the old one with a `SUPERSEDES` relationship at `Inferred` grade, produced by a rename-detection heuristic (git rename detection plus signature/shape match) when available.
- No silent merge of keys. Promotion of lineage confidence happens only by adding stronger evidence (never by implicit upgrade).

## Consequences
- Stable within a name/symbol identity; explicit lineage across renames.
- Impact/history queries can follow `SUPERSEDES` edges when consumers opt into `Inferred` grade.
- Risk: missed or false rename links. Mitigated by keeping the edge `Inferred`, recording producer evidence, and adding rename cases to the benchmark.
- Revisit when a stronger, language-specific symbol identity scheme is validated.
