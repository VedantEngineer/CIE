-- What has changed, for whoever keeps something that came from CIE (ADR 0023, section 3).

-- The numbers in the code of the CIE that runs the stages, as JSON. Only results with them
-- answer, and events tell what answers. The program that adds this column fills it.
ALTER TABLE project ADD COLUMN numbers TEXT NOT NULL DEFAULT '';
-- Random, and another one each time that the events begin anew.
ALTER TABLE project ADD COLUMN event_generation BLOB NOT NULL DEFAULT x'';

-- Another result answers for one stage of a reference than before. Identifiers and names stand
-- here in full, because revisions and entities can be deleted before the event. No number is
-- given twice, and none is left out.
CREATE TABLE event (
    number INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Milliseconds since 1970.
    time INTEGER NOT NULL,
    reference TEXT NOT NULL,
    stage INTEGER NOT NULL CHECK (stage IN (0, 1, 2)),
    -- The revisions that answered before, and that answer now.
    before BLOB CHECK (length(before) = 32),
    after BLOB CHECK (length(after) = 32),
    -- How many files differ, for the syntax stage.
    files INTEGER,
    -- How many entities differ, and as JSON which ones, unless they are too many.
    count INTEGER NOT NULL CHECK (count >= 0),
    entities TEXT,
    CHECK (before IS NOT NULL OR after IS NOT NULL),
    CHECK ((files IS NOT NULL) = (stage = 0))
) STRICT;
