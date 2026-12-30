# ADR 0018: Dependency identity, and which grades a query returns by default

- Status: Accepted (2026-12-30)
- Date: 2026-12-30
- Amends: RFC 0001 §3, §4 and §6, ADR 0016, ADR 0017, `docs/architecture.md`

Decisions of the project owner from the Phase 3 review.

## Context
- ADR 0016 identified an external dependency by name only and stored its version as an
  attribute. Versions of one package can differ in their interface and in their
  vulnerabilities, so they are not interchangeable.
- `Inferred` calls were right in 7 of 17 labelled cases (41%). Traversal returned them
  unless the caller asked for a higher grade.

## Decision

### Dependency identity
Package, version and declaration are separate entities:

| Entity | Meaning | Qualified name |
|---|---|---|
| `Package` | The logical package, without a version | `pkg:cargo/serde` |
| `PackageVersion` (new kind) | A resolved name, version and source | `pkg:cargo/serde@1.0.2` |
| `ExternalDependency` | One declaration in one manifest | `crates/a/Cargo.toml#dependencies.serde` |

- A source other than crates.io is part of the version's name, as a package URL
  qualifier. Credentials in a source URL are removed.
- A package of the project itself keeps its plain name, for example `cie-core`.

All of these come from manifests and lockfiles, at `Declared` grade:

- `DEPENDS_ON` from the declaring package to the declaration.
- `DEPENDS_ON` from the declaration to the version in `Cargo.lock`. If the lockfile does
  not settle the version, it goes to the logical package instead. A version is never
  guessed.
- `CONTAINS` from the logical package to each of its versions.
- `DEPENDS_ON` between two packages of the project stays direct.

### Default grade of a query
| Grade | By default |
|---|---|
| `Verified`, `Declared`, `Structural` | Included |
| `Inferred` | Excluded; the caller must ask for it |
| Operational | Excluded; selected by the separate runtime mode |

`Inferred` relationships stay in storage. No confidence scores are added to them until
there is data to calibrate such scores.

### Incomplete results
A traversal must say when it is incomplete and why. This includes start entities that do
not exist at the requested revision.

## Consequences
- An upgrade adds a `PackageVersion`. The declaration and the logical package keep their
  keys, so their history is not broken.
- "Who uses this version?" follows `DEPENDS_ON` backwards from the version.
- Two aliases of one package are two declarations that lead to the same package.
- Dependency keys change. A project indexed before this must be rebuilt.
- Callers that relied on receiving guesses must now set the minimum grade to `Inferred`.
