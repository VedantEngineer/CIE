# ADR 0016: Semantic resolution from SCIP, and Cargo dependencies

- Status: Accepted (2026-12-30), on the condition that `Verified` and `Inferred` stay
  strictly apart. Dependency identity is replaced by ADR 0018.
- Date: 2026-12-30
- Amended by: ADR 0021 (Phase 5)

## Context
- `rust-analyzer scip` reports where each symbol is defined and used. It does not say
  which uses are calls, and it reports no "implements" relationships.
- The layer rules forbid `cie-semantic` from depending on `cie-parsing`.
- One index covers one build target. Code disabled by `cfg` on it is not resolved.

## Decision
- **Syntax facts.** `cie-parsing` returns the positions of calls, trait
  implementations and supertraits as `cie_core::syntax::SyntaxFacts`. They are passed
  to the `SemanticProvider` and never stored.
- **Platforms.** The project is indexed once for each configured build target, by
  default Linux, Windows and macOS on x86-64, whatever platform CIE runs on. A fact is
  `Verified` when any target proves it. A call is guessed only when none resolves it.
  A project whose Rust files and manifests mention no platform is indexed once.
- **Project copy.** The indexer gets Rust files, Cargo files and any file whose name the
  code mentions, not documents or images.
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
- **Cargo.** `DEPENDS_ON` is read from `Cargo.toml` and `Cargo.lock` at `Declared` grade.
  ADR 0018 defines the entities.
- Trait methods without a body are now entities, because calls resolve to them. This
  changes ADR 0010.

## Consequences
- Only the workspace at the project root is indexed. Files of other workspaces inside
  the folder get guesses only; the statistics count them.
- `Verified` means verified on at least one indexed target. Code for other targets, such
  as 32-bit or WebAssembly, and for disabled Cargo features gets guesses only.
- Each target adds one run of the indexer. They run at the same time, so memory use grows
  with their number. `RustAnalyzerProvider::with_targets` changes the list.
- For a file shared by several test programs, rust-analyzer 1.101 records definitions
  for only one of them. Calls from the others are kept as guesses, and other references
  from them are missing. Version 1.100 does not have this gap.
- Indexing does not use the network. A dependency missing from the local Cargo cache
  leaves uses of it unresolved.
- Imports of external crates are still not linked to their dependency.
