-- Entity signature/symbol and relationship attrs can differ between revisions, so
-- they belong to the version rows. Expand step: the old columns stay for existing
-- rows but are no longer written or read; a later migration may drop them.

ALTER TABLE entity_version ADD COLUMN symbol TEXT;
ALTER TABLE entity_version ADD COLUMN signature TEXT;
ALTER TABLE relationship_version ADD COLUMN attrs JSONB NOT NULL DEFAULT '{}'::jsonb;

-- The old columns hold the first-seen value, the best available for old rows.
UPDATE entity_version v
SET symbol = e.symbol, signature = e.signature
FROM entity e
WHERE e.tenant_id = v.tenant_id AND e.project_id = v.project_id
  AND e.entity_key = v.entity_key;

UPDATE relationship_version v
SET attrs = r.attrs
FROM relationship r
WHERE r.tenant_id = v.tenant_id AND r.project_id = v.project_id
  AND r.relationship_id = v.relationship_id;
