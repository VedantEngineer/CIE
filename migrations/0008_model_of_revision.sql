-- Which model a revision was embedded with (ADR 0020). Words no longer live in the
-- space of a model, so that search works when a model fails or changes.

CREATE TABLE revision_space (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    space_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, revision_id, space_id),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, space_id)
        REFERENCES embedding_space(tenant_id, project_id, space_id)
);

-- Existing search indexes have their words in the old place and must be made again.
UPDATE revision SET readiness = 'semantic_ready' WHERE readiness = 'index_ready';
UPDATE embedding_space SET active = FALSE;
