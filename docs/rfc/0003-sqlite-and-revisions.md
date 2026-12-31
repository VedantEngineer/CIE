# RFC 0003: SQLite instead of PostgreSQL, and facts that belong to revisions

- Status: Proposed, waiting for approval
- Date: 2026-12-31
- Amends: RFC 0001 (§2.2, §2.3, §3, §4, §7, §8, §9, §10), ADR 0001, 0003, 0006, 0008, 0011 and
  0020, `docs/architecture.md`

## Problem

1. **CIE should be light.** PostgreSQL is a server that must be installed and started. With
   only CIE itself indexed it takes 92 MB of memory, and Docker around it 530 MB more. On
   2026-12-30 the project owner decided to replace it with SQLite, a database that runs inside
   the program and keeps its data in a file. "PostgreSQL plus a replaceable vector backend" is
   a frozen decision, so this needs an RFC. PostgreSQL has not reached a limit; the reason is
   weight.
2. **Phase 5 does not fit RFC 0001.** Phase 5 keeps the index up to date while code changes,
   and makes two promises: indexing a change gives exactly what indexing the whole project from
   nothing would give, and no answer mixes versions of the code. But RFC 0001 describes
   versions as one line, which two workspaces and a Git branch are not. It makes search wait
   most of a minute for calls, which search does not need. And it has no place for a rename,
   which connects two versions.

Phase 5 needs new tables in any case. Changing the database now means writing the storage code
once instead of twice.

## What approval covers

A **revision** is one fixed state of all files. **Facts** are entities, relationships and their
evidence. A **workspace** is the state of the files in an editor, saved or not.

| # | Change | What it means in practice |
|---|---|---|
| 1 | SQLite replaces PostgreSQL | No server and no Docker. Words and vectors, which are lost today when the program ends, are kept too, so no separate vector database is needed for now. |
| 2 | One database file for each project, with the file contents inside | Each customer's data is in files of its own. This replaces `tenant_id` in every key, the planned row-level security and the separate folder for contents. **All programs that use one project must run on the same computer, with the file on a local disk.** |
| 3 | The PostgreSQL code, migrations 0001 to 0009 and `local-blob-store`, the part that keeps file contents, are deleted | Only when SQLite passes the same checks and gives the same results, apart from three intended corrections (section 3). If something became slower, the owner decides first. Nothing is converted: every project is indexed again. |
| 4 | All facts are computed again for each revision, and only new ones are stored | Changes principle 7 of the architecture, "Unchanged content is never re-processed", and RFC 0001 §7.4. For CIE this usually takes 0.3 s for each change. The slow steps, rust-analyzer (which finds calls) and the embedding model (for search by meaning), still run only when something they depend on has changed. |
| 5 | A revision lists all its files and facts, and the same state is one revision everywhere | Two workspaces with the same files share one index. The field `valid` leaves entities and relationships. A workspace is no longer read as a layer over its base commit. |
| 6 | No question waits | The newest revision that has what the question needs answers, and the answer says so. If there is none yet, the question fails and says why. **After a save, answers about calls describe the code before the save until rust-analyzer is done, 40 to 55 s for CIE.** The level `index_ready` now means that everything is finished, not only words. |
| 7 | `SUPERSEDES` connects two revisions | Renames are part of the answer to "what changed between A and B". Questions about impact no longer follow them. |
| 8 | `deployment.Environment` becomes a kind of entity in the core | Deployments can be recorded now and not only in Phase 7. |
| 9 | CIE deletes old states of a workspace by itself | New: unsaved typing goes at the next cleaning, at start or once a day. As decided before: saved states go after 7 days. They go earlier if the workspace is closed. Reports of what changed (events) go after 7 days too. Git revisions stay until someone asks to remove them. |
| 10 | The test package `cie-graph-integration` may use adapters, which are replaceable parts such as the database | An exception from the dependency rules, for tests only |
| 11 | Row-level security, the job queue with `SKIP LOCKED` and encrypted connections to PostgreSQL leave Phase 6 | The exit criterion "no deployment without TLS to PostgreSQL" falls away. The tests that one customer cannot reach another's data stay. |
| 12 | The interfaces of the storage change (RFC 0001 §9) | `VectorStore` only stores and deletes, and a new `VectorSearch` searches. `BlobStore` only reads. `ChunkStore`, `Snapshot` and `SyncStore` are new. Programs that use CIE do not see this. |

The table holds every point that needs the owner's yes under section 6 of `AGENTS.md`. A row
that is not wanted can be refused by its number. Rows 1 to 5, 10 and 12 carry the whole plan.
Rows 6 to 9 concern single steps of it, and row 11 follows from row 1. Details stand in
[ADR 0021](../decisions/0021-incremental-indexing.md) (indexing),
[ADR 0022](../decisions/0022-storage-in-sqlite.md) (storage),
[ADR 0023](../decisions/0023-changes-between-revisions.md) (renames, deployments) and the
[plan](../phases/phase-5-plan.md) (order of work, tests).

## 1. The database

- SQLite is compiled into CIE and used through `sqlx`, as PostgreSQL is today. The present
  package brings SQLite 3.54.1, the version tried here. `Cargo.lock` fixes it, and a test fails
  if CIE runs with another one. A newer version comes with an update of the package, after its
  list of corrections was read and all tests passed. Security corrections come at once.
- All SQL moves into one adapter, `adapters/sqlite-store`. Today 64 statements stand in six
  files of `cie-graph` and `cie-indexing`, and `cie-retrieval` names the PostgreSQL types.
  Afterwards the other crates know interfaces only, so another database would mean one other
  adapter.
- Words and vectors go into the same file, the permanent store that ADR 0020 requires before
  production use. Storing and searching vectors stay behind interfaces, but a separate vector
  database such as Qdrant needs a decision of its own first (ADR 0022).

### Several programs at the same time

| Work | How many programs |
|---|---|
| Asking questions | Any number, also while another program writes |
| Handing in changes | Any number, one after the other. Each change is short, except the first one of a large project. The others wait up to 5 s, then they get an error. |
| Indexing and cleaning up | One at a time. When it ends, even by a crash, another can take over. |

A question sees one state of the file from start to end, whatever is written meanwhile. So
`cie-api` and `cie-worker` can stay two programs, as principle 6 of the architecture plans. In
Phase 5 all of this is a library, and only tests use it from several programs.

### Measured

The facts of CIE itself (193 files, 2,359 entities, 10,480 relationships), on the owner's
laptop, at the lowest priority on at most half of the processors:

| | PostgreSQL 16, today's tables | SQLite, new tables | DuckDB 2.0.1, new tables |
|---|---|---|---|
| Storing one version | 5.2 s | 0.1 s | 0.2 s |
| Size of one version (not the same data, see below) | 45 MB | 1.5 MB | 2 MB |
| Who calls a function, over three steps, median / slowest of 20 | 15 / 20 ms | 0.1 / 1 ms | 17 / 25 ms |
| The same with 300 more versions of three large files | not measured | 0.1 / 0.6 ms | 17 / 22 ms |
| Size with these versions | not measured | 28 MB | 7 MB |
| One save of a large file, safely on disk | not measured | 16 ms (slowest 161 ms) | 7 ms |
| Comparing a question with 50,000 vectors | needs an extension | 0.18 s | 0.10 s |
| Other programs while one writes | read and write | read; writers take turns | none |
| Memory | 92 MB, and 530 MB for Docker | below 80 MB | 78 MB |
| Compiling it | nothing to compile | 1.5 minutes, with `sqlx` and `tokio` | 16 minutes |

- Part of the gain comes from the new tables: in PostgreSQL they took 0.4 s and 11 MB.
- The new tables of the trial held entities, relationships and evidence only. For CIE, file
  contents add 1.3 MB and vectors about 1.9 MB. Words and chunks are not measured yet. So the
  real file will be several times larger than 1.5 MB. The 45 MB of PostgreSQL hold chunks, but
  no contents, words or vectors either.
- The memory was taken with one connection. A program has up to five for a project. Their caches
  get at most 64 MB, and those of all open projects 256 MB. That CIE stays light in this use is a
  goal, and Phase 5 measures it.
- A writing SQLite program was stopped by force 13 times during 117 complete replacements,
  while three others asked 4,565 questions. No answer was wrong and no data was half written.
- The SQLite numbers were taken from Python. From Rust only single points were tried, such as
  reading while another connection writes. The finished storage is measured again in Phase 5.
- Not known: a power cut, projects much larger than CIE and the time to find similar names were
  not tested.

### Price

- **Larger files than with DuckDB** when many versions are kept. Cleaning up does not make the
  file smaller, but SQLite uses the free space again. A command on request makes it smaller.
- **More work in our own code.** CIE compares words and vectors itself, as today, and now also
  similar names, which PostgreSQL does today. The time for vectors grows with their number.
- **One computer and a local disk for each project.** On a network drive the file can be
  damaged. CIE refuses such a drive on Windows and Linux. It also refuses a kind of drive it does
  not know, until the owner allows it with a warning that the data is then not safe. The
  architecture planned several copies of the database for heavy load; this is given up. If it
  is ever needed, it takes an adapter for a database server.
- **No wall between database and program.** A serious fault in SQLite would end CIE itself.

### Privacy

- SQLite has no network code. It refuses to load extensions, which are foreign program parts,
  until a program switches that on. CIE uses the `sqlx` feature `sqlite-bundled`, which has no
  function for this, unlike `sqlite`. In a trial, loading one was refused.
- Names, contents and questions reach the database as values, never as part of a statement.
- The file holds the source code of the project and is not encrypted, like the stored contents
  today. The file and every copy need the same protection as the source itself.

### Alternatives

- **DuckDB** was the owner's first choice. Its saves are faster, and its files stay smaller
  when many versions are kept. A review then found reported faults that concern the way CIE
  would use version 2.0.1. A short trial could not provoke them.
  - On Windows, live data can be cut off when the file is shortened while another connection
    reads ([29206](https://github.com/duckdb/duckdb/issues/29206), corrected after 2.0.1).
  - A write that runs out of memory closes the whole database
    ([30154](https://github.com/duckdb/duckdb/issues/30154), open).
  - A stop at the wrong moment can leave a file that never opens again
    ([27837](https://github.com/duckdb/duckdb/issues/27837)).
  - Only [one program at a time](https://duckdb.org/docs/2.0/connect/concurrency) can use a
    file. It also always contains an HTTP client, a part that can send data over the network,
    which ADR 0020 keeps out of CIE.
- **PostgreSQL without Docker** is the smallest change and saves 530 MB. A server would still
  have to be installed, started and updated.

## 2. One file for each project

RFC 0001 §8 puts `tenant_id`, the customer, first in every key, and the architecture adds
PostgreSQL's row-level security, which hides the rows of other customers. Files take the place
of both:

- Each project has its file, `<data folder>/<tenant>/<project>.db`. The `TenantScope` that
  every storage function requires chooses it. The file states its tenant and project, and
  opening it under another scope fails.
- A forgotten filter cannot show another customer's data, because that data is in another file.
- This guards against mistakes. It does not decide who may ask. In Phase 5 CIE is a library:
  the program that uses it makes the `TenantScope` and is trusted, and the operating system
  decides who can read the files. In Phase 6 the scope comes only from the checked login of the
  caller, never from the request (RFC 0001 §8), and tests ask for another customer's valid
  scope.
- File contents move into this file, so a change is stored completely or not at all. Today a
  crash can leave half a file that counts as complete from then on. The interface `BlobStore`
  stays for reading, so object storage remains possible for a hosted version.

## 3. Removing PostgreSQL

It is removed in a commit of its own, when these conditions hold. The plan has the full list.

1. Every rule that the existing tests check is also checked on SQLite. Two checks go, because
   what they check no longer exists: stored differences between file lists, and evidence that
   supports no relationship. Others change with the new rules and are listed in the
   plan, section 5.
2. The accuracy and search results of Phases 2 to 4 are the same, apart from three corrections:
   - Imports are connected across files and to external packages, which Phase 2 left open.
   - The stored signature of a function is its whole header. Today it is the first line only,
     so in 141 of CIE's 731 functions a changed parameter could go unnoticed.
   - Every revision has one `Repository` entity. RFC 0001 defines it, but nothing produces it
     yet.
3. The times of storing, following relationships and searching are compared with PostgreSQL. If
   something became slower, the owner decides first.

The version of the graph's meaning becomes 4, so every project is indexed again (ADR 0019). The
old code stays in the Git history, and tests no longer need Docker.

**Exception for the tests.** Only the two programs `cie-api` and `cie-worker` may choose
adapters and connect them. Once all storage is an adapter, tests of the whole chain need one
too. `cie-graph-integration`, which holds only tests and an example, therefore gets the same
right. The ingestion tests and the benchmark of the embedding model move there. No other crate
may depend on it, so nothing changes for the code of the product.

## 4. Changes to RFC 0001

### 4.1 A revision lists its files and facts (§2.2, §2.3, §7.2, §7.4, §9.1, §10)

Entities and relationships have a range `valid`, from one version to another. It has never held
information: every range starts at 0 and has no end. New rule: what one step of indexing found
in one file is a **fact set**. A revision lists the sets that belong to it, and equal sets are
stored once.

- `valid` leaves `Entity` and `Relationship`, and `RevisionRange` leaves `cie-core`.
- A workspace no longer reads its own changes first and its base commit second (§7.2). When it
  is opened, its base answers until it has results of its own.
- §7.4 computes relationships between files again only for an "affected set". In 40 commits of
  CIE, facts changed 45 times in files that nobody had edited. In the commits looked at
  closely, that rule would have missed them. Now everything is computed again. Without the two
  slow steps of row 4 this took 0.3 s for a commit, and 0.7 s at most.
- The price: every save writes the complete lists. For 10,000 files a trial took about 0.2 s
  and 0.5 MB. A hundred saves a day, kept for 7 days, would be 350 MB.

### 4.2 Stages, and which revision answers (§7.2, §7.3)

§7.3 has one line of levels: `syntax_ready`, `semantic_ready`, `index_ready`. Now three stages
are recorded on their own: **syntax**, **semantic** (the results of rust-analyzer) and
**vectors** (for search by meaning; without a model there is nothing to do). The level names
the last stage up to which all are finished.

| Question | Needs |
|---|---|
| Names, paths, structure, imports, dependencies, documents, words | syntax |
| Calls, impact, and all else that comes from rust-analyzer | syntax and semantic |
| `ContextForTask` | syntax; vectors if a model is active and asked for; semantic if the graph is asked for |
| `ChangesBetween` | syntax; relationships of the semantic stage only if both revisions have them |

- As before, a name such as `workspace:editor` becomes one revision at the start of a question.
  New is which one: the newest revision that has all the stages the question needs.
- The answer names this revision, its age and its finished stages. If there is a newer one, it
  says so, and whether the missing stage is waiting, running, failed or not planned. It also
  says if a result is outdated, for example because Rust was updated and rust-analyzer has not
  run again yet.
- If only a newer revision has the function whose callers are asked for, the question fails
  with "not ready yet". CIE never answers that nobody calls a function which it has not
  analysed.

### 4.3 Renames (§4, §10)

§10 demands that both ends of a relationship exist in the revision. After a rename the old
entity no longer does. `SUPERSEDES` therefore leads from an entity of the newer revision to one
of the older, and belongs to the comparison of the two.

- It is found by comparing functions, not by Git's rename detection as §4 says. It stays a
  guess (`Inferred`), given only when guesses are asked for. Otherwise a rename shows as
  "removed" and "added".
- Questions about impact and history can no longer follow it, as ADR 0001 allowed. They ask for
  the changes between two revisions.

### 4.4 Deployments (§3, §4)

§4 leaves the target of `DEPLOYED_IN` to an extension, and none exists before Phase 7. The core
now brings the kind `deployment.Environment`, named `<environment>/<service>`. The source is
the `Repository`, or a `Package` if the deployment record names one. The record is the
evidence. As before, the relationship is given only on request.

### 4.5 What is kept (§7.1)

Always kept are what a workspace needs to answer, its newest saved state, its base commit,
commits that a deployment record names, and the records themselves. For other states see row 9;
the 7 days are a setting. Closing a workspace releases all its states. Facts, vectors and
contents go when no kept revision uses them. This is looked up each time. ADR 0003 wanted
counters, but a wrong counter could delete facts in use.

## Not changed

How the identifiers of RFC 0001 §5 are derived, evidence grades, relationship kinds, query
types, the embedding contract, the privacy rules, and the direction of dependencies apart from
row 10. The identifier of a revision (ADR 0006) no longer contains the reference. It now also
covers the labels of files and the list of skipped files. Revisions therefore get new
identifiers once, and so does evidence, whose identifier contains the revision and the version
of its producer.

## Consequences

- **`AGENTS.md`** still names PostgreSQL in its rules, defaults and work orders. It is the
  owner's file and is not changed. This RFC applies where they differ.
- **`docs/architecture.md`** (principle 7, storage, versions, protection between customers,
  scaling, the frozen decision) and the **README** are adapted together with the code.
- **Phase 6** decides how jobs are queued. A short write in the project file can take the place
  of `SKIP LOCKED`.
- **Copies.** Deployment records come from outside and cannot be computed again, so they need
  copies. One statement makes a copy while CIE runs. A copy made by hand at that time can lack
  the newest changes.
- **Rust.** `Cargo.toml` says 1.85, but the present `sqlx` already needs 1.94. The entry is
  corrected.
