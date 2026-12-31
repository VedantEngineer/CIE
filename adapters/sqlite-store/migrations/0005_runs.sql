-- Stages that run while code changes (ADR 0021, sections 5 and 8).

-- Whether something on the computer has changed since, so that the stage would now find other
-- facts. Such a result still answers, and the answer says so.
ALTER TABLE result ADD COLUMN outdated INTEGER NOT NULL DEFAULT 0 CHECK (outdated IN (0, 1));

-- The last attempt of a stage that has no up-to-date result. A stage of a workspace that is
-- merely due has no row.
CREATE TABLE attempt (
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    stage INTEGER NOT NULL CHECK (stage IN (0, 1, 2)),
    -- 0 requested, 1 running, 2 failed.
    state INTEGER NOT NULL CHECK (state IN (0, 1, 2)),
    -- Hash of everything it depended on, if that was known. The same input is not tried again.
    input BLOB CHECK (length(input) = 32),
    -- How often it was started with this input without coming to an end.
    starts INTEGER NOT NULL CHECK (starts >= 0),
    reason TEXT,
    -- Milliseconds since 1970.
    time INTEGER NOT NULL,
    PRIMARY KEY (revision_no, stage),
    CHECK ((reason IS NULL) = (state <> 2))
) STRICT, WITHOUT ROWID;
