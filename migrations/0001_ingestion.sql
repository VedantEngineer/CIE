-- Phase 1: tenant/project/repository boundaries, revision snapshots and blobs.
-- tenant_id leads every primary key so row-level security can be added later.

CREATE TABLE tenant (
    tenant_id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
);

CREATE TABLE project (
    tenant_id TEXT NOT NULL REFERENCES tenant(tenant_id),
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id),
    UNIQUE (tenant_id, name)
);

CREATE TABLE repository (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    name TEXT NOT NULL,
    source_kind TEXT NOT NULL CHECK (source_kind IN ('git', 'local_filesystem')),
    PRIMARY KEY (tenant_id, project_id, repository_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES project(tenant_id, project_id),
    UNIQUE (tenant_id, project_id, name)
);

CREATE TABLE revision (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    repository_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    revision_ref TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('workspace', 'git', 'deployment')),
    base_revision_id TEXT,
    manifest_hash TEXT NOT NULL,
    seq BIGINT NOT NULL,
    readiness TEXT NOT NULL CHECK (readiness IN
        ('pending', 'syntax_ready', 'semantic_ready', 'index_ready')),
    PRIMARY KEY (tenant_id, project_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, repository_id)
        REFERENCES repository(tenant_id, project_id, repository_id),
    FOREIGN KEY (tenant_id, project_id, base_revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id),
    UNIQUE (tenant_id, project_id, repository_id, seq)
);

CREATE TABLE artifact_blob (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    size_bytes BIGINT NOT NULL,
    blob_key TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, content_hash),
    FOREIGN KEY (tenant_id, project_id) REFERENCES project(tenant_id, project_id)
);

CREATE TABLE artifact (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN
        ('source_file', 'document', 'configuration', 'external_record')),
    size_bytes BIGINT NOT NULL,
    generated BOOLEAN NOT NULL DEFAULT FALSE,
    vendored BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (tenant_id, project_id, artifact_id),
    UNIQUE (tenant_id, project_id, path, content_hash),
    FOREIGN KEY (tenant_id, project_id, content_hash)
        REFERENCES artifact_blob(tenant_id, project_id, content_hash)
);

CREATE INDEX artifact_path_idx ON artifact (tenant_id, project_id, path);

CREATE TABLE revision_manifest (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    artifact_id TEXT NOT NULL,
    change_kind TEXT NOT NULL CHECK (change_kind IN ('added', 'modified', 'removed')),
    PRIMARY KEY (tenant_id, project_id, revision_id, path),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, artifact_id)
        REFERENCES artifact(tenant_id, project_id, artifact_id)
);
