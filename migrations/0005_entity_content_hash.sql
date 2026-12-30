-- Body hash per revision (RFC 0002). NULL for rows indexed before this migration
-- and for entities without a body.

ALTER TABLE entity_version ADD COLUMN content_hash TEXT;
