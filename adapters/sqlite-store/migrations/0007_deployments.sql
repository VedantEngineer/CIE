-- Which commit ran where (ADR 0023, section 4). It comes from outside and cannot be computed
-- again, so neither a new index nor cleaning up removes a row.
CREATE TABLE deployment (
    deployment_no INTEGER PRIMARY KEY,
    environment TEXT NOT NULL CHECK (environment <> '' AND instr(environment, '/') = 0),
    service TEXT NOT NULL CHECK (service <> ''),
    -- Milliseconds since 1970.
    started INTEGER NOT NULL,
    commit_sha TEXT NOT NULL CHECK (length(commit_sha) IN (40, 64)),
    -- As it was reported. The next start can end a deployment earlier.
    ended INTEGER CHECK (ended >= started),
    package TEXT,
    reporter TEXT NOT NULL,
    reporter_version TEXT NOT NULL,
    reporter_id TEXT NOT NULL,
    UNIQUE (environment, service, started)
) STRICT;
CREATE INDEX deployment_commit ON deployment (commit_sha);

-- Events can now also tell of a deployment. SQLite cannot change the rules of a table, so it is
-- made anew with the same rows and numbers.
CREATE TABLE new_event (
    number INTEGER PRIMARY KEY AUTOINCREMENT,
    time INTEGER NOT NULL,
    reference TEXT NOT NULL,
    stage INTEGER CHECK (stage IN (0, 1, 2)),
    before BLOB CHECK (length(before) = 32),
    after BLOB CHECK (length(after) = 32),
    files INTEGER,
    count INTEGER NOT NULL CHECK (count >= 0),
    entities TEXT,
    -- In place of a stage, as JSON: the record, and the commits that ran before and run now.
    deployment TEXT,
    CHECK ((stage IS NULL) = (deployment IS NOT NULL)),
    CHECK ((before IS NOT NULL OR after IS NOT NULL) = (stage IS NOT NULL)),
    CHECK ((files IS NOT NULL) = (stage IS NOT NULL AND stage = 0))
) STRICT;
INSERT INTO new_event (number, time, reference, stage, before, after, files, count, entities)
    SELECT number, time, reference, stage, before, after, files, count, entities FROM event;
-- The numbers go on where they were, also if no event is left.
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'new_event', seq FROM sqlite_sequence WHERE name = 'event'
    AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'new_event');
DROP TABLE event;
ALTER TABLE new_event RENAME TO event;
