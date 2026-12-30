-- Phase 4: chunks for search, and indexes to look up names and paths (ADR 0020).
-- Both extensions ship with PostgreSQL and need no superuser.

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS btree_gin;

CREATE INDEX entity_name_idx ON entity (tenant_id, project_id, name);
CREATE INDEX entity_qualified_name_trgm_idx
    ON entity USING gin (tenant_id, project_id, qualified_name gin_trgm_ops);
CREATE INDEX artifact_path_trgm_idx
    ON artifact USING gin (tenant_id, project_id, path gin_trgm_ops);

-- A span of file content. It has no text; that is read from the stored content.
CREATE TABLE chunk (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    chunk_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    start_byte BIGINT NOT NULL,
    end_byte BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, chunk_id),
    FOREIGN KEY (tenant_id, project_id, content_hash)
        REFERENCES artifact_blob(tenant_id, project_id, content_hash)
);

CREATE TABLE revision_chunk (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    chunk_id TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    entity_key TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, revision_id, chunk_id, artifact_id),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, chunk_id)
        REFERENCES chunk(tenant_id, project_id, chunk_id),
    FOREIGN KEY (tenant_id, project_id, artifact_id)
        REFERENCES artifact(tenant_id, project_id, artifact_id),
    FOREIGN KEY (tenant_id, project_id, entity_key)
        REFERENCES entity(tenant_id, project_id, entity_key)
);

CREATE INDEX revision_chunk_entity_idx
    ON revision_chunk (tenant_id, project_id, revision_id, entity_key);

-- Vectors of different models are never compared. One space answers queries; a new
-- one is filled first and then takes its place.
CREATE TABLE embedding_space (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    space_id TEXT NOT NULL,
    model TEXT NOT NULL,
    dimension INTEGER NOT NULL,
    active BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (tenant_id, project_id, space_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES project(tenant_id, project_id)
);

CREATE UNIQUE INDEX embedding_space_active_idx
    ON embedding_space (tenant_id, project_id) WHERE active;
