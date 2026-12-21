# ADR 0005: Read Git trees with `gix`

- Status: Accepted (Phase 1)
- Date: 2026-12-21

## Context
The technical defaults allow `gix` or `git2`, and require an ADR to record the
choice. Phase 1 needs to read a committed tree (paths and bytes) from a local
repository without network access. This environment has no C/C++ toolchain, so
`git2`/`libgit2-sys` would add a native build dependency and a portability
burden for CI.

## Decision
- `GitConnector` uses `gix` to open a local repository, resolve the requested
  revision, and traverse the tree breadth-first.
- Only regular blob entries are ingested; trees, symlinks and submodules are
  skipped. No network transport is enabled.
- The resolved full SHA becomes `RevisionRef::Git { sha }`.

## Consequences
- Pure-Rust dependency chain; no FFI or `unsafe` wrappers are needed.
- Revision reads are deterministic for a given SHA and repository.
- Symlink/submodule contents are out of scope for Phase 1 and should be
  revisited only if a benchmark query needs them.
