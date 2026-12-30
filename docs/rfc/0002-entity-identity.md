# RFC 0002: Entity identity, content hash and OVERRIDES

- Status: Approved (2026-12-30)
- Date: 2026-12-30
- Amends: RFC 0001 §2.2, §4 and §5, ADR 0001, ADR 0004, ADR 0010, `docs/architecture.md`

## Problem

RFC 0001 derives `EntityKey` from the SCIP symbol when present, else from the
qualified name.

1. The syntax pass has no symbol and the semantic pass does, so one function gets
   two keys. `CALLS` edges then attach to different entities than `CONTAINS`.
2. A SCIP symbol includes the package version
   (`rust-analyzer cargo walkdir 2.5.0 ...`), so every version bump changes every
   key and looks like a project-wide rename.
3. The plain name does not separate object-oriented cases. `Display::fmt` and
   `Debug::fmt` on one type were numbered by source order (`T::fmt::1`,
   `T::fmt::2`), so adding or moving one changed the key of the other.

## Change

### Identity

`EntityKey` = `blake3("cie:entity", project_id, entity_kind, qualified_name)`.

The qualified name states where an entity belongs and, where needed, what it
accepts:

| Case | Qualified name |
|---|---|
| Method of a type | `module::Type::method` |
| Method from a trait or interface | `module::Type::<Trait>::method` |
| Overloaded method (languages that allow it) | the same, with parameter types: `method(int,string)` |
| Platform variant | a trailing `::unix`, `::windows` or `::other` |

- The trait segment is always present for trait methods, not only when two names
  clash. It drops the module path, which depends on imports, and keeps generic
  arguments, because `From<A>` and `From<B>` are different.
- Rust has no overloading, so no parameter types appear today. An adapter for a
  language with overloading must add them. Changing the parameter types of such a
  method then gives a new key, linked by `SUPERSEDES` like a rename.
- `symbol` stays on `Entity` as a per-revision attribute, outside identity.
- Encoding, domains and all other IDs are unchanged.

### Content hash

`Entity.content_hash` is an optional blake3 hash of the body, stored per revision.
It ignores comments and whitespace and excludes the name and signature. It shows
that a body changed, and helps detect a rename or move. It is not identity: an edit
would otherwise create a new entity, and identical bodies would merge. Short bodies
are often identical, so a matching hash alone is not proof of a rename.
Modules have none; their artifact already has a hash.

### OVERRIDES

| Kind | Class | Meaning | Source | Target | Evidence / grade |
|---|---|---|---|---|---|
| `OVERRIDES` | Semantic | A method overrides or implements a method of a trait or base type | Function | Function | Semantic index / Verified |

A call through a trait or base type is a `Verified` `CALLS` edge to that method.
Possible implementations are `Inferred`, reached through `OVERRIDES`.

## Consequences

- Semantic providers map a symbol to an entity by definition location and must not
  invent a second name.
- Keys of trait methods change. A project indexed before this change must be
  rebuilt. `content_hash` is empty for older revisions.
- After a rename, the old name may be reused. In both benchmark cases the old
  module name still exists in the new tree, so `SUPERSEDES` can point at a live key.

## Not done yet

- Nothing produces `OVERRIDES` yet; that needs the Phase 3 semantic pass.
- Trait methods declared without a body are not entities (ADR 0010), so calls and
  `OVERRIDES` edges to them have no target. Phase 3 must add them first.
- Numbering by source order remains where neither trait nor platform separates two
  methods, for example `impl Foo<A> { fn new }` and `impl Foo<B> { fn new }`.

## Alternatives

- **Content as identity.** Every edit loses history; identical bodies collide.
- **Symbol with the version removed.** Still splits syntax-only and indexed
  entities, and ties identity to one indexer's format.
- **Alias table between the two keys.** Every query would need to resolve aliases.
