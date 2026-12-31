-- Chunks, words and vectors (ADR 0022, sections 5 and 8). The hash of a fact set now covers
-- its chunks, so all facts go and are computed again. Files, revisions and references stay.
DROP TABLE result_set;
DROP TABLE result;
DELETE FROM fact_set;

-- At most one model is active: the one that answers questions.
CREATE TABLE embedding_space (
    space_no INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    model TEXT NOT NULL,
    dimension INTEGER NOT NULL CHECK (dimension > 0),
    active INTEGER NOT NULL CHECK (active IN (0, 1))
) STRICT;
CREATE UNIQUE INDEX embedding_space_active ON embedding_space (active) WHERE active = 1;

-- stage: 0 syntax, 1 semantic, 2 vectors. space_no is 0 for all but the last.
CREATE TABLE result (
    result_no INTEGER PRIMARY KEY,
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    stage INTEGER NOT NULL CHECK (stage IN (0, 1, 2)),
    space_no INTEGER NOT NULL CHECK ((stage = 2) = (space_no > 0) AND space_no >= 0),
    numbers TEXT NOT NULL,
    input BLOB NOT NULL CHECK (length(input) = 32),
    -- What the syntax stage found, and what the others were built on: code entities for the
    -- semantic stage, texts for the vectors. Results are used together only if they agree.
    code BLOB CHECK (length(code) = 32),
    texts BLOB CHECK (length(texts) = 32),
    reusable INTEGER NOT NULL CHECK (reusable IN (0, 1)),
    coverage TEXT NOT NULL,
    time INTEGER NOT NULL,
    UNIQUE (revision_no, stage, space_no),
    CHECK ((code IS NULL) = (stage = 2) AND (texts IS NULL) = (stage = 1))
) STRICT;
CREATE INDEX result_input ON result (input);

-- Without a cascade from fact_set, so that SQLite refuses to delete a set in use.
CREATE TABLE result_set (
    result_no INTEGER NOT NULL REFERENCES result ON DELETE CASCADE,
    set_no INTEGER NOT NULL REFERENCES fact_set,
    PRIMARY KEY (result_no, set_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX result_set_set ON result_set (set_no);

-- Each different text once, as its hash. splitter: the number of the code that made its words.
CREATE TABLE text (
    text_no INTEGER PRIMARY KEY,
    hash BLOB NOT NULL CHECK (length(hash) = 32),
    splitter TEXT NOT NULL,
    -- How many different words it has.
    word_count INTEGER NOT NULL,
    UNIQUE (hash, splitter)
) STRICT;

CREATE TABLE set_chunk (
    set_no INTEGER NOT NULL REFERENCES fact_set ON DELETE CASCADE,
    chunk_id BLOB NOT NULL CHECK (length(chunk_id) = 32),
    entity_no INTEGER NOT NULL,
    text_no INTEGER NOT NULL,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL,
    PRIMARY KEY (set_no, chunk_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX set_chunk_text ON set_chunk (text_no);

CREATE TABLE term (
    term_no INTEGER PRIMARY KEY,
    word TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE text_word (
    term_no INTEGER NOT NULL,
    text_no INTEGER NOT NULL REFERENCES text ON DELETE CASCADE,
    weight REAL NOT NULL,
    PRIMARY KEY (term_no, text_no)
) STRICT, WITHOUT ROWID;
CREATE INDEX text_word_text ON text_word (text_no);

-- vector: numbers of 4 bytes, the lowest byte first, of length 1 together.
CREATE TABLE text_vector (
    vector_no INTEGER PRIMARY KEY,
    text_no INTEGER NOT NULL REFERENCES text ON DELETE CASCADE,
    space_no INTEGER NOT NULL REFERENCES embedding_space,
    vector BLOB NOT NULL,
    cut_off INTEGER NOT NULL CHECK (cut_off IN (0, 1)),
    UNIQUE (text_no, space_no)
) STRICT;
