# Phase 5 plan: steps, tests and measurements

- Status: Accepted (2026-12-31)
- Date: 2026-12-31
- Needs: [RFC 0003](../rfc/0003-sqlite-and-revisions.md),
  [ADR 0021](../decisions/0021-incremental-indexing.md),
  [ADR 0022](../decisions/0022-storage-in-sqlite.md),
  [ADR 0023](../decisions/0023-changes-between-revisions.md)

This plan says in which order Phase 5 is built, how we find out whether it works, and what
changes in the repository. What is built, and why, stands in the four documents above. Words
such as revision, reference, stage and fact set are explained in ADR 0021.

**Gate B** (`AGENTS.md`) decides about the phase: every answer comes from one revision, and an
index built from changes equals an index built from nothing, on every tested revision.

## 1. Order of work

| Step | Finished and visible for the owner | Tests | Carries out |
|---|---|---|---|
| 1. The project file | After `fn a`, `fn b` and `fn a` again, the workspace stands at the first revision. A killed program leaves a whole change or nothing, never half a file. Answers still come from PostgreSQL. | 12; storage parts of 5, 8 and 14 | RFC 0003 (one file for each project, adapters in tests); ADR 0022 (file, lock, connections, transactions, migrations, check); ADR 0021 (revisions and references) |
| 2. From files to finished stages | The index stays in the file, and a second start answers at once. After an undo, the callers of a function are right. The two labelled imports of walkdir are found. A commit that changes only a document which no code names does not start rust-analyzer. | 1 to 4; graph parts of 13 to 15 | ADR 0021 (computing, checking, stages, skipping, publishing); ADR 0022 (tables, evidence, graph, names, time limits) |
| 3. Search from the file, PostgreSQL leaves | CIE and all its tests run without Docker. Search by meaning works after a restart without computing vectors again. | 13 to 15 complete | RFC 0003 (removing PostgreSQL); ADR 0021 (vector stage, levels); ADR 0022 (words, vectors, interfaces, privacy) |
| 4. Changes from an editor, and answers meanwhile | Names are right soon after typing stops. A question about callers says that it still describes the code before the save, and why. If CIE is killed while rust-analyzer runs, the next start makes up for it. | 5 to 8 complete; 1 and 3 with more cases | ADR 0021 (outdated and failed results, rust-analyzer, editor, runs, which revision answers); ADR 0022 (several programs) |
| 5. What changed between two revisions | CIE answers "Where did `src/tests.rs` move to?" (q10 of the benchmark). After a save, an event names the functions that changed. | 10; events in 1 | ADR 0023 (`ChangesBetween`, renames, events) |
| 6. Deployments, and care of the file | The owner can ask about the code that runs in production, and what changed between the last two deployments. A project can be copied and restored. | 11 and 16 | ADR 0023 (deployments); ADR 0022 (copies, restoring) |
| 7. Cleaning up | A preview shows what would go. The file no longer grows with every save. | 9; cleanings in 1 and 5 | ADR 0022 (cleaning up) |
| 8. Measurements and report | The Phase 5 report with all numbers. The owner decides on Gate B and the merge. | Long runs of the tests of Gate B | Section 3 |

What is built in each step:

1. `adapters/sqlite-store` with one file for each project, its settings, the lock, migrations
   and a check of the whole file. File contents, complete file lists, skipped files and the
   moves of references. The new identifier of a revision. The name of the repository in
   `ChangeSet`. `depcheck` knows the new adapter and lets `cie-graph-integration` use adapters.
2. The way from files to facts moves from test code into `cie-sync`, at first unchanged. Then
   checking and dividing facts, sets, packed evidence, results, skipping and publishing. The
   stages run one after another. Questions about names, paths and the graph read the new file;
   similar names are computed in Rust. Then the corrections, one commit each: imports across
   files, whole signatures, the hash of a document section, the `Repository` entity, a number
   for each producer. `GRAPH_MODEL_VERSION` becomes 4.
3. Chunks, texts and words become part of the syntax stage. Word search, vectors, the change of
   models and the vector stage on SQLite. `cie-retrieval` knows interfaces only and answers
   each question from one snapshot, that is, one state of the file. A missing content is an
   error and no longer an empty text. `index_ready` means all three stages. Then one commit
   removes PostgreSQL (section 5), and the next removes `valid` and `RevisionRange`, which the
   old store needed.
4. Opening a workspace at its base and closing it, change sets, noticing those of other
   programs, reading a folder again, the wait for a pause, one run for each stage, the order in
   which rust-analyzer serves waiting revisions, attempts, outdated results, going on after a
   restart, results of parsing kept in memory. Only the program with the lock runs stages.
   Every answer names its revision, its age and what is missing.
5. `ChangesBetween`, renames, events with their list of changed entities, `events_after`. After an
   update that makes old results useless, all events go.
6. Deployment records, `deployment:<environment>/<service>`, `DEPLOYED_IN`, the kind
   `deployment.Environment`, copies of the file while CIE runs, and restoring
   one. The records cannot be made again, so copies come with them. Deleting a project stays in
   Phase 6.
7. What is kept, cleaning in short transactions at start and once a day, the preview. On
   request: removing a Git revision or the vectors of an old model, and making the file
   smaller. Runs that no result names any more go too (ADR 0024).

**No step needs anything that a later one builds.** Only a program with the lock may change
tables, so the lock comes first. Chunks, texts and words come with the search that reads them
(step 3), and events with the comparison that fills them (step 5). Both bring their own
migration, and results without them are computed again. An earlier version of this plan had
both in step 2, where nothing would have read or tested them. Cleaning comes last, because
it must know bases (step 4), events (step 5) and deployment records (step 6). Until then
nothing is cleaned up.

**Step 4 begins with corrections.** The owner approved
[ADR 0024](../decisions/0024-reuse-completeness-and-authority.md) on 2026-12-31. Its corrections and
their tests come first, each as a commit of its own, before any work on the editor. They are built.
The work on the editor followed on the owner's word and is built too. Decisions made on the way
stand in ADR 0021, "Notes from building it".

Rules for all steps:

- All work stays on a branch. Nothing goes to `main` without the owner's approval.
- Each step can be reviewed on its own and passes all checks of CI at its end.
- Moving code and changing what it does are separate commits, so that a changed number has one
  cause.
- **Two storages until step 3.** CIE has no users yet, only tests and the example program. No
  code writes to both. A test gives the same input to each storage on its own and compares the
  answers; if one of them fails, the test fails. The example uses PostgreSQL until step 2 is
  finished, then SQLite. No index is carried over, so neither storage has to follow the other.
- In step 2 the stages run one after another. That is only a step on the way. From step 4 on they
  run as ADR 0021 says.
- A step that needs tables brings its own numbered migration file. A committed one is never
  edited.
- The owner can try each step with the example program `index_project`, which grows with the
  steps. CIE has no program of its own before Phase 6.

## 2. Tests

Four tools serve several tests:

- **Fresh index:** a new file in which one revision alone is indexed from nothing.
- **Stand-in for rust-analyzer:** test code that connects calls by name and gives its result in
  rust-analyzer's format, so the real resolver takes part. The same input always gives the same
  result, and every input of the semantic stage changes it, so a run that was skipped wrongly
  shows. On command it is slow, fails or is killed.
- **Check of the file** (ADR 0022): it finds broken hashes, missing rows and facts that do not
  fit together. Tests run it after each step.
- **A clock that the test sets,** for pauses, the age of answers and the 7 days.

### The main tests of Gate B

**Test 1. Incremental equals full, on random series of changes.**

- *Edits:* add, change, remove, move and rename files, functions and modules. Change only a
  body, a comment or a header, also behind its first line. Make a name elsewhere unique or
  ambiguous. Break and repair links from documents. Change `Cargo.toml` and `Cargo.lock`. Put
  the same content at two paths and in two packages. Move a file to where it gets a label or is
  skipped.
- *Disturbances:* undo over one or several steps, unsaved states, two workspaces on different
  bases and with the same files, a new base, restarts, failed runs, a raised number of a
  producer, changed ingestion rules, a downloaded package, forced runs, changes from a second
  program, cleanings.
- *Compared after every step,* for each reference and stage, the answering revision with its
  fresh index: files with labels, skipped files, entities, relationships, evidence with
  identifiers, coverage, chunks, words, vectors, and the answers to a fixed list of questions,
  with their order and also where a limit cuts them. The file is checked, and following the
  events must lead to the same entities. Times and internal numbers are not compared. A fresh
  index numbers differently, so an order that depends on these numbers shows as a difference.
  An outdated result is compared under the conditions it was made with.
- *Failure:* any difference, or a due stage that never runs. `proptest`, which CIE already
  uses, then looks for a shorter series that still fails, and that series stays as a test.

**Test 2. The same with the real rust-analyzer,** on fixed projects with several revisions,
forwards and backwards. One revision is also indexed twice from nothing. If those two differ,
the same input gives two results, and the cause must be found before anything else.

| Project in `tests/benchmark` | Today | For this test |
|---|---|---|
| `repo` | A small package, one state | Edits made by the test |
| `walkdir` | Version 2.5.0, one state | Edits made by the test: a body, a header, a second function with a known name, a dependency |
| `walkdir/renames` | Two cases, before and after, only the moved files | The test adds `Cargo.toml` and `src/lib.rs` in a temporary folder. The copies stay as they are, because a test compares them with the original commits. |
| `revisions` | **New** | A small package in about six states: ambiguous calls, a changed parameter on the third line of a header, renames, links from documents, code for one platform only |

**Test 5. One revision for each answer.** Every revision carries its own mark in names, calls,
documents and vectors. All types of question run while revisions are written, undone and
cleaned up, in the same program and in a second one. *Failure:* an answer with two marks, or
with another mark than the revision it names.

**Test 6. Which revision answers.** One case for every row of the table in ADR 0021 (which
revision answers), with another model becoming active during the question, and with the missing
stage waiting, running, failed, not planned and outdated. Also a function that was just added,
an unknown entity, no model and a failing model. *Failure:* another revision than the rule
says, a missing note, or an empty answer where the rule demands an error.

**Gate B passes** if tests 1 to 6, 8, 9 and 14 pass without exception on Windows (the laptop)
and Linux (CI). Test 1 has fixed amounts, which may be raised but not lowered without the
owner. A normal run plays the seeds 1 to 50 with 30 changes each. The long run before the gate
plays the seeds 1 to 2,000 with 50 changes each, and the report names them. Test 2 plays every
state of its projects and the last 40 commits of CIE. No failing series is left out, and no run
is repeated until it passes. A failure that cannot be corrected in this phase goes to the
owner. The time limit for reading a file depends on how busy the computer is, so tests 1 and 2
set it high, and test 3 checks it.

### The other tests

| # | What it does | What counts as a failure | Protects |
|---|---|---|---|
| 3 | **Skipped steps.** Changes each input of each stage alone, then something that is no input. The same for results of parsing kept in memory. Has a case for each outcome in the table of ADR 0021, section 5: complete, gaps, cut short, input changed, failed. A changed document must not start rust-analyzer. | The stage does not run, or runs without need. An outcome is taken over, published or named other than that table says. A result is published for a syntax result that was replaced meanwhile. | Skipping, inputs of the stages |
| 4 | **Numbers of the producers.** Keeps a hash of all facts of `repo`, `walkdir` and `revisions` for each producer, with the stand-in. | The hash changes, but the number does not | No old facts after an update of CIE |
| 7 | **Changes and runs.** Refused change sets, a lost reply, two senders, a skipped file. Pauses of 300 ms and 2 s. Save, and type on within a second. Order of waiting revisions. A second program that hands in changes, and one that wants to run stages. A writer that blocks the others for more than 5 s. | Two runs for one unit of work, a saved mark that is lost when the same content is sent again, a started run that is dropped, a saved state without calls, rust-analyzer started by unsaved typing, old content that stays, a change of another program that is not noticed, a result lost because it had to wait, a stage lost after a restart | Changes from an editor, runs, the lock |
| 8 | **Crash.** Kills the program before and after each transaction, also of a migration, and at random moments, then starts it again. Imitates a full disk with SQLite's limit on the size of a file. | The check of the file fails, a half-finished stage is visible, or CIE does not start after two crashes in one stage | Transactions, publishing, attempts |
| 9 | **Cleaning up.** One case for each kind of revision that is kept or not, also a saved state whose calls are still due, and events after 7 days. Another program undoes a change between two cleaning transactions, or hands in a content that is just being removed. A stage becomes due. | A question loses its answer or gets another one, something in use goes, something unused stays, the preview was wrong, another program waits until its 5 s are over, or cleaning goes on beside a stage | What is kept |
| 10 | **Comparisons, renames, events.** `ChangesBetween` against a comparison of two fresh indexes, in both directions. Renames that must be found: the three labelled ones with their 56, 47 and 3 functions, a renamed function, one edited while its module moved. Renames that must not be found: two equal candidates, two unrelated modules `util`. Every case in the table of events in ADR 0023. A reader who had read every event, after an update of CIE and after the same copy was restored twice. | Any difference, a missed or wrong rename, a rename without asking for guesses, shifted lines shown as a change, calls shown as removed that were only not compared, a list that was cut without saying so, a reader who does not notice that events began anew | ADR 0023 |
| 11 | **Deployments.** Records that arrive late, twice, in the wrong order or without an end, records that must be refused, and a repetition that lacks a known end. A commit that is not indexed. An end before the next start. A reporter that is not trusted. | A wrong end, a change of the open record without an event, two records for one deployment, `DEPLOYED_IN` without asking for it or at another commit, a record lost by cleaning or a new index | Deployment records |
| 12 | **The project file.** Two tenants with projects of the same name, a file put in another tenant's place, identifiers that are not 64 hexadecimal digits, a folder that is a link, network drives and unknown file systems (Windows and Linux), a connection without the right settings, a question about a project without a file, the settings. An older file, a file from a newer CIE, an older CIE that holds the lock, two programs with other numbers in their code, a migration while another program has the project open. The program with the lock is killed, and another takes over. Overlapping questions of several programs hold up emptying the `-wal` beyond its limit. Another version of SQLite. Damages a file in every way that the check must notice. | Any access to another project's data, a question that creates a file, a newer or damaged file that is written to, files and records lost by a migration, a damage that is not named | One file for each project, migrations, the check |
| 13 | **Privacy.** Tries to load an extension. Uses quotes, `%`, `;` and SQL as names, contents and questions, and looks for them in the log. `cargo deny` and `cargo tree` show what is built. | An extension loads, a name acts as a statement or stands in the log, or the build holds an HTTP client or the driver of a database server | ADR 0020, ADR 0022 |
| 14 | **Old rules on the new storage** (section 5). Also: a relationship to an entity that only an earlier revision has, a producer that claims a grade it may not claim, runtime evidence beside static evidence, one package declared twice under other names, two versions of one package, a declaration without a version in the lockfile, every form of evidence, similar names with the values PostgreSQL gave before it went, how SQLite runs the statement for one level of a traversal, and the vector store in memory in place of the file. | A rule of an existing test is no longer checked, that relationship is accepted, evidence comes back changed, a traversal reads a whole table, or the two vector stores answer differently | Phases 1 to 4, checking facts, graph and names |
| 15 | **Accuracy and search quality,** the existing benchmarks | Another number than in the reports of Phases 3 and 4, apart from the intended corrections | Phases 2 to 4 |
| 16 | **Copies and restoring.** Copies a file while CIE writes. Restores a copy, also one of another project, while another program has the file open, and with CIE killed at each step. | A copy fails the check or answers differently, a restore goes through although it must not, or a reader of events does not notice it | Care of the file |

**Written before the code they check** (`AGENTS.md` section 2): tests 1, 3, 5, 6, 9 and 12, and
the changed rules of `depcheck`. They hold what must never break. The others are written
together with their code.

## 3. Measurements

| What | How | Compared with |
|---|---|---|
| Time from an edit to each finished stage | The last 40 commits of CIE as saves, and single edits without saving. Median and slowest, and each part alone: accepting, pause, computing, storing. Also with other settings than 300 ms, 2 s and, for changes of other programs, 250 ms. | The sums expected in ADR 0021, and a fresh index |
| Size and growth of the file | After the first index, after the 40 commits, after a day of typing played quickly, after cleaning. Also the share of contents, words, vectors and lists. | 45 MB for one version in PostgreSQL, 1.5 MB in the trial. The trial tables held no contents, words or vectors, so the real file will be larger. |
| Questions during writing, and traversal | Every type of question from a second program while the first one writes and cleans up, and how long a writer waits. The traversal test of Phase 3 with its 20,000 functions and 100,000 calls. | The same without writing, and the table in the Phase 3 report |
| A project larger than CIE | All of the above, memory, and the time of rust-analyzer. Proposed: `tokio` 1.55, 582 Rust files with 156,000 lines. It is on the laptop already as a dependency, so nothing is downloaded. | CIE: 83 Rust files with 19,900 lines |
| What the ADRs name as not measured | The first change set of a large project, and a save when several hundred revisions are stored, both also with a generated project of 10,000 files. Similar names. Word search with counting the chunks. One level of a traversal from an entity with thousands of relationships. A comparison of two revisions. Memory with five connections, and with several projects open. Cleaning in short transactions, and how long others wait. Storing from Rust with contents, chunks, words and vectors, first and repeated run. | 5 s, after which a waiting writer gives up, and 2 s, the limit of a traversal and a comparison |
| Effect of skipping and of storing only new sets | Skipped stages, new sets and new texts over the 40 commits | The counts in ADR 0021 |
| Search quality | The benchmarks of Phase 4 with the test stub and the model, CIE itself in the version of the stored results | Phase 4 report; must stay the same (section 5) |
| Renames, q10 and q11 | `ChangesBetween` on the two rename cases, with guesses. R@5 and R@10. | No earlier value, this is the first |

- Limits for times and sizes are set by the owner, only after the first measurement
  (`AGENTS.md` section 2). Until then the report shows numbers and no verdict.
- Renames stay experimental and are no part of Gate B. Test 10 must pass, and the report gives
  the share of right ones among at least 100 checked by hand, as far as CIE and `tokio` have
  them. The owner then decides whether they lose this mark.
- **The laptop stays usable:** at most half of the processors, lowest priority, no builds for
  Windows and Linux at the same time, no measurement beside a build. Long runs can be stopped
  and go on later.
- Each result is stored with hardware, code version and settings, as in
  `tests/benchmark/results`.

## 4. What changes in the repository

| File or folder | Change | Step |
|---|---|---|
| `Cargo.toml`, `Cargo.lock` | Rust 1.94. New member `adapters/sqlite-store`, later without `adapters/local-blob-store`. `sqlx` gets the feature `sqlite-bundled` and loses `postgres`. The shorter feature `sqlite` would bring a function that switches on the loading of extensions. `cie-graph` and `cie-indexing` lose `sqlx`. `tests/benchmark/revisions` joins `exclude`. | 1 to 3 |
| `deny.toml` | The drivers `sqlx-postgres` and `sqlx-mysql` join the refused packages, if `cargo deny` can tell them apart: `Cargo.lock` names both even when they are not built. The new packages looked at so far have licences that are already allowed. | 3 |
| `tools/depcheck` | New adapter, `cie-graph-integration` as a composition root (a program that chooses the adapters), later without the blob store; its tests | 1, 3 |
| `adapters/sqlite-store` | **New:** all SQL, numbered migration files, the lock, the check, copying, restoring and shrinking | 1 to 7 |
| `migrations/0001` to `0009`, `adapters/local-blob-store` | Deleted. The three ingestion tests move to `cie-graph-integration`. | 1, 3 |
| `adapters/local-embeddings` | The benchmark `search_quality` moves to `cie-graph-integration`. The other tests stay and no longer borrow code from there. | 3 |
| `crates/cie-graph` | 48 SQL statements in five files leave. `GraphStore` only reads: it loses `commit_extraction`, `commit_coverage` and `discard_index` and gains the functions for revisions, names and paths. The loop of the traversal stays, similar names are new. | 2, 3 |
| `crates/cie-indexing` | 16 SQL statements in `store.rs` leave. `ChunkStore` is new, `VectorSearch` is the reading half of `VectorStore`, and both work with texts. Rarity and scores are computed here, also for the store in memory, which stays for tests. | 2, 3 |
| `crates/cie-retrieval` | `Snapshot` in place of the PostgreSQL types in `query.rs`, `RevisionFilter` goes, which revision answers | 3, 4 |
| `crates/cie-sync` | Empty today. Gets `SyncStore`, stages, change sets, runs, comparison, events, deployments and cleaning. | 2, 4 to 7 |
| `crates/cie-ingestion` | `IngestionStore` takes complete lists, contents and events (`build_delta` goes). Moves of references, identifier of a revision, hash of the rules, name of the repository, saved or not. `BlobStore` only reads and checks the hash. | 1 to 4 |
| `crates/cie-parsing`, `cie-documents`, `cie-semantic` | Whole signatures, imports, hash of sections, a number for each producer, the inputs of rust-analyzer | 2 |
| `crates/cie-core` | Types for events, the frame of answers, changes, `deployment.Environment` | 2, 4 to 6 |
| `valid`, `valid_from`, `RevisionRange` | Leave nine crates: `cie-core`, `cie-documents`, `cie-entities`, `cie-graph`, `cie-graph-integration`, `cie-indexing`, `cie-parsing`, `cie-relationships`, `cie-semantic`. Five tests of `cie-core` check only ranges and go too. | 3 |
| `crates/cie-graph-integration` | `common/mod.rs` moves to `cie-sync`, `common/db.rs` is replaced. `graph.rs`, `search.rs` and `traversal.rs` lose their SQL. New tests. `index_project` grows. | 1 to 8 |
| `fuzz` | Not part of the workspace, so `cargo test` does not see it break. Built once by hand after `valid` is gone. | 3 |
| `tests/benchmark` | New folder `revisions`, described in `README.md`; new result files. `walkdir` stays unchanged. | 2, 8 |
| `README.md` | "How it works", status, stored vectors, Docker under "Development", layout | 3, 8 |
| `docs/architecture.md` | Principle 7, validity ranges and Rust sketches, repository layout, composition roots, data architecture, pipeline table, versioning, interface table, tenant isolation, job model and scaling, recovery, test layers, the frozen decision on PostgreSQL | 3, 8 |
| RFC 0001; ADR 0001, 0003, 0006, 0008, 0010, 0011, 0015, 0016, 0017, 0019, 0020 | A line "Amended by", nothing else | On approval |
| `.github/workflows`, `.gitignore`, `rust-toolchain.toml`, `cie-evidence`, `cie-sdk`, `apps` | Nothing. The tests start Docker themselves, no workflow names it, and `/data` and `*.db` are already ignored. | |
| `AGENTS.md` | Nothing. It is the owner's file (RFC 0003). | |

## 5. Conditions for removing PostgreSQL

Seventeen tests in six files use a database today: `ingestion.rs` 3, `graph.rs` 2, `search.rs`
6, `traversal.rs` 4, `search_benchmark.rs` 1, and `model.rs` 1, which runs only if the
embedding model is there. The example `index_project` uses one too. PostgreSQL goes when all of
this is true:

- [x] The owner has approved RFC 0003.
- [x] Every rule in these 17 tests is checked on SQLite. The commit lists the new test for each
      rule.
- [x] Before the corrections of step 2, both storages gave the same entities, relationships,
      evidence, coverage, traversals and name matches for walkdir and for CIE.
- [x] Accuracy on walkdir is as in the Phase 3 report, and the two labelled imports are found.
- [x] Search without the graph gives the numbers of the Phase 4 report. With the graph, only
      the new imports may change them, shown by measuring before and after this correction.
- [x] Times of storing, traversing and searching stand beside those of PostgreSQL. If something
      became slower, the owner decides first.
- [x] All checks of CI pass on Windows and Linux, on a computer where Docker is not running.
- [x] `postgres`, `PgPool` and `TEST_DATABASE_URL` are left only in `AGENTS.md`, RFCs, decision
      records, phase documents, `deny.toml` and `Cargo.lock`.
- [x] The commit only removes, so it can be taken back alone.

### For the Phase 5 report

What step 8 found out about the tests:

- **Tests 2 and 4** were missing until step 8, although the plan puts them into step 2.
- **Test 1, first long run:** series failed because of two mistakes in the test. After a crash it
  asked for the same workspace twice and not for both, and a commit made in the first change got a
  name that was taken already. Both were corrected, and all 2,000 series were played again from
  the first one. CIE itself was not changed.
- **Test 2** looks at one platform in a normal run, except for the package `revisions`. The long
  run looks at all three. For the commits of CIE, the new indexes read each commit with CIE's own
  reader for Git, and the index that follows the changes reads folders.

Where the tests of step 7 differ from section 2:

- **Test 9** also compares every preview with what the cleaning then did, and the number of rows
  with those of a new file that holds only the states that stayed.
- **Test 1** now has cleanings in its series, with the 7 days and without them. At the end all
  workspaces are closed and all commits removed, and the tables must be empty.
- **Tests 8 and 5:** the program that is killed and the one that is asked all the time now also
  clean up again and again.
- **Test 10** has its last case, "Git revision removed", among the tests of cleaning.

Where the tests of step 6 differ from section 2:

- **Test 16** stops a restore before each change it makes to a file, and also kills a real
  program 25 times at different moments. The kills found a mistake: a file of SQLite
  (`-journal`) stayed behind. It is corrected.
- **Test 10** now has the case "the same copy restored twice". "Git revision removed" was
  left to step 7.
- **Test 11** left it to step 7 to show that cleaning keeps the records.

Where the tests of step 5 differ from section 2:

- **Test 10** compares with everything that the two revisions hold, read by other, simpler code.
  Test 1 shows that they hold what a fresh index finds. The cases "Git revision removed" and "the
  same copy restored twice" were left to steps 7 and 6, which build them.
- **Test 1** now compares each two states of its series in both directions, and a reader who knows
  only the events must arrive at the same entities.
- One mistake that was put in on purpose passed all of the series: a relationship that two files
  show counted as gone when one of them changed. It has a test of its own now.

Where the tests of step 4 differ from section 2:

- **Test 1** makes its series itself, always the same for one seed, and not with `proptest`. A
  failure names the seed and the change, but no shorter series is looked for. The series hold two
  workspaces, undo, moved and copied files, crashes, forced runs, changes of the computer, new
  bases and restarts. A raised number, other ingestion rules, two senders and a second program
  have tests of their own and are not in the series yet. Of unsaved states only the entities are
  compared. The stand-in for rust-analyzer finds nothing itself, so every call is a guess of the
  resolver, and only the tests of the input show a run that was skipped wrongly.
- **Test 8** imitates a full disk with an error from inside SQLite, not with its limit on the size
  of a file. The program is killed at random moments, not before and after each transaction.
- **Test 7** does not measure times. How soon names are ready comes in step 8.

**Trial of step 5 on real packages.** 404 packages from the owner's computer, all versions of
`windows-*` left out:

- At first 401 could be indexed. Two mistakes stopped the others: a type written with `::` in
  front, as in `impl P for ::std::string::String`, and a heading without words. Both were mistakes
  in the general rules, and both have tests of their own. Now all 404 can be indexed.
- Only names and connections in the syntax were made by CIE as in real use. Calls were guessed by
  name, so the trial says **nothing about how exact calls are** in these packages.
- On `tokio` 1.55.0 (582 Rust files) the real rust-analyzer took part. The first index took 32 s.
  After a function was added, names were right after 1.3 s and calls after 15 s. Whether the calls
  are right was not checked there.

These limits of step 3 must stand in the report beside its good numbers:

- **Windows** is not covered by CI, which runs on Linux only. The 165 tests, the format, `clippy`
  and `depcheck` were run on the owner's Windows laptop by hand.
- **Similar names:** a few characters, such as ½, ² and combining marks of Hindi, count
  differently than in PostgreSQL's `pg_trgm`. So "search quality is unchanged" holds for the
  benchmarks, not for every name.
- **Indexes from earlier builds of the branch.** Those from step 2 are computed again. Those from
  step 3 before the commit `9ef4968` are not, although its message says so. They still answer.
  In both cases the check of the file calls the old sets damaged, although they are not. Deleting
  the data folder helps. Since the corrections of ADR 0024 these indexes are computed again, and
  the check lists their sets as an older format.

Some old checks cannot stay as they are, because the design changes the rule:

| Old check | Now |
|---|---|
| Stored differences between file lists | Goes, there are none |
| Evidence that supports no relationship is stored | Goes, such evidence is dropped |
| Without stored coverage, an answer says "unknown" | A finished semantic stage always has its coverage. Without one the question fails. |
| `discard_index` empties a revision of an older model before it is indexed again | The new result replaces the old one |
| Only an `index_ready` revision can be searched | Words answer once the syntax stage is finished |
| An unknown entity gives an empty answer | An error, from step 4 on |
| Another tenant finds nothing | An error, because that project has no file |
| Lost words make a question fail until the revision is indexed again | Goes, words are in the same file. Lost vectors of another store are still noticed. |
| Two ways to limit vector search to a revision (`RevisionFilter`) agree | `VectorSearch` always searches one revision. Test 14 compares the file with the store in memory. |

## 6. Risks, and what is not part of this phase

| Risk | What we do |
|---|---|
| The file grows too fast in large projects. Each save writes complete lists, in a trial 0.2 s and 0.5 MB for 10,000 files. | Measured with `tokio`. Longer pauses mean fewer lists. Dividing the lists would change tables, but no facts. |
| rust-analyzer takes too long or too much memory. It may use 180 s and 4 GB for each of three platforms, and the laptop has 15.8 GB. | Answers say which code they describe. The limits can be changed. Large projects may need one platform after another. |
| Something on the computer changes rust-analyzer's result, but is not in the list of inputs | Test 3 can only check known inputs. A run can be forced. |
| Wrong or missed renames | They are guesses, shown only on request. For the report, renames found in CIE's own history are checked by hand. How many are missed stays unknown without labels. |
| A rule that the simulation did not cover, because it was a small model | Test 1 uses the real code, and every failing series is kept |
| The number of a producer is not raised | Test 4 sees only what its projects contain. New kinds of code need an example there. |
| Locks and killed programs behave differently on each system | Tests 5, 7 and 8 run on Windows and Linux. macOS is not tested. |
| A power cut, which no trial covered | SQLite reports a change only after the system has confirmed that it is on the disk. This holds if system and disk tell the truth. The index can be made again, deployment records need copies. |
| Search results change by accident | Equal scores keep the order by chunk. For the rarity of a word a chunk counts once, also if its file stands at two paths, as today. |
| The owner refuses a row of RFC 0003 | Rows 1 to 5, 10 and 12 concern the whole plan, row 6 step 4, row 7 step 5, row 8 step 6, row 9 step 7, row 11 only Phase 6. |

**Not part of Phase 5:** the API, the worker, its queue, and how events reach other programs
(Phase 6); watching a folder, symbolic links and Git submodules; a language server that keeps
running; an approximate index for vectors, or vectors kept in memory; Qdrant, object storage,
encryption of the file, and converting old indexes; other languages.
