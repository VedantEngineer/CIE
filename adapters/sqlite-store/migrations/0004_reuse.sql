-- When a result may be used again, and who may prove (ADR 0024). Everything is computed again
-- once. Files, revisions, references, texts and vectors stay.
DROP TABLE result_set;
DROP TABLE result;
DROP TABLE origin;
DELETE FROM fact_set;

-- The number of the format in which the set was divided and written. Only sets in the present
-- one can be compared with their hash.
ALTER TABLE fact_set ADD COLUMN format TEXT NOT NULL DEFAULT '' CHECK (format <> '');

-- One row for each time that a stage has run. It stands with the result and not with the
-- evidence, so that equal facts of two runs give equal sets. No number is given twice.
CREATE TABLE run (
    run_no INTEGER PRIMARY KEY AUTOINCREMENT,
    -- The identifier, because the revision itself may be deleted before the result.
    revision BLOB NOT NULL CHECK (length(revision) = 32),
    -- Milliseconds since 1970.
    time INTEGER NOT NULL
) STRICT;

-- stage: 0 syntax, 1 semantic, 2 vectors. space_no is 0 for all but the last.
CREATE TABLE result (
    result_no INTEGER PRIMARY KEY,
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    stage INTEGER NOT NULL CHECK (stage IN (0, 1, 2)),
    space_no INTEGER NOT NULL CHECK ((stage = 2) = (space_no > 0) AND space_no >= 0),
    -- The run that computed it, also if the result was taken over from another revision.
    run_no INTEGER NOT NULL REFERENCES run,
    numbers TEXT NOT NULL,
    input BLOB NOT NULL CHECK (length(input) = 32),
    -- What the syntax stage found, and what the others were built on: for the semantic stage
    -- what the resolver reads, for the vectors the texts. Results are used together only if
    -- they agree.
    code BLOB CHECK (length(code) = 32),
    texts BLOB CHECK (length(texts) = 32),
    -- Whether the same input would give the same again. If not, the result answers, but its
    -- stage is still to be run, and no other revision takes it over.
    final INTEGER NOT NULL CHECK (final IN (0, 1)),
    -- Fingerprint of the permissions of the stage. Vectors hold no evidence and need none.
    permissions BLOB CHECK (length(permissions) = 32),
    coverage TEXT NOT NULL,
    UNIQUE (revision_no, stage, space_no),
    CHECK ((permissions IS NULL) = (stage = 2)),
    CHECK ((code IS NULL) = (stage = 2) AND (texts IS NULL) = (stage = 1))
) STRICT;
CREATE INDEX result_input ON result (input);
CREATE INDEX result_run ON result (run_no);

-- Without a cascade from fact_set, so that SQLite refuses to delete a set in use.
CREATE TABLE result_set (
    result_no INTEGER NOT NULL REFERENCES result ON DELETE CASCADE,
    set_no INTEGER NOT NULL REFERENCES fact_set,
    PRIMARY KEY (result_no, set_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX result_set_set ON result_set (set_no);

-- Who found a piece of evidence, how, and who accepted it. grade: 0 to 3 in the order of
-- RFC 0001. Only the highest one has a verifier; for the others both columns are empty.
CREATE TABLE origin (
    origin_no INTEGER PRIMARY KEY,
    method TEXT NOT NULL,
    grade INTEGER NOT NULL CHECK (grade BETWEEN 0 AND 3),
    producer TEXT NOT NULL,
    producer_version TEXT NOT NULL,
    verifier TEXT NOT NULL,
    verifier_version TEXT NOT NULL,
    UNIQUE (method, grade, producer, producer_version, verifier, verifier_version),
    CHECK ((grade = 3) = (verifier <> ''))
) STRICT;

-- The settings of the project. Each change adds a row, and the highest number counts. A result
-- is final only if this number did not change while it was made.
CREATE TABLE settings (
    number INTEGER PRIMARY KEY,
    -- Milliseconds since 1970.
    time INTEGER NOT NULL,
    -- Raised to run the semantic stage again although nothing seems to have changed.
    forced_runs INTEGER NOT NULL CHECK (forced_runs >= 0),
    -- Who may state what, as JSON. The program adds the first row with the table in its code.
    permissions TEXT NOT NULL,
    -- Whether that is the table of CIE. If so, a later version may bring another one.
    standard INTEGER NOT NULL CHECK (standard IN (0, 1))
) STRICT;
