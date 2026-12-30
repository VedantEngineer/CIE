# ADR 0016: Semantic resolution from SCIP, and Cargo dependencies

- Status: Proposed (implemented in Phase 3, awaiting review)
- Date: 2026-12-30

## Context
- `rust-analyzer scip` reports where each symbol is defined and used. It does not say
  which uses are calls, and it reports no "implements" relationships.
- The layer rules forbid `cie-semantic` from depending on `cie-parsing`.
- The index covers one build target. Code disabled by `cfg` is not resolved.

## Decision
- **Syntax facts.** `cie-parsing` returns the positions of calls, trait
  implementations and supertraits as `cie_core::syntax::SyntaxFacts`. They are passed
  to the `SemanticProvider` and never stored.
- **Mapping.** A symbol belongs to the entity whose definition is at the same
  position and has the same name. Symbol text is never parsed into a name (RFC 0002).
- **Verified** relationships, with the index position as evidence:
  `CALLS` (a use at a call position), `REFERENCES` (any other use), `DEFINES`,
  `IMPLEMENTS`, `EXTENDS`, and `OVERRIDES` (a method in an implementation whose trait
  was resolved to a trait in the project).
- **Inferred** relationships come from a separate producer, `cie-semantic-heuristics`,
  so registering the indexer as a verifier never covers a guess:
  - an unresolved call links to every function that fits its name and form, in the
    caller's crate and the project crates it depends on, marked
    `ambiguous` with the number of candidates; more than 16 candidates give none;
  - a resolved call also links to the `cfg` alternatives of its target, marked
    `cfg_alternative`;
  - `TESTS` links a test to the project functions it calls, the types that own them,
    and functions whose multi-word name is part of the test's name.
- A relationship proven at one place and guessed at another carries no guess marks.
- **SCIP format.** The few fields needed are declared by hand with `prost`, so no
  protobuf compiler is needed. Only byte-based columns are accepted.
- **Cargo.** `DEPENDS_ON` is read from `Cargo.toml` at `Declared` grade; the version
  comes from `Cargo.lock`. The table it was declared in is the relationship's
  qualifier, so a normal and a dev dependency stay apart.
- **External dependencies** are identified by a package URL without a version, such as
  `pkg:cargo/same-file`. The full URL with the version is stored as the symbol of each
  revision.
- Trait methods without a body are now entities, because calls resolve to them. This
  changes ADR 0010.

## Consequences
- The architecture document says an external dependency is identified by URL,
  ecosystem and version. Here the version is an attribute of the revision instead:
  otherwise every upgrade would look like one dependency removed and another added.
  **This needs a decision by the project owner.**
- Only the workspace at the project root is indexed. Files of other workspaces inside
  the folder get guesses only; the statistics count them.
- `Verified` means verified for the indexed target, by default the platform CIE runs on. Indexing on another platform
  verifies other `cfg` branches.
- Indexing does not use the network. A dependency missing from the local Cargo cache
  leaves uses of it unresolved.
- Imports of external crates are still not linked to their dependency.
