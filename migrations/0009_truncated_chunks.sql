-- Chunks that a model did not read to their end (ADR 0020), so that this can be seen
-- after indexing.

CREATE TABLE truncated_chunk (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    space_id TEXT NOT NULL,
    chunk_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, space_id, chunk_id),
    FOREIGN KEY (tenant_id, project_id, space_id)
        REFERENCES embedding_space(tenant_id, project_id, space_id),
    FOREIGN KEY (tenant_id, project_id, chunk_id)
        REFERENCES chunk(tenant_id, project_id, chunk_id)
);
