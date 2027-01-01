# ADR 0022: Storage in SQLite

- Status: Accepted (2026-12-31)
- Date: 2026-12-31
- Amended by: [ADR 0024](0024-reuse-completeness-and-authority.md) (tables)
- Needs: [RFC 0003](../rfc/0003-sqlite-and-revisions.md),
  [ADR 0021](0021-incremental-indexing.md)
- Amends: ADR 0003 (no reference counts), 0006 and 0008 (where file lists and contents are
  stored), 0011 and 0015 (tables, `GraphStore`), 0017 (how one level is read), 0019 (where
  coverage is stored, `discard_index`) and 0020 (where words and vectors are stored, rarity)

## Context

RFC 0003 replaces PostgreSQL with SQLite, a database that runs inside the program and keeps its
data in one file. ADR 0021 says what is stored: revisions with complete lists of files and fact
sets. The storage must take a change completely or not at all, publish a finished stage in one
step, answer each question from one state while others write, store equal things once, and
remove what nobody needs.

**What is wrong today**

- Every revision is a complete copy, and nothing is ever removed. Words and vectors are lost
  when the program ends.
- After a crash, half a file counts as complete, because it is written straight to its final
  name and nobody checks the hash again. If a content is missing, an answer holds an empty text
  (`cie-retrieval/src/query.rs`).
- Facts, coverage and chunks of a revision are stored one after the other, and one question
  reads in several steps. It can meet a revision that is only half there.
- 64 SQL statements stand in six files of `cie-graph` and `cie-indexing`. The PostgreSQL store
  also merges and checks facts, which moves to `cie-sync` (ADR 0021).

**Measured** with the facts of CIE (193 files, 2,359 entities, 10,480 relationships) on the
owner's laptop, from Python. RFC 0003 has the full table.

| | PostgreSQL, today's tables | SQLite, new tables |
|---|---|---|
| Storing one version, and its size (SQLite: without contents, chunks, words and vectors) | 5.2 s, 45 MB | 0.1 s, 1.5 MB |
| Callers to depth 3, median / slowest of 20 | 15 / 20 ms | 0.1 / 1 ms |
| One save of a large file, safely on disk | not measured | 16 ms, slowest 161 ms |
| Lists of a revision with 10,000 files and 20,000 sets | not measured | 0.2 s, 0.5 MB |
| Cleaning up 251 of 301 versions, in one transaction | not built | 1.4 s |

## Decision

A **transaction** is a group of writes that is stored completely or not at all. In a **read
transaction**, all reading sees the same state of the file.

### 1. One file for each project

| File in `<data folder>/<tenant>/` | Holds |
|---|---|
| `<project>.db` | The database |
| `<project>.db-wal`, `<project>.db-shm` | The newest writes, while the file is in use or after a crash. They belong to the database. Nobody may copy or delete them alone. |
| `<project>.lock`, `<project>.open` | Nothing. They serve for the two locks of section 2. They are never deleted or replaced while the project exists. |

- The `TenantScope` of a call chooses the file. Both identifiers must be 64 hexadecimal digits
  in lower case, so no name can lead out of the folder. CIE refuses a tenant folder or database
  that is a link to another place. Who may write to the data folder is trusted.
- The table `project` has one row, which every transaction reads first. The call fails if the
  file belongs to another scope, has newer tables than this program knows.
- A question about a project without a file fails with "unknown project". The first change or
  deployment record creates the file and takes the lock for that moment. The folder must be on
  a local disk, because all programs that use a file share memory.

### 2. Several programs

- **Asking and handing in changes:** any number of programs. SQLite lets one write at a time,
  and the others wait up to 5 s.
- **Running the stages and cleaning up:** one program at a time. It holds a lock on
  `<project>.lock`, which the operating system releases when the program ends, also after a
  crash. A program that does not get the lock can do everything else, and tries again every few
  seconds.
- **Having a project open.** Every program holds a shared lock on `<project>.open` before its
  first and until after its last connection. Restoring, migrating and deleting need this lock for
  themselves alone. If any program still has the project open, they are refused after 5 s and
  change nothing.
- **Kind of lock.** `File::try_lock` and `try_lock_shared` of Rust's standard library, which use
  `LockFileEx` on Windows and `flock` on Linux. The lock belongs to the open file, so closing
  another file cannot release it, and a program keeps it as long as it keeps the file open. CIE
  opens the database itself only through SQLite, because on Linux closing it by other means would
  release SQLite's own locks.
- **Noticing changes.** SQLite keeps a number that changes when another connection has stored
  something (`PRAGMA data_version`). The program with the lock reads it every 250 ms, a
  setting, always on the same reading connection kept for this, and then looks for due stages.
  Its own changes wake it directly. So it also sees requests from other programs, such as
  a forced run. Without such a program, changes and requests wait in the file.

### 3. Settings and connections

- WAL: new data first goes to a second file, so questions and the writer do not block each
  other. `synchronous=FULL`: an accepted change is on the disk before the caller hears of it.
  `STRICT` tables: a column takes only values of its type. `foreign_keys=ON`, 5 s waiting time,
  32 MB cache for the connection that writes and 8 MB for each that reads.
- In each program, a project has one connection that writes and up to four that read, a
  setting. Those that read cannot change tables (`query_only`). This guards against
  mistakes of CIE and is no protection against a hostile program. `sqlx` runs each on its own
  thread, so no async thread is blocked. Further questions wait, and the waiting counts as part
  of their time. Each connection checks its settings when it is opened and is refused if one does
  not hold.
- Reading connections are opened when needed and closed after a minute without work. A project
  uses at most 64 MB of cache. All projects of a program together get 256 MB, a setting. To stay
  below it, the program closes the project not used for longest. The trial had one connection and
  stayed below 80 MB. The finished pool is not measured yet.
- **The second file (`-wal`).** Its content must be moved into the database (a checkpoint), or it
  grows without end. An old question that still reads can hold this up.

| When | What |
|---|---|
| About every 1,000 pages | SQLite moves what it can, without waiting (`PASSIVE`) |
| Between two runs | The program with the lock moves everything and empties the file (`TRUNCATE`), and waits up to 1 s. If a question holds it up, it tries again after 1 s, then after twice as long each time, up to 60 s. |
| The file exceeds 256 MB, a setting | It does the same and waits up to 35 s. Nobody can write meanwhile, so no new question can hold it up, and the old ones end after 30 s at the latest. Changes handed in can fail after 5 s and are sent again. |
| Even that fails | A program must have hung. CIE goes on, reports the size of the file and how old the oldest attempt is, and tries again after 60 s. |

In a trial, six readers asked questions of 0.45 s that overlapped without a gap. Without waiting,
the file was never emptied. With a wait longer than a question, it was emptied 8 times out of 8,
after 1.1 s at most.

### 4. Transactions

| Transaction | Contains |
|---|---|
| Store contents | New contents of a change, up to 8 MB at a time. No list names them yet. |
| Accept a change | File list, revision, move of the reference, and events, as after an undo. Contents that cleaning removed meanwhile are stored again here. |
| Write a set | One set with everything in it, and its new texts with their words |
| Write vectors | Those of one call of the model, at most 64 (ADR 0020) |
| Publish a stage | First the check that the syntax result it was built on, its sets and the compared results are still there. Then the result with its list of sets, coverage and events. An earlier result of the same revision and stage goes, and so does the attempt. |
| Note an attempt, a request, a failure or a deployment | One or a few rows. A normal close sets a running attempt back to waiting. |
| Activate a model | The switch, and its events |
| Answer a question | All its reading, from start to end |

1. **Questions.** The first read fixes the state. What is stored or deleted afterwards, also by
   another program, the question does not see. So cleaning up needs no list of running
   questions. The model is fixed by its identity and computes the vector of the question before
   the transaction starts. The question then searches only vectors of this model (ADR 0021).
2. **Writing** starts with `BEGIN IMMEDIATE`, which waits for its turn. A transaction that
   first reads and then writes would be refused at once if another one had written in between.
3. **Two changes at the same moment.** Hashes, identifiers and the list of events are computed
   before the transaction. Inside, CIE checks that the workspace still stands at the followed
   revision, and that the same results still answer for every reference concerned. If not, the
   list of events is worked out again. The second change waits, finds that
   the workspace has moved on, and is refused (ADR 0021). Changes to different workspaces are
   both accepted.
4. **What is already stored** is looked up inside the transaction that relies on it. So a
   content can be handed in while cleaning removes the same one. If cleaning comes first, the
   content is stored again. If the change comes first, the content is listed and stays.
5. **Crashes.** A program that is killed between two sets, or before publishing, leaves whole
   sets or contents that no list names. They are found by their hash, or cleaning removes them.
6. **Too long a wait.** After 5 s a caller gets an error and can send again. A run keeps its
   result and tries again.

### 5. Tables

The key stands before the semicolon. **Bold** columns are unique too, `*` marks a further
index, and `?` a value that can be missing.

| Table | Columns | Holds |
|---|---|---|
| `project` | tenant, project, version, numbers, settings, event_generation, forced_runs | One row: whose file this is, the version of the tables, the numbers in the code of the CIE that runs the stages, the settings that change facts (limits, platforms, ingestion rules), the generation of events, and the number that a forced run raises. All programs use these settings. |
| `repository` | repository_no; **id**, name, source_kind | One in v1 |
| `content` | content_no; **hash**, bytes | Each file content once |
| `artifact` | artifact_no; **id**, path, content_no* | One path with one content |
| `revision` | revision_no; **id**, repository_no | A state of all files. It never changes. |
| `manifest` | revision_no, artifact_no; label | The complete file list. The label is one number for kind, generated and vendored. It stands here, because changed rules can label the same file differently. |
| `skipped` | revision_no, path; reason | Files that were left out |
| `reference_move` | reference, number; revision_no*, saved, base, rules, time, left_at? | What a reference stood for, in order, and the hash of the ingestion rules under which it was read |
| `result` | result_no; **revision_no, stage, space_no**, numbers, input*, code?, texts?, reusable, outdated, coverage?, time | A finished stage. `space_no` names the model of a vector stage. For the other stages it is always 0, never empty, and a rule of the table checks this. `code` is the hash of the entities from Rust and Cargo files in the syntax result. The syntax result names its own, a semantic result the one it was built on, and both are used together only if they are equal (ADR 0021). `texts` is the same for the chunks: the hash of all their texts, which a vector stage was built on (added in step 3). |
| `result_set` | result_no, set_no* | The sets of a result |
| `attempt` | revision_no, stage, space_no (as in `result`); state, input?, starts, reason?, time | The last attempt: requested (a Git revision, or another try), running or failed. A due stage of a workspace waits without a row. |
| `fact_set` | set_no; **hash**, stage, artifact_no*? | What one stage found in one file |
| `entity` | entity_no; **key**, kind, qualified_name* | A short number for each entity key |
| `set_entity` | set_no, entity_no*; name*, place?, signature?, body? | An entity as this set describes it. Two items with the same key can have different short names. |
| `set_symbol` | set_no, entity_no*; symbol | The symbol that rust-analyzer gives to an entity |
| `kind` | kind_no; **name** | A short number for each kind of relationship |
| `origin` | origin_no; **method, grade, producer, producer_version** | Who found a piece of evidence, and how. The version names the tool too, such as rust-analyzer's. Whether the producer may claim the grade was checked before (ADR 0021). |
| `set_relationship` | set_no, source_no*, target_no*, kind_no, qualifier; grade, attributes, evidence | A relationship with its evidence from this file |
| `set_chunk` | set_no, chunk_id; entity_no, text_no*, start_byte, end_byte | The chunks of a file |
| `text` | text_no; **hash, splitter**, word_count | Each different text once, as a hash, with the number of its words. A changed word splitter gives new rows, and the vectors are copied to them. |
| `term` | term_no; **word** | Each word once. Today a word is a hash with 32 bits, so two words could count as one. |
| `text_word` | term_no, text_no*; weight | The words of a text |
| `embedding_space` | space_no; **id**, model, dimension, active | The models. The identity covers all that can change a vector (ADR 0020). At most one is active, and activating one deletes nothing. |
| `text_vector` | vector_no; **text_no, space_no**, vector, cut_off | The vector of a text as 4-byte numbers, and whether the model did not read the text to its end |
| `event` | number; time, reference, stage?, before?, after?, files, count, entities?, deployment? | Events, of a stage or of a deployment ([ADR 0023](0023-changes-between-revisions.md)). They hold the identifiers of the revisions, and key, kind, full name and marks of each entity, because row numbers can be used again. A number of an event is never used twice (`AUTOINCREMENT`). |
| `deployment` | deployment_no; **environment, service, started**, commit_sha, ended?, package?, reporter, reporter_version, reporter_id | Deployments as they were reported. The end is worked out when reading (ADR 0023). |

- **Numbers** (`_no`) take the place of keys with 64 characters and never leave the adapter.
  Tables refer to each other by them. A number can be used again only after its row and every row
  that names it are gone. The program itself remembers none from one transaction to the next.
  **Nothing is
  ordered by them**: a fresh index would number differently. Hashes and identifiers have 32
  bytes.
- **Results.** `numbers` holds the numbers in CIE's code and the limits, `input` the hash of
  all else that the stage read. So every program sees whether a result may still answer.
  `reusable` is off if a result must never be taken over. `outdated` is on if it still answers
  although something on the computer changed (ADR 0021). A new syntax
  result removes the semantic or vector result of the revision if the part they were built on is
  another one now, and that stage is due again.
- **Foreign keys** are rules by which SQLite guards the links between tables. What belongs to a
  revision, a result, a set or a text is deleted together with it. `result_set` points to
  `fact_set` without this, so SQLite itself refuses to list a set that does not exist and to
  delete one that is still listed. These links have no such rule, because it would need further
  indexes, in the file list on a very long table: `manifest` to `artifact`, `artifact` to
  `content`, `fact_set` to `artifact`, sets to `entity`, `set_chunk` to `text`,
  `set_relationship` to `kind`, `text_word` to `term`, and evidence to `origin`. For each,
  cleaning asks in the deleting transaction whether a row still names the item, and the check
  of section 12 finds a link without a target.
- **Grades** are stored as 0 to 3 in the order of RFC 0001. Every
  relationship in a set has one. Runtime evidence never stands in sets.
- Tables whose key begins with a revision, result, set or term are stored in the order of their
  key (`WITHOUT ROWID`), so what is read together lies together. `content` and `text_vector`
  have long rows and are ordinary tables.

### 6. Relationships and evidence

Evidence is packed into the row of its relationship: for each piece the number of its `origin`,
one byte for its form, and the place. That is bytes, lines and columns for a span, line and
column for a record of rust-analyzer, and the text of the place for a manifest. Rare forms are
kept as JSON. The set names the file.

To read a relationship of a revision, for an answer or for `ChangesBetween` (ADR 0023), CIE

1. takes the rows with this kind, these ends and this qualifier from **all** sets that the
   results of the revision list. There are several if the evidence stands in several files;
2. takes the best grade of all. The attributes are the same in each;
3. unpacks the evidence, computes each `EvidenceId` as RFC 0001 §5 says, and sorts by it, as
   today. The identifier contains the revision, so it cannot be stored in a set that several
   revisions share.

### 7. Questions to the graph

The loop of ADR 0017 and its limits stay in `cie-graph`. It asks the adapter for one level at a
time. For outgoing relationships (without the filter for kinds):

```sql
SELECT r.source_no, r.target_no, r.kind_no, r.qualifier, max(r.grade)
FROM json_each(:level) AS f
CROSS JOIN set_relationship AS r ON r.source_no = f.value
WHERE EXISTS (SELECT 1 FROM result_set AS l
              WHERE l.result_no IN (:syntax, :semantic) AND l.set_no = r.set_no)
GROUP BY 1, 2, 3, 4 HAVING max(r.grade) >= :min_grade
```

- The list of the result keeps out relationships of other versions. Both ends were checked
  before the stage was published (ADR 0021).
- `CROSS JOIN` fixes the order in which SQLite works: from each entity through the index to its
  relationships. The plan therefore cannot change by itself, and a test reads it.
- CIE orders the relationships by grade and then identifier, as today, and keeps as many for
  each entity as the limit allows. The trial cut the list inside SQLite, in the order of its
  numbers. That is faster for an entity with thousands of relationships, but would depend on
  what was indexed before.
- `DEPLOYED_IN` is not stored in sets. It is added from the deployment records (ADR 0023).

### 8. Words, vectors, names and time limits

- **Words.** `text_word` holds what `sparse_document` gives today, a term and its weight, with
  the word itself in place of its hash. SQLite finds the texts of the revision that share a term
  with the question. The score is computed in Rust as in `memory.rs`: weight times rarity,
  added up.
- **Rarity** is counted over the chunks of the revision. Each `ChunkId` counts once, also if
  its file stands at two paths. Generated and vendored files count too and are left out only
  afterwards, as today. So for one version the scores stay equal. A trial took 6 ms for 20,000
  texts, without counting the chunks. SQLite's own text search has another formula and would
  count over all versions.
- **Vectors** are read from the file for each question and compared exactly, in Rust: 0.18 s
  for 50,000 in the trial, of which comparing took 0.01 s. Equal scores are ordered by
  `ChunkId`, also where the list is cut.
- **Similar names** are looked for only if nothing has the name. The measure is that of
  PostgreSQL: each word in lower case gets two spaces in front and one behind and is cut into
  pieces of three characters. The similarity is the number of common pieces divided by the
  number of different ones, and must be at least 0.3. Characters are Unicode characters, and
  everything but letters and digits separates words. Before PostgreSQL goes, its answers to a
  list of names with `_`, `::`, digits and other scripts are stored, and the new code must give
  the same. CIE compares the names in `entity`, then
  checks, best first, which of them the revision has. How long this takes has not been
  measured.
- **Time limits.** SQLite calls CIE regularly while it works, and CIE stops it when the time is
  over (`set_progress_handler`). `sqlx` offers this without `unsafe`, and in a trial a question
  was stopped after the 300 ms that were set. Waiting for SQLite, a stage and the model have
  time limits of their own, and each is named in its error. Loops in Rust look at the clock
  themselves. A traversal then returns what it has found (ADR 0017), and a comparison follows
  ADR 0023. All other questions get 30 s and then fail, because half a list of candidates would
  look like a whole one.

### 9. Cleaning up

| Revisions | Kept |
|---|---|
| For each workspace: the current one, the newest saved one, the answering ones, the newest with all stages finished, and its base | Always |
| Commits named in a deployment record, the revision a run is working on | Always |
| Git revisions | Until removed on request |
| Other saved states of a workspace | 7 days after the workspace left them, a setting |
| Other unsaved states of a workspace | Until the next cleaning |

A revision stays as long as one of its references needs it. Closing a workspace or removing a
Git revision deletes its moves and stores the events that ADR 0023 lists for this. A commit
that a deployment record or an open workspace needs cannot be removed. What nothing keeps any
more goes at the next cleaning, in this order:

1. Events older than 7 days.
2. Revisions, with their file lists, moves, attempts and results. A result goes before its sets.
3. Sets that no result lists, with their contents.
4. Texts that no chunk uses, with words and vectors. Words that no text uses. Entities that no
   set names. Files that no list and no set names, then contents that no file uses.

- **Looked up, not counted.** CIE searches for candidates in a read transaction, which disturbs
  nobody. A writing transaction checks each of them again and deletes those that are still
  unused. A revision that an undo in another program has made current in between stays. If it
  was already deleted, the undo stores it again, and its stages run again.
- **Short transactions.** Each ends after about 100 ms, but deletes at least one item. Then CIE
  pauses for 100 ms, because a waiting program looks at least this often whether it is its
  turn.
- **When.** At start and once a day, by the program with the lock, while no stage runs, because
  a run stores sets before a list names them. If a stage becomes due, cleaning stops after its
  current transaction and goes on later. The same search without deleting gives a preview.
- **Space.** The file does not shrink, but free space is used again: in the trial, 250 further
  saves did not make it larger. `VACUUM` on request makes it smaller. It needs free disk space
  for a new copy, and changes from other programs can fail meanwhile.
- **`remove_space`** deletes the vectors of a model that is not active, only on request: first
  its results, then the vectors in short transactions, last the model.

Added when this was built (step 7 of Phase 5):

- **Moves are kept, not revisions.** CIE decides for each move of a workspace whether it is
  still needed. A revision goes when no move names it. So a state that also belongs to a commit
  stays, while the workspace forgets that it was there.
- **"The answering ones"** are those for every question: with and without calls, and with the
  vectors of each model of the project, also of one that is not active.
- **The 7 days** need the time at which a workspace left a state, because the state that came
  next can be gone long before. Each move now holds it (`left_at`).
- **The age of an answer** counts from the first of several moves to the same state. Only moves
  that followed each other directly count, or an undo would seem older after a cleaning.
- **Every kind is searched anew** when its turn comes, so what others left meanwhile goes too. The
  preview makes the same searches in one read transaction and passes on what would be gone.
- **A stage that becomes due** waits for the present transaction only. Cleaning starts again at
  the earliest 5 s later.
- **A commit that was ever deployed stays,** also after the deployment ended. A workspace knows
  only the files of its base. If two commits have the same files, neither can be removed.
- **Rows of runs** that no result names go too. Kinds, origins, repositories and models are
  few and stay.
- **Only the program with the lock** may clean, so it must be handed the proof of having it.
  Removing a commit or a model needs no lock.

### 10. Copies, restoring, deleting a project

- **Copy.** `VACUUM INTO` writes a copy with one state of the file while CIE runs. It gets its
  final name only after SQLite's check. Deployment records need such copies.
- **Restore** needs both locks, `<project>.open` for itself alone. So no other program has the
  project open, and none can open it meanwhile.
  1. The copy is copied to `<project>.new`, checked, also its tenant, project and version, and
     its events begin anew. The file is closed and written to the disk.
  2. A small file `<project>.restore` is written to the disk. From now on the restore counts.
  3. The database, `-wal` and `-shm` are renamed to `<project>.old` with the same endings.
  4. `<project>.new` is renamed to the database.
  5. The database is opened and checked. Then `<project>.restore` is deleted, and after it the
     old files. If the check fails, the old files get their names back.

  After each step the folder is written to the disk too, where the system offers this (Linux). On
  Windows CIE relies on the file system for the order of renames.

  Whoever opens a project looks for `<project>.restore` first. If it is there, both locks are
  needed, and the restore goes on: at step 3 if `<project>.new` still exists, else at step 5.
  If it is not there, a leftover `.new` or `.old` is deleted. So a kill at any point leaves the
  old or the new state, never an empty project. A power cut has not been tested.

  Added when this was built (step 6 of Phase 5):
  - `<project>.restore` also says whether the project had a file before. Without one, a restore
    makes the project, for example on another computer.
  - A copy made by an older CIE gets the present tables in `<project>.new`. The copy itself is
    never written to.
  - Refused are a copy of another project, a damaged one, one made by a newer CIE, and one with
    unfinished changes beside it (`-wal`, `-journal`). A project of a newer CIE is not replaced
    either. A project file that cannot be read any more is replaced, because that is what a
    restore is for.
  - The target of a copy must not exist. Until it is checked, the copy is named `<target>.part`.
  - Both are functions of `SqliteStore` and of no interface, because a file is a matter of this
    storage alone.
- **Events begin anew** (ADR 0023) in a new file, after a restore, after an update that makes
  old results useless, and after a migration that empties facts. In one transaction, before any
  stage runs, all events go, the project gets a new random generation, and the numbers start at
  1. A clock is not involved.
- **Delete** is built in Phase 6, as the work order plans. It needs both locks like a restore, so
  it never removes a file that another program uses. Then the database and its side files are
  deleted. Copies that someone made stay.

### 11. Versions of the file, and privacy

- Tables change through numbered SQL files in `adapters/sqlite-store/migrations`, run by
  `sqlx`, each in one transaction. A file is applied once and never edited. New columns come
  first, old ones leave in a later version. Only a program with both locks applies them, so no
  other program has the project open with the old tables.
- Four versions are kept apart: that of the tables (`version`), the numbers in CIE's code
  (`numbers`), the settings of the project (`settings`), and the ingestion rules of each move.
- The program with the lock notes in `project` the numbers in its code. A program with other
  numbers is refused, with both versions in the message, because each would void the results of
  the other. So is a program that finds tables of a newer CIE. If an older CIE has the project
  open, a newer one says so and does not open the project. A running program notices this in
  its next transaction.
- A migration that changes how facts are packed empties their tables and converts nothing,
  because facts can be computed again. Files, revisions, references and deployment records
  stay.
- **Privacy.** SQLite has no network code. SQLite refuses to load extensions until a program
  switches that on. With the feature `sqlite-bundled`, `sqlx` has no function for this; the
  shorter `sqlite` would bring one. Names, contents and
  questions are values, never part of a statement, and `sqlx` writes only statements to its
  log.
- The file is not encrypted (RFC 0003), and copies are as sensitive as the file. Only the rights
  of the operating system protect them. On Linux CIE creates folder and files for their owner
  alone. On Windows they get the rights of the folder.
- Deleted data stays in the free space of the file until it is overwritten. `VACUUM` leaves it
  out of the new file, but the disk itself may still hold it. CIE promises no secure erasure.

### 12. The check of a file

Tests run it after each step, and a user can ask for it. Besides SQLite's own checks of the
file and the foreign keys, it names every case in which one of these is not true:

- Every content, revision and set has the hash it is named by. Every number leads to an
  existing row. No revision has two files with the same path.
- In a finished stage, both ends of every relationship and the entities of all chunks and
  symbols belong to the revision. Each entity stands in one syntax set, and there is one
  `Repository`.
- Rows of one relationship in several sets have the same attributes, and each has evidence.
- Every text has its words, and every text of a finished vector stage has its vector.
- After a complete cleaning, nothing is left that no list names.

It cannot see a wrong fact. The test "incremental equals full" of the
[plan](../phases/phase-5-plan.md) does that.

### 13. What takes the place of each PostgreSQL feature

| PostgreSQL today | SQLite |
|---|---|
| `tenant_id`, `project_id` first in every key | One file for each project |
| Several writers, `SELECT ... FOR NO KEY UPDATE` | One writer at a time, `BEGIN IMMEDIATE` |
| `REPEATABLE READ READ ONLY` | A read transaction on a `query_only` connection |
| `INSERT ... SELECT ... FROM unnest(...)`, 5,000 rows at once | One prepared statement for each row in one transaction. From Rust, 20,000 rows took 0.3 s. |
| `ON CONFLICT DO NOTHING`, `CHECK`, unique index `WHERE active` | The same |
| `= ANY(...)`, `unnest ... WITH ORDINALITY`, `cardinality` | `json_each` with a list of numbers |
| `CROSS JOIN LATERAL ... LIMIT`, `NULLS LAST` | One statement for each level, ordered and cut in Rust |
| `UPDATE ... FROM unnest` with `COALESCE`, to add a symbol later | A row in `set_symbol`. Facts are never changed. |
| `DELETE ... USING` and seven more statements in `discard_index` | A new result replaces the old one |
| `JSONB` for attributes and evidence | JSON as text, packed evidence |
| `statement_timeout`, error 57014 | `set_progress_handler`, error 9 |
| `ANALYZE`, row counts from `pg_class` | Not needed, `CROSS JOIN` fixes the plan |
| `pg_trgm` (`%`, `similarity`), `btree_gin`, GIN indexes | The same measure in Rust. Paths are searched in the file list. |
| `LIKE` with escaped characters | `instr`, because `LIKE` in SQLite treats `A` and `a` as equal |
| `COLLATE "C"`, `BOOLEAN`, `BIGINT` | The default order, byte by byte, and `INTEGER` |
| Chain of `base_revision_id`, one query for each step | Complete file lists |
| Autovacuum, the lock that `sqlx` takes during migrations | Free space is used again by itself, `<project>.lock` |

`sqlx` has no safe way to add functions to SQLite, and `ln` is not compiled in. That is why
rarity and similar names are computed in Rust. The adapter needs no `unsafe` code.

### 14. Interfaces

All SQL moves into the new adapter `adapters/sqlite-store` (`cie-sqlite-store`). `TenantScope`
stays in every function. A **snapshot** is one read transaction, used for one question. It
refuses any scope but its own.

| Interface | Crate | What it does | Compared with today |
|---|---|---|---|
| `GraphStore` | `cie-graph` | Reads: which revision answers, names, paths, facts, one level of relationships, all evidence of a relationship, files and sets that differ between two results, facts of sets that are not published yet, deployment records, the newest event number | Loses `commit_extraction`, `commit_coverage` and `discard_index`. Gains `resolve_revision`, `find_entities`, `entity_infos` and `find_paths`, which only the PostgreSQL type has. |
| `ChunkStore` | `cie-indexing` | Reads: chunks of a revision or of a text, word search, state of the models | New, for functions that `PostgresChunkStore` has without an interface |
| `VectorSearch` | `cie-indexing` | Finds the nearest texts of a revision | The reading half of `VectorStore`. Words are no longer part of it. `RevisionFilter` leaves `ContextRequest`, because a search always has one revision. |
| `VectorStore` | `cie-indexing` | Stores and deletes vectors, `set_head` | Works with texts in place of chunks. Step 3 built only what is used: finding missing vectors and storing them. |
| `BlobStore` | `cie-ingestion` | Reads a content and checks its hash | Loses `put`. Missing or wrong content is an error. |
| `IngestionStore` | `cie-ingestion` | Accepts a change in one transaction | Takes complete lists, contents, the followed revision and events in place of differences |
| `Snapshot` | `cie-retrieval` | `GraphStore`, `ChunkStore`, `VectorSearch` and `BlobStore` over one read transaction, and the function that opens it | New |
| `SyncStore` | `cie-sync` | Writes sets, results, attempts, events, deployments, models. Cleans up. Tells what is due. | New |

- **Who owns the snapshot.** `cie-retrieval`, because it asks the questions and may know all
  four parts. `cie-graph` and `cie-indexing` still do not know each other. `cie-sync` may not
  know `cie-retrieval`, so `SyncStore` opens a snapshot of its own, for comparisons and due
  stages. In the adapter, both are the same type.
- **Shared types.** Events are types of `cie-core`, because accepting and publishing both write
  them. `SyncStore` takes facts only as the type that the check of ADR 0021 returns.
- **Another vector store** is not possible yet. Database and store would share no transaction, so
  an answer could mix versions. It needs a decision of its own: an index that never changes, for
  one revision, list of texts and model, which the database names only once it is complete. The
  interfaces stay for the store in memory that tests use, and `set_head` serves only that one.
- **Calculations** stay outside the adapter: traversal and similar names in `cie-graph`, rarity
  and scores in `cie-indexing`, where the vector store in memory for tests uses them too.
- **Copying, restoring, checking and shrinking** a project, and later deleting it, are
  functions of the adapter without an interface. Only the program that starts CIE calls them.
- **Layers.** `depcheck` lists the new crate as an adapter. It may use all crates above, and
  only composition roots may use it. `cie-graph` and `cie-indexing` no longer need `sqlx`.

### 15. Failure behaviour

| Situation | Result |
|---|---|
| The disk is full | The transaction is undone, and the caller or the stage gets an error. Projects that are open still answer. If even the failure cannot be noted, CIE keeps it in memory and reports it. Cleaning also needs a little free space, and it does not shrink the file. |
| CIE or the computer stops while writing | At the next opening, SQLite drops what was not finished. A killed program was tested (RFC 0003), a power cut was not. |
| A second program wants to run the stages | It is told that another one does so. It can ask and hand in changes, and takes over later. |
| The file is damaged | The call fails and names the file. CIE writes nothing more to it and deletes nothing. The owner restores a copy, or deletes the project and indexes again. That loses workspace history, events, the choice of the model and the deployment records. |
| A newer CIE wrote the file | It is refused (section 11) |
| The data folder is on a network drive | CIE refuses it. Windows shows it in the full path, Linux in the type of the file system in `/proc/self/mounts`. If the type is unknown to CIE, or on other systems, CIE refuses too, until the owner allows this folder in the settings of the program. |

## Consequences

- One file holds a project, and one copy saves it. Tests need no Docker, only a temporary
  folder. Similar names, the order of relationships and packed evidence become our own code.
- **The file grows with every save.** With 301 versions of three large files the trial had 28
  MB. Contents (1.3 MB for CIE), words and vectors come on top.
- **Large projects.** With 10,000 files, each save writes 0.5 MB of lists. A hundred saves a
  day, kept for 7 days, would be 350 MB. The trial held 50 revisions. Whether a save takes
  longer with many more has not been measured.
- The first change set of a large project stores its contents in many short transactions, but
  its file list in one. How long that takes has not been measured.
- The times in the context are a prototype, and the two storages did not hold the same data. The
  plan measures the finished one, also cleaning in short transactions.

## Not decided here

The job queue and closing projects that nobody uses (Phase 6), when copies are made (in Phase 5
only when asked), encryption of the file, object storage, one project on several computers, and
an approximate index for vectors or vectors kept in memory. Stored vectors never change, so
both can be added later.
