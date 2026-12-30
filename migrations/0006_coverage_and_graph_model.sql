-- What a semantic index covered, and which graph model a revision was indexed with
-- (ADR 0019). Existing revisions get no model, which marks them as stale.

ALTER TABLE revision ADD COLUMN graph_model INTEGER;
-- NULL while no coverage was stored, which differs from complete coverage.
ALTER TABLE revision ADD COLUMN unresolved_calls BIGINT;

CREATE TABLE revision_package_coverage (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    files BIGINT NOT NULL,
    indexed_files BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, revision_id, directory),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id)
);

CREATE TABLE revision_unindexed_file (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    path TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, revision_id, path),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id)
);
