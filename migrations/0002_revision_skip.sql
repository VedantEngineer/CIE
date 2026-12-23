-- Phase 1 follow-up: persist per-revision skipped files and reasons.
-- Expand-only; does not change existing tables.

CREATE TABLE revision_skip (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    path TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('ignored_path', 'secret_path', 'too_large')),
    PRIMARY KEY (tenant_id, project_id, revision_id, path),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id)
);

CREATE INDEX revision_skip_revision_idx
    ON revision_skip (tenant_id, project_id, revision_id);