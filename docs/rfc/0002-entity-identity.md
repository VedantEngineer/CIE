# RFC 0002: Entity identity uses the qualified name

- Status: Proposed (awaiting approval)
- Date: 2026-12-30
- Amends: RFC 0001 §2.2 and §5, ADR 0001, ADR 0004, `docs/architecture.md`

## Problem

RFC 0001 derives `EntityKey` from the SCIP symbol when present, else from the
qualified name. This breaks once semantic indexing starts:

1. The syntax pass has no symbol and the semantic pass does, so one function gets
   two keys. `CALLS` edges then attach to different entities than `CONTAINS`.
2. A SCIP symbol includes the package version
   (`rust-analyzer cargo walkdir 2.5.0 ...`), so every version bump changes every
   key and looks like a project-wide rename.

## Change

`EntityKey` = `blake3("cie:entity", project_id, entity_kind, qualified_name)`.

`symbol` stays on `Entity` as an attribute. It is stored per revision, and a later
stage may fill it in for the same revision. It never takes part in identity.
Encoding, domains and all other IDs are unchanged.

## Consequences

- Syntax and semantic producers must derive the same qualified name. A semantic
  provider maps a symbol to an entity by definition location and must not invent
  a second name.
- Qualified names must be unique per kind. `cfg` variants already carry a suffix
  (`::unix`, `::windows`, `::other`).
- **Open issue:** other same-named methods of one type in one file, such as
  `Debug::fmt` and `Display::fmt`, are numbered in source order (`T::fmt::1`,
  `T::fmt::2`). Adding, removing or reordering one can therefore change another's
  key. This is existing Phase 2 behaviour and this RFC does not change it. Using
  the trait name as the suffix would fix it but changes stored names.
- After a rename, the old name may be reused. In both benchmark cases the old
  module name still exists in the new tree (`walkdir::tests`,
  `walkdir::os::unix::metadata`), so `SUPERSEDES` can point at a live key.
- No key migration is needed: no producer has emitted a symbol yet, so every
  stored key already uses the qualified name.

## Alternatives

- **Symbol with the version removed.** Fixes version bumps but still splits
  syntax-only and indexed entities, and ties identity to one indexer's format.
- **Alias table between the two keys.** Keeps both, but every query and edge would
  need to resolve aliases.
