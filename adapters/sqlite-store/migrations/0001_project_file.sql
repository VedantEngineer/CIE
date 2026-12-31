-- One file holds one project (ADR 0022). Applied once and never edited.

CREATE TABLE project (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    tenant BLOB NOT NULL CHECK (length(tenant) = 32),
    project BLOB NOT NULL CHECK (length(project) = 32),
    version INTEGER NOT NULL
) STRICT;

CREATE TABLE repository (
    repository_no INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE CHECK (length(id) = 32),
    name TEXT NOT NULL,
    source_kind TEXT NOT NULL CHECK (source_kind IN ('git', 'local_filesystem'))
) STRICT;

CREATE TABLE content (
    content_no INTEGER PRIMARY KEY,
    hash BLOB NOT NULL UNIQUE CHECK (length(hash) = 32),
    bytes BLOB NOT NULL
) STRICT;

-- One path with one content.
CREATE TABLE artifact (
    artifact_no INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE CHECK (length(id) = 32),
    path TEXT NOT NULL,
    content_no INTEGER NOT NULL
) STRICT;
CREATE INDEX artifact_content ON artifact (content_no);

-- A state of all files. It never changes.
CREATE TABLE revision (
    revision_no INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE CHECK (length(id) = 32),
    repository_no INTEGER NOT NULL REFERENCES repository
) STRICT;

-- The complete file list. label: kind 0 to 3, plus 4 if generated, plus 8 if vendored.
-- artifact_no has no foreign key, because that would need another index on a very long table.
CREATE TABLE manifest (
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    artifact_no INTEGER NOT NULL,
    label INTEGER NOT NULL CHECK (label BETWEEN 0 AND 15),
    PRIMARY KEY (revision_no, artifact_no)
) STRICT, WITHOUT ROWID;

CREATE TABLE skipped (
    revision_no INTEGER NOT NULL REFERENCES revision ON DELETE CASCADE,
    path TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('secret_path', 'too_large')),
    PRIMARY KEY (revision_no, path)
) STRICT, WITHOUT ROWID;

-- What a reference stood for, in order. Without a cascade, so that no revision disappears
-- while a reference still names it.
CREATE TABLE reference_move (
    reference TEXT NOT NULL,
    number INTEGER NOT NULL CHECK (number > 0),
    revision_no INTEGER NOT NULL REFERENCES revision,
    saved INTEGER NOT NULL CHECK (saved IN (0, 1)),
    base INTEGER NOT NULL CHECK (base IN (0, 1)),
    rules BLOB NOT NULL CHECK (length(rules) = 32),
    time INTEGER NOT NULL,
    PRIMARY KEY (reference, number)
) STRICT, WITHOUT ROWID;
CREATE INDEX reference_move_revision ON reference_move (revision_no);
