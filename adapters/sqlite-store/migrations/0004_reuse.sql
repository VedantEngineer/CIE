-- When a result may be used again, and who may prove (ADR 0024). Everything is computed again
-- once. Files, revisions, references, texts and vectors stay.
DELETE FROM result;
DELETE FROM fact_set;

-- The number of the format in which the set was divided and written. Only sets in the present
-- one can be compared with their hash.
ALTER TABLE fact_set ADD COLUMN format TEXT NOT NULL DEFAULT '' CHECK (format <> '');

-- Whether the same input would give the same again. If not, the result answers, but its stage
-- is still to be run, and no other revision takes it over.
ALTER TABLE result RENAME COLUMN reusable TO final;

-- The settings of the project. Each change adds a row, and the highest number counts. A result
-- is final only if this number did not change while it was made.
CREATE TABLE settings (
    number INTEGER PRIMARY KEY,
    -- Milliseconds since 1970.
    time INTEGER NOT NULL,
    -- Raised to run the semantic stage again although nothing seems to have changed.
    forced_runs INTEGER NOT NULL CHECK (forced_runs >= 0)
) STRICT;
INSERT INTO settings (number, time, forced_runs) VALUES (1, unixepoch() * 1000, 0);
