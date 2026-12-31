# ADR 0021: Incremental indexing

- Status: Accepted (2026-12-31)
- Date: 2026-12-31
- Amended by: [ADR 0024](0024-reuse-completeness-and-authority.md) (inputs, what a result is built
  on, incomplete results, permissions)
- Needs: [RFC 0003](../rfc/0003-sqlite-and-revisions.md), [ADR 0022](0022-storage-in-sqlite.md)
- Amends: ADR 0006 (identity of a revision, file lists), 0010 (version of a producer), 0011 and
  0015 (where and against what facts are checked), 0016 (imports of external packages), 0019
  (outdated results, no more "unknown" coverage) and 0020 (when a revision is `index_ready`)

## Context

Phase 5 keeps the index up to date while code changes. Two promises decide the design:

- **Incremental equals full.** Indexing a change gives exactly what indexing the whole project
  from nothing would give, with the same programs, packages and settings on the computer. There
  are two exceptions, and the answer names the first: a file that a time limit cut short
  (section 5), and things on the computer that CIE does not see (section 6).
- **One revision for each answer.** No answer mixes versions of the code.

### What is wrong or missing today

- After an undo, answers are wrong. When `fn a` is indexed, then `fn b`, then `fn a` again, the
  workspace still answers with `fn b`.
- Every revision stores a complete copy of all facts, and old revisions are never removed.
- One changed line embeds the whole file again, because the identifier of a chunk contains the
  hash of its file.
- Only the first line of an item's header is stored as its signature. In 141 of CIE's 731
  functions a changed parameter could go unnoticed.
- A changed rule in CIE goes unnoticed too. All producers report the version of CIE's package,
  which has been 0.1.0 since the first commit.
- A revision can depend on what was indexed before it. Facts are checked against the entities of
  all earlier revisions, file lists are chains of differences, and the rarity of a word is
  counted over all stored versions.
- The steps from files to a finished index exist only in test code. `cie-sync` is empty.
- A crash can leave half a file that counts as complete (ADR 0022).

### What a change costs

Measured on the last 40 commits of CIE itself (193 files), at the lowest priority:

| | |
|---|---|
| Parse all files, normalise and hash the facts, one thread | 0.3 s, at most 0.7 s |
| rust-analyzer for three platforms | 41 to 53 s |
| Resolve its result | 0.3 to 0.4 s |
| Embed one changed piece of code | 0.1 to 0.3 s |
| New facts of a commit | 7% of a full copy without rust-analyzer; from rust-analyzer, in three commits, 1%, 12% and 13% |

Nearly all the time goes to rust-analyzer, which always reads the whole project.

## Differences from the work order

"Work order" means `AGENTS.md` and the section "Versioning and incremental indexing" of the
architecture. The table covers all documents of Phase 5.

| Work order | This design | Reason |
|---|---|---|
| Parse only changed files, with Tree-sitter's incremental parsing | Compute all facts again. Unchanged files come from memory, a changed file is parsed as a whole. | It takes 0.3 s. A second way to parse would have to be proven equal. |
| Resolve again only an affected set: one step for a changed body, all callers for a changed signature | Resolve everything again | It would save 0.3 s of 45 s. It could also miss facts: 45 times in 40 commits, facts changed in files that nobody had edited. Where this was looked at closely, a name elsewhere had become unique or ambiguous, and a link from a document had appeared or gone. |
| Facts of one file are found by the hash of the file, facts across files have ranges of validity | Every fact stands in a set that is named by the hash of its facts | What is found in a file also depends on its path, its crate and other files |
| Read a workspace as a layer over its base commit | Every revision lists all its files and sets; equal sets are stored once | No answer and no deletion depends on another revision |
| Embed only chunks whose hash changed, mark removed ones | Vectors belong to texts (ADR 0022). A removed chunk is simply not listed. | The hash of a chunk changes with every edit of its file |
| Commit a revision as a whole, then one change event | Publish each stage as a whole, each with its event ([ADR 0023](0023-changes-between-revisions.md)) | Names are ready long before calls |
| Three levels, one after the other | Vectors do not wait for the semantic stage | They do not use it and would wait most of a minute |
| A reference stands for its newest revision | It stands for the newest revision that has what the question needs | No question waits |
| One active run for each workspace | One for each stage of a workspace | Otherwise new names would wait for rust-analyzer |
| Keep all workspace revisions for 7 days | Saved ones for 7 days, unsaved ones until the next cleaning (ADR 0022) | Typing can give thousands a day |
| Reference counts for stored facts | Look up what is still used (ADR 0022) | A wrong count could delete facts in use |
| Git's rename detection and equal signatures | Compare functions, not files (ADR 0023) | Works without a commit, and when only part of a file moved |
| `SUPERSEDES` and `DEPLOYED_IN` are stored in the graph | They are made when a question asks for them (ADR 0023) | One connects two revisions. The other can become known long after its commit was indexed. |
| PostgreSQL with a queue, a separate blob store | SQLite, one file for each project | See RFC 0003 and ADR 0022 |

## Decision

| Word | Meaning |
|---|---|
| Revision | One fixed state of all files |
| Reference | A name whose revision can change, such as `workspace:editor` or `git:<sha>` |
| Stage | One of the three steps of indexing: syntax, semantic, vectors |
| Fact set | What one stage found in one file |
| Answering revision | For a reference and a stage: its newest revision in which that stage is finished |

A *caller* is any program that hands in changes or asks questions, such as an editor. `cie-sync`
is the library that accepts changes and runs the stages. Any program may do the first, but only
one at a time the second (ADR 0022). *At start* means: when a program takes over running the
stages, because it was started or because the one before it ended.

### 1. Compute everything, store only what is new

1. A run computes all facts of the new revision, with the same functions as a first index.
2. A slow step is skipped only if everything its result depends on is the same as in an earlier
   run. That earlier result is then used.
3. The facts are divided into fact sets. Facts without a file form one more set. A set is named
   by the hash of its content and stored once.
4. For each stage, a revision has the complete list of its sets. It depends on no other revision.

### 2. Checking, merging and dividing facts

Today only the PostgreSQL store checks facts. Now `cie-sync` does it in each run, in this order:

1. **Order.** Files are taken in the order of their paths. If several give an entity with the
   same key, the first file wins, with all its values, as in today's test code. This comes before
   `normalize_batch`, which alone would prefer the place nearest to the start of a file.
2. **Merge.** `normalize_batch` (`cie-entities`) derives all identifiers again and joins equal
   relationships with their attributes and evidence.
3. **Check.** `validate_batch` (`cie-relationships`) checks kinds, ends, grades and producers.
   A fixed table names the stage of each kind of relationship. A kind from another stage is
   refused. Both ends must be entities of this revision, for the semantic stage those of its
   stored syntax result. If one fact is refused, the stage fails and publishes nothing.
4. **Divide.** Evidence that supports no relationship is dropped. The rest goes here:

| Fact | Set |
|---|---|
| Entity | Syntax set of the file where it is located, else the set without a file |
| Relationship | One set for each file its evidence names. Each has the same merged attributes, but only its own evidence. |
| Chunk with its words | Syntax set of its file |
| Symbol that rust-analyzer gives to an entity | Semantic set of the file where the entity is located |

- **Hash of a set.** It covers the version of this format, the stage, the path and content of the
  file (or "no file"), and all facts and evidence in a fixed order, with the producers and their
  versions. It does not cover the revision, so `EvidenceId`, which contains it, is computed when
  reading. A set belongs to one path. The same content at two paths gives two sets, because its
  facts depend on the path and the package.
- **What must hold.** Each entity stands in exactly one syntax set of a revision. A relationship
  that stands in several sets has the same attributes in each. Evidence stands in the set of the
  file it names.
- **Grades** stay as RFC 0001 defines them. The grade of a relationship is that of its best
  static evidence. Runtime evidence is never stored in sets and never raises a grade.
- **Dependencies** stay as ADR 0018 defines them. A package depends on its declaration, and the
  declaration on the version in the lockfile. These are two relationships with different ends.
- **Trust.** The program that starts `cie-sync` gives it the trusted producers, with the
  highest grade each may claim (ADR 0015). What a producer says about itself does not count.
  The store accepts only the type that this check returns, so no producer can write facts
  itself. Each piece of `Verified` evidence names the producer with the version of its tool,
  the revision and the place. The result it belongs to adds the input and the time of the run.

### 3. Revisions and references

- **Content.** A revision lists all its files with content, kind and labels ("generated",
  "vendored"), and all skipped files with the reason. Files that the rules ignore, such as
  `target/` and `.git/`, do not belong to the project and are not listed. Otherwise every build
  would give another revision. The chains of differences, whose length the
  Phase 1 report left open, are gone.
- **Identifier.** It is derived from the repository and this whole list, and from nothing else.
  The same state is therefore one revision, whichever workspace or commit it was found in, and
  its results serve all of them. A revision never changes. This replaces the definition of ADR
  0006, which contains the reference but neither kind, labels nor skipped files.
- **Moves.** A reference is a numbered series of moves. A move holds the revision, the time,
  whether the state was saved, whether it is the base of the workspace, and a hash of the
  ingestion rules (ADR 0007) under which the files were read. It is added if the revision, the
  base or the rules change, or if an unsaved state is saved. "Newest" always means the last in
  this series.
- **Undo.** The same files give the same identifier, so the reference moves back to the earlier
  revision, and its results answer again at once. If they were cleaned up, the stages run again.
  A run on the undone state is finished, but answers only as long as the earlier revision has no
  result.
- **Git.** `git:<sha>` works the same way and moves only when changed rules change what is read.
  This settles a question of the Phase 1 report.
- **Repository.** Every revision has one `Repository` entity with the name of the repository.
  `ChangeSet`, which has only a hash of it today, gets the name.

### 4. Stages

| | Syntax | Semantic | Vectors, for each model |
|---|---|---|---|
| Gives | Entities, `CONTAINS`, `IMPORTS`, `DEPENDS_ON`, `DOCUMENTS`, chunks, words | `CALLS`, `REFERENCES`, `DEFINES`, `IMPLEMENTS`, `EXTENDS`, `OVERRIDES`, `TESTS`, guesses, symbols, coverage | One vector for each text |
| Input: files | All, with kind and labels | All Rust and Cargo files, and other files whose name appears in one of them | Each text of the syntax result on its own |
| Input: numbers in CIE's code | Parser, manifest reader, document reader, chunker, word splitter, graph's meaning | Parser, manifest reader, resolver, graph's meaning | Identity of the model (ADR 0020: weights, tokenizer, pooling, cut-off, all that can change a vector) |
| Input: limits | Size, nesting and time for reading a file | The same | None |
| Input: from the computer | Nothing | Which packages of `Cargo.lock` are downloaded, Cargo's settings file of the user, versions of Rust and rust-analyzer, whether the sources of the standard library are there, platforms, number of forced runs | Nothing |

- **Hash of an input.** It is built like the identifiers of RFC 0001 §5, from a fixed domain for
  each stage and named fields in a fixed order. The fields are exactly the rows of this table. A
  field without a value is written as empty, never left out. Lists are sorted. A new field or a
  new format raises a number, so old results do not count. Ingestion rules are no field, because
  all they do shows in the list of files.
- `SemanticProvider` gets a function that reports its inputs as such named fields without running
  the analysis. That the list is complete cannot be proven. Test 3 of the plan changes each field
  alone, and compares runs in which something else changed.
- **Numbers** are constants, which producers give as their version in evidence. A number is
  raised when the same input would give other facts. A test keeps a hash of all facts of fixed
  projects and fails if the hash changes but the number does not.
- **Memory.** What parsing shows of a single file is kept in memory, without the revision, for
  the same content, path, package folder, crate name, numbers and limits, as long as an open
  workspace has the file. What needs several files is computed anew in every run.
- **Settings.** Limits, platforms and ingestion rules are settings of the project, not of a
  program. Otherwise two programs could call each other's results and revisions old.
- **Resolver.** It gets the entities of the stored syntax result, and only those from Rust and
  Cargo files, as today. The places of calls are not stored (ADR 0016). They come from memory, or
  the files are parsed again.
- **Imports** are connected across files and to external packages, which the Phase 2 report left
  open. Two labelled ones must be found: `walkdir` to `pkg:cargo/same-file`, and `walkdir::dent`
  to `walkdir::error`.
- **Signature** is the whole header of an item without the body, with generic parameters and
  `where`. It is put together from the tokens of the syntax tree, with one space between them and
  without comments, so a space inside a text or a missing token still counts. Attributes are not
  part of it. A document section gets a `content_hash` of its text.
- **Level.** It names the last stage up to which all are finished. `index_ready` means all three;
  without an active model the last has nothing to do. ADR 0020 asked for words only.

### 5. Skipping, publishing, outdated results and failures

**Skipping.** Before a stage runs, `cie-sync` determines its input. If any revision of the
project has a finished result with the same input, its list of sets and its coverage are taken
over, and nothing runs. Of the last 39 commits of CIE, 14 changed no Rust or Cargo file. In 7
of these rust-analyzer could be skipped; the other 7 change `README.md`, which CIE's code
names.

**Publishing.** Each new set is written in one transaction. Nobody can see it, because no list
names it. Then one transaction writes the result with its input, list of sets, coverage and
events, in place of an earlier result of the same revision and stage. A crash therefore never
leaves a half-finished stage. Sets without a list are used by the next run or cleaned up.

**Built on.** The later stages depend only on a part of the syntax result, and note a hash of it:

| Stage | Part it is built on |
|---|---|
| Semantic | All entities from Rust and Cargo files, with key, kind, place, signature and body hash |
| Vectors | The hashes of all texts, and the number of the word splitter |

The transaction that publishes a result, also one that is taken over, checks that this part of
the present syntax result has the same hash. If not, nothing is published and the stage is due
again. A question uses a result only if the hashes agree. So calls can never name an entity
that the syntax result lacks, and a changed document neither starts rust-analyzer nor makes
calls useless.

**How complete a result is.** One rule decides about use by other revisions: a result may be
taken over only if the same input always gives the same result.

| Outcome | Published | Taken over | Later stages | The answer says |
|---|---|---|---|---|
| Complete | Yes | Yes | Run | Complete |
| Gaps that the input causes: a file that is no valid text, too large or nested too deeply, or that makes the parser fail | Yes, the coverage names the files | Yes, the gaps would be the same | Run on what is there | Partial, with the files |
| Cut short by the time limit | Yes, the coverage names the files | No | Run on what is there, and their results are not taken over either. Single vectors stay usable, because they depend only on their text. | Partial, with the files |
| The input changed during the run | Yes | No | Run | Outdated |
| Failed: anything else, such as a missing content, a full disk, or rust-analyzer stopped by its limits | No | No | Wait, if it is the syntax stage | The reason, with an older revision or an error |

**Old results**, whose input is no longer the present one:

| Changed | The old result | New run |
|---|---|---|
| A number or a limit, as after an update of CIE | Answers nothing (ADR 0019). If it is a syntax result, the vectors of the revision do not count either. | At start for workspaces (section 8), on request for Git revisions |
| Anything "from the computer", such as a download or a new Rust | Is *outdated*: it still answers, and the answer says so | The same, but also as soon as it is noticed |

- **Comparing.** The program that runs the stages compares the inputs of all answering revisions
  at start and when a run is forced, those of a reference when it moves, and that of a revision
  after its semantic run. A download between two runs is noticed with the next change at the
  latest. Until then the answers cannot mention it.
- **Change during a run.** If the input after a run is another one than before it, the result is
  published, but it is outdated from the start and is never taken over.
- **Marks.** "Outdated" and "never take over" are stored with the result. If the old input comes
  back, "outdated" is removed, except from a result that may never be taken over.
- **Numbers and limits** are stored apart from the rest of the input, so that every program can
  see whether a result may answer. What counts are the numbers of the program that runs the
  stages.

**Attempts** are stored apart from the finished result, so a failure never touches a result. An
attempt belongs to a revision, a stage and an input. A stage without an up-to-date result is in
one of these states:

| State | Meaning | At the next start |
|---|---|---|
| Not planned | The state is unsaved, or nobody asked for this Git revision | The same |
| Waiting | Due, but the pause, another run or the syntax stage comes first | The same |
| Running | Noted before the first step | The program was killed in the middle: it runs again, but counts as failed after the second time. A program that is closed normally sets it back to waiting. |
| Failed | Has a reason | The same |

A failed stage runs again only with the next change, with another input, or on request. CIE can
therefore start even if a file makes it crash.

**Time limits.** Parsing a file may take 2 s of clock time, so the result can depend on how
busy the computer is. If this limit cuts a file short, the result is published and the coverage
names the file. It is neither kept in memory nor taken over, and nor is a semantic result built
on it. The stage runs again with the next change, or on request. If the new syntax result has
another part for a later stage (see "Built on"), the result of that stage goes too. The other
limits always cut at the same place.

### 6. rust-analyzer

- It runs after a save or on request, not while someone types. A request for a workspace counts
  as a save of its present state.
- The whole program analyses one revision at a time, with one process for each platform, up to
  three. Each may use up to 4 GB (ADR 0014).
- A started run is finished, even when newer changes wait. Otherwise steady work would keep calls
  from ever becoming ready.
- Workspaces come before Git revisions, then the one that has waited longest, counted from its
  first save or request that has no result yet. Taking over a result needs no turn.
- **What CIE sees** of the computer is the list in section 4, and nothing else. Environment
  variables, the linker and a changed file inside a downloaded package are examples of what it
  does not see. For them a run can be forced. This raises one number of the project that is part
  of every semantic input, so no later revision takes over a result from before. It holds for the
  whole project on purpose, because all its revisions are analysed on the same computer.

### 7. Changes from an editor

**Opening a workspace** moves it to its base, a Git revision, which counts as saved. Then the
folder is read, or the editor sends what differs. If the base is indexed, it answers until the
workspace has results of its own. A new base, after a commit or a change of branch, works the
same way. A folder without Git has no base, and its first state follows nothing.

**A change set** names the workspace, the revision it follows, the files changed or removed
since, and whether the files were saved. `cie-sync` handles it in one transaction:

1. If the workspace no longer stands at that revision, the change set is refused, and the current
   revision is named. If it gives exactly the current state, it counts as accepted instead: with
   the same saved mark nothing happens, and if it now says "saved", that is noted and all stages
   are due. This helps when a reply got lost or two programs report the same save.
2. If the ingestion rules are not those of the newest move, it is refused, and the caller has the
   project read again.
3. The rules are applied to each file. A file that they skip leaves the revision and is listed as
   skipped. Its old content does not stay. All other files are those of the followed revision.
4. The revision is stored, the workspace moves to it, and its identifier is returned for the next
   change set to follow. Only the stages wait.

- **Reading the folder** counts as a saved change set with all files. It follows the revision at
  which the reading began, so it is refused if the workspace has moved on meanwhile, and the
  caller has it read again. Point 2 does not apply, because no file comes from that revision.
- **Two programs** change the same file: the first change set is accepted, the second refused.
  Its sender can ask what has changed and send again. Then its content counts. CIE never merges
  texts.
- **Saved** concerns the state as a whole. If one file is saved while another is being edited,
  the state counts as saved, with the texts that were sent. It is what the editor sent, which can
  differ from the disk. Saving starts all stages, also when
  the content had been sent before. Unsaved typing starts only the syntax stage.

### 8. Runs

1. For a workspace, all stages are due for its newest saved revision, and the syntax stage also
   for a newer unsaved one. For a Git revision all are due once someone asks for them.
2. Stages start when no change has come for 300 ms, but at most 2 s after the first change that
   no run has taken yet. Both are settings, and measurements may change them.
3. The unit of work is a revision, a stage and, for vectors, a model. It runs once, however many
   references need it. For each stage, a reference has at most one run of its own under way. When
   it ends, the next takes the newest state of that moment, and states in between get no results.
   Different stages can run side by side, but rust-analyzer serves one revision at a time.
4. The syntax stage takes the saved revision first, then the unsaved one. The other two stages
   take the saved one once its syntax stage is finished, without waiting for each other. While
   they work on a revision, its syntax stage is not run again.
5. At start, CIE goes on with every stage that was due and not finished.

Example: someone saves and types on within a second. The syntax stage runs for the saved state,
then for the typed one, which now answers for names. rust-analyzer runs for the saved one.

### 9. Which revision answers

| Question | Needs |
|---|---|
| `SymbolLookup`, `PathLookup`, `DependentsOf`; `Neighborhood` over `CONTAINS`, `IMPORTS`, `DEPENDS_ON`, `DOCUMENTS` and runtime relationships only | Syntax |
| `ImpactOf`; `Neighborhood` over other kinds or over all | Syntax and semantic |
| `ContextForTask` | Syntax; vectors if a model is active and asked for; semantic if the graph is asked for |
| `ChangesBetween` | Syntax; relationships of the semantic stage only if both revisions have them |

1. The reference is resolved once, at the start: to the newest revision that has all needed
   stages. Everything in the answer comes from it. If there is none, the question fails with "not
   ready yet", and names the missing stage and its state.
2. The answer names the revision, how long ago the reference moved to it, its level, its finished
   stages, and which of the used ones are outdated.
3. If there is a newer revision, the answer names it with the state of the missing stage. A
   failure comes with its reason. `SymbolLookup` and `PathLookup`, which return plain lists
   today, get the same frame.
4. If this revision lacks the entity that `ImpactOf`, `DependentsOf` or `Neighborhood` starts
   from, the question fails: with "not ready yet" if a newer revision has it or has no finished
   syntax stage, else with "unknown entity". Today the answer is empty, as if nobody called it.
5. `ContextForTask` first fixes the model by its identity and asks it for the vector of the
   question. Only vectors of this same model are searched, even if another one becomes active
   meanwhile. If the model cannot answer, or no revision has all its vectors, the vector stage is
   no longer needed. Words and names answer as in ADR 0020, and the answer says so. The graph
   takes part only on request, as decided after Phase 4.

Example: a function was added and saved a second ago. Until the syntax stage is finished,
`SymbolLookup` does not find it, but names the newer state. Then it does. Who calls the function?
"Not ready yet, the semantic stage is running." Who calls an older one is answered from the state
before the save, and the answer says so.

### Failure behaviour

| Situation | What a caller sees |
|---|---|
| rust-analyzer is missing, fails or takes too long | Names and search work. Calls are answered from the last good revision, and the answer names the newer one and the reason. Without a good one, the question fails with the reason. |
| The syntax stage fails | The same for all questions. The other two stages of this revision wait. |
| The parser cannot read one file | The stage is finished without it, and the coverage names the file |
| The model fails while indexing | The vector stage fails. Vectors made so far stay, and the next run goes on from there. |
| The program is killed while accepting a change set | It is stored completely or not at all. The caller sends it again. |
| The program is killed during a run | Answers stay as they were. The run begins again at the next start, or when another program takes over. |
| Writing fails, for example on a full disk | The transaction is undone, and earlier results still answer. A change set gets an error, a stage counts as failed. |
| A file content is missing or has another hash | An error that names the file, never an empty text |
| CIE was updated and a number was raised | "Not ready yet" for workspaces until they are indexed, "must be indexed again" for Git revisions |

## Consequences

Expected after a save in CIE itself. These are sums of measured steps, not measured as a whole:

| Ready | After |
|---|---|
| Names, structure, word search | About 1 s, plus the pause of section 8 |
| Search by meaning | 0.1 to 0.3 s more for each changed piece of code |
| Calls and impact | 40 to 55 s, on half of the laptop's processors |

- Calls stay behind the code by the time that rust-analyzer needs. Answers say so.
- Computing everything costs more as projects grow. If it becomes too slow, a rule that skips
  more can be added without changing stored data.
- Git revisions wait for rust-analyzer as long as workspaces keep it busy.
- If a rule changes but its number does not, wrong results stay in use. The test of section 4
  finds this only for what its projects contain.
- In a simulation, the main rules of sections 5 to 9 kept both promises over 11,307 random
  series of edits, saves, undos, crashes, failures, downloads and questions. Nine of them were
  taken out one at a time, and each time an error showed. Some rules were added or changed
  afterwards, among them one revision for the same state in several workspaces, and were not
  part of it. It is a model and does not replace the tests of the [Phase 5
  plan](../phases/phase-5-plan.md).

## Notes from building it

Decided while step 4 was built, where the text above left room or could not be followed:

- **Comparing inputs.** Those of the answering revision of a workspace are compared at start, after
  a forced run, with each *save*, and after a semantic run of another revision. Not with unsaved
  typing, because each comparison starts the tools of Rust to ask for their versions. Those of a
  Git revision are compared only when someone asks for it again.
- **Saving without a pause.** If saves come faster than names can follow, rust-analyzer would
  never start. After about 5 s it takes the newest saved state that has names.
- **A crash inside CIE** (a Rust panic) that does not end the program counts as a failed stage at
  once, not only after the second time.
- **Waiting to store a result.** A run tries for up to 5 minutes while others write. A change set
  still fails after 5 s and is sent again.
- **Attempts** are kept for a revision and a stage. The model of the vector stage is part of the
  input. Going back to a state clears its failures, because that is a change. At start, attempts
  of states that no workspace stands at any more are removed.
- **An unsaved state may answer for calls.** After an undo it can be a state that was analysed
  before. It is then the newest one with all stages, so section 9 chooses it.

## Not decided here

- Watching a folder. In Phase 5 a caller reports changes or asks CIE to read the folder.
- Symbolic links and Git submodules, which the Phase 2 report left open. As today, they are left
  out without a note.
- A language server that keeps running. It could bring calls sooner after a save.
- Where a module is located. Today it is its `mod` line or its own file, whichever path comes
  first. Always taking its own file would add the text outside items of those files to the
  search, and needs a measurement of its own.
