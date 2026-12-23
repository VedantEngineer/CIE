-- Phase 2: canonical entity, relationship and evidence persistence.
-- Expand-only; tenant_id leads every primary key for row-level security.

CREATE TABLE evidence (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    method TEXT NOT NULL,
    static_grade TEXT CHECK (static_grade IN ('inferred', 'structural', 'declared', 'verified')),
    confidence REAL,
    producer_name TEXT NOT NULL,
    producer_version TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    reference_locator TEXT NOT NULL,
    reference_json JSONB NOT NULL,
    PRIMARY KEY (tenant_id, project_id, evidence_id),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id)
);

CREATE TABLE entity (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    entity_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    symbol TEXT,
    signature TEXT,
    PRIMARY KEY (tenant_id, project_id, entity_key)
);

CREATE INDEX entity_qualified_name_idx
    ON entity (tenant_id, project_id, qualified_name);

CREATE TABLE entity_version (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    entity_key TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    artifact_id TEXT,
    start_byte BIGINT,
    end_byte BIGINT,
    start_line BIGINT,
    start_col BIGINT,
    end_line BIGINT,
    end_col BIGINT,
    valid_from BIGINT NOT NULL,
    valid_to BIGINT,
    PRIMARY KEY (tenant_id, project_id, entity_key, revision_id),
    FOREIGN KEY (tenant_id, project_id, entity_key)
        REFERENCES entity(tenant_id, project_id, entity_key),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, artifact_id)
        REFERENCES artifact(tenant_id, project_id, artifact_id)
);

CREATE INDEX entity_version_revision_idx
    ON entity_version (tenant_id, project_id, revision_id);

CREATE TABLE relationship (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    relationship_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    source_entity_key TEXT NOT NULL,
    target_entity_key TEXT NOT NULL,
    attrs JSONB NOT NULL DEFAULT '{}'::jsonb,
    valid_from BIGINT NOT NULL,
    valid_to BIGINT,
    PRIMARY KEY (tenant_id, project_id, relationship_id),
    FOREIGN KEY (tenant_id, project_id, source_entity_key)
        REFERENCES entity(tenant_id, project_id, entity_key),
    FOREIGN KEY (tenant_id, project_id, target_entity_key)
        REFERENCES entity(tenant_id, project_id, entity_key)
);

CREATE INDEX relationship_kind_idx ON relationship (tenant_id, project_id, kind);
CREATE INDEX relationship_source_idx
    ON relationship (tenant_id, project_id, source_entity_key);
CREATE INDEX relationship_target_idx
    ON relationship (tenant_id, project_id, target_entity_key);

CREATE TABLE relationship_version (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    relationship_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    valid_from BIGINT NOT NULL,
    valid_to BIGINT,
    PRIMARY KEY (tenant_id, project_id, relationship_id, revision_id),
    FOREIGN KEY (tenant_id, project_id, relationship_id)
        REFERENCES relationship(tenant_id, project_id, relationship_id),
    FOREIGN KEY (tenant_id, project_id, revision_id)
        REFERENCES revision(tenant_id, project_id, revision_id)
);

CREATE INDEX relationship_version_revision_idx
    ON relationship_version (tenant_id, project_id, revision_id);

CREATE TABLE relationship_evidence (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    relationship_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, project_id, relationship_id, evidence_id),
    FOREIGN KEY (tenant_id, project_id, relationship_id)
        REFERENCES relationship(tenant_id, project_id, relationship_id),
    FOREIGN KEY (tenant_id, project_id, evidence_id)
        REFERENCES evidence(tenant_id, project_id, evidence_id)
);

CREATE INDEX relationship_evidence_evidence_idx
    ON relationship_evidence (tenant_id, project_id, evidence_id);
