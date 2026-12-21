# ADR 0007: Phase 1 path, size and label policy

- Status: Accepted (Phase 1)
- Date: 2026-12-21

## Context
The work order requires ignore, size and secret-path rules but does not fix
their values. The architecture says generated/vendored code is indexed with
labels and excluded from default retrieval; content-level secret scanning is
assigned to Phase 6, so Phase 1 must not pretend to do it.

## Decision
- Default maximum artifact size: **8 MiB** per file. Larger files are recorded
  as `skipped/too_large`; the revision is still created.
- Default ignored directories: `.git`, `target`, `node_modules`, `.idea`,
  `.vscode`, `dist`, `build`. Default ignored files: `.DS_Store`, `*.swp`,
  `*.tmp`.
- Default secret-path patterns (skipped as `secret_path`): `.env`, `.env.*`,
  `*.pem`, `*.key`, `*.p12`, `*.pfx`, `id_rsa`, `id_dsa`, `id_ecdsa`,
  `id_ed25519`. These are path rules only.
- Vendored directories: `vendor`, `third_party`, `third-party`. Generated
  paths: directories named `generated` and files ending `.gen.rs`. Both are
  stored as labels on the artifact.
- Paths are normalised to `/` separators and any absolute path or `..`
  component is rejected before hashing.

## Consequences
- Both connectors and the ingestor apply the same rules, so manually built
  change sets cannot bypass them.
- Secret-path skips are visible in `IngestOutcome.skipped` without creating an
  artifact or blob.
- High-entropy content scanning and retrieval exclusion remain Phase 6 work.
