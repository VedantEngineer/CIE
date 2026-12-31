-- Facts in sets, and the finished stages that list them (ADR 0022, section 5).

-- stage: 0 syntax, 1 semantic.
CREATE TABLE result (
    result_no INTEGER PRIMARY KEY,
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    stage INTEGER NOT NULL CHECK (stage IN (0, 1)),
    numbers TEXT NOT NULL,
    input BLOB NOT NULL CHECK (length(input) = 32),
    -- Results of one revision are used together only if they have the same value.
    code BLOB NOT NULL CHECK (length(code) = 32),
    reusable INTEGER NOT NULL CHECK (reusable IN (0, 1)),
    coverage TEXT NOT NULL,
    time INTEGER NOT NULL,
    UNIQUE (revision_no, stage)
) STRICT;
CREATE INDEX result_input ON result (input);

-- What one stage found in one file, or without a file.
CREATE TABLE fact_set (
    set_no INTEGER PRIMARY KEY,
    hash BLOB NOT NULL UNIQUE CHECK (length(hash) = 32),
    stage INTEGER NOT NULL,
    artifact_no INTEGER
) STRICT;
CREATE INDEX fact_set_artifact ON fact_set (artifact_no);

-- Without a cascade from fact_set, so that SQLite refuses to delete a set in use.
CREATE TABLE result_set (
    result_no INTEGER NOT NULL REFERENCES result ON DELETE CASCADE,
    set_no INTEGER NOT NULL REFERENCES fact_set,
    PRIMARY KEY (result_no, set_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX result_set_set ON result_set (set_no);

CREATE TABLE entity (
    entity_no INTEGER PRIMARY KEY,
    key BLOB NOT NULL UNIQUE CHECK (length(key) = 32),
    kind TEXT NOT NULL,
    qualified_name TEXT NOT NULL
) STRICT;
CREATE INDEX entity_name ON entity (qualified_name);

-- place: six packed numbers; the file is that of the set.
CREATE TABLE set_entity (
    set_no INTEGER NOT NULL REFERENCES fact_set ON DELETE CASCADE,
    entity_no INTEGER NOT NULL,
    name TEXT NOT NULL,
    place BLOB,
    signature TEXT,
    body BLOB CHECK (length(body) = 32),
    PRIMARY KEY (set_no, entity_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX set_entity_entity ON set_entity (entity_no);
CREATE INDEX set_entity_name ON set_entity (name);

CREATE TABLE set_symbol (
    set_no INTEGER NOT NULL REFERENCES fact_set ON DELETE CASCADE,
    entity_no INTEGER NOT NULL,
    symbol TEXT NOT NULL,
    PRIMARY KEY (set_no, entity_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX set_symbol_entity ON set_symbol (entity_no);

CREATE TABLE kind (
    kind_no INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
) STRICT;

-- Who found a piece of evidence, and how. grade: 0 to 3 in the order of RFC 0001.
CREATE TABLE origin (
    origin_no INTEGER PRIMARY KEY,
    method TEXT NOT NULL,
    grade INTEGER NOT NULL CHECK (grade BETWEEN 0 AND 3),
    producer TEXT NOT NULL,
    producer_version TEXT NOT NULL,
    UNIQUE (method, grade, producer, producer_version)
) STRICT;

-- grade is the best of the evidence, which is packed (see src/pack.rs).
CREATE TABLE set_relationship (
    set_no INTEGER NOT NULL REFERENCES fact_set ON DELETE CASCADE,
    source_no INTEGER NOT NULL,
    target_no INTEGER NOT NULL,
    kind_no INTEGER NOT NULL,
    qualifier TEXT NOT NULL,
    grade INTEGER NOT NULL CHECK (grade BETWEEN 0 AND 3),
    attributes TEXT,
    evidence BLOB NOT NULL CHECK (length(evidence) > 0),
    PRIMARY KEY (set_no, source_no, target_no, kind_no, qualifier)
) STRICT, WITHOUT ROWID;
CREATE INDEX set_relationship_source ON set_relationship (source_no);
CREATE INDEX set_relationship_target ON set_relationship (target_no);
