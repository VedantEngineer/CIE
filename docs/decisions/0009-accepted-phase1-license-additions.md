# ADR 0009: Accept Zlib and MPL-2.0 in the license allow-list

- Status: Accepted (Phase 1 follow-up)
- Date: 2026-12-21

## Context
Phase 1 added `gix` (pure-Rust Git reads, ADR-0005). Its transitive dependency
graph includes crates licensed under `Zlib` (foldhash, zlib-rs) and `MPL-2.0`
(uluru via gix-pack). `cargo deny check licenses` rejected them under the
previous allow-list (`MIT`, `Apache-2.0`, `Unicode-3.0`).

## Decision
- Allow `Zlib` and `MPL-2.0` in `deny.toml`.
- `Zlib` is a permissive, OSI-approved license.
- `MPL-2.0` is a weak, file-level copyleft; we consume uluru as an unmodified
  dependency, so no source-disclosure obligation is triggered for CIE code.

## Consequences
- `cargo deny check` passes with the gix dependency graph.
- Future license additions still require an explicit decision and ADR/note;
  `deny.toml` remains the single source of truth.
