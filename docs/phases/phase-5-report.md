# Phase 5 report: incremental indexing and SQLite

- Status: **Waiting for the decision of the project owner**
- Date: 2027-01-01
- Plan: [Phase 5 plan](phase-5-plan.md)
- Decision records: [RFC 0003](../rfc/0003-sqlite-and-revisions.md), ADR
  [0021](../decisions/0021-incremental-indexing.md),
  [0022](../decisions/0022-storage-in-sqlite.md),
  [0023](../decisions/0023-changes-between-revisions.md),
  [0024](../decisions/0024-reuse-completeness-and-authority.md)

This report gives numbers and no verdict on times and sizes. The owner sets limits for them only
after this first measurement.

## Built

- One SQLite file for each project holds everything. PostgreSQL and Docker are gone.
- Changes from an editor, saved or not, are taken over one by one. Only what changed is stored.
- Names, vectors and calls are finished one after another in the background. Meanwhile the last
  finished version answers, and says what is missing.
- Comparing two versions, guessed renames, events, deployment records, copies, restoring and
  cleaning up.

## Gate B

Gate B asks that every answer comes from one revision, and that an index built from changes
equals an index built from nothing. Tests 1 to 6, 8, 9 and 14 must pass on Windows and Linux.

| Test | Windows, the laptop | Linux, GitHub |
|---|---|---|
| All tests in their normal size | 284 passed, 0 failed | Passed (run 36, commit `01cbed8`) |
| 1, long: random series with a stand-in for rust-analyzer | Seeds 1 to 2,000 with 50 changes each: all passed | Not run, the plan asks for it once |
| 2, long: four small packages, real rust-analyzer, three platforms | 38 of 38 comparisons equal | Not run |
| 2, long: 41 states of CIE (40 commits and the one before), forwards and backwards | 82 of 82 comparisons equal | Not run |

**Mistakes found on the way:**

- Tests 2 and 4 were missing until step 8, although the plan puts them into step 2.
- The first long run of test 1 failed in some series. The cause was two mistakes in the test: after
  a crash it asked for one workspace twice, and it gave one commit a name that was taken. After
  the correction all 2,000 series were played again from the first. CIE was not changed for this.
- In a normal run, test 2 looks at one platform for three of its four packages.

## How it was measured

- Laptop with an AMD Ryzen 7 7435HS and Windows 11. CIE had **half of the processor at the lowest
  priority**, so it can be faster without these limits.
- Optimised build, commit `01cbed8`. Each measurement ran once.
- "CIE" is the state `e6d3a48`, unless another is named. The embedding model took part in "The
  last 40 commits" and in "Search quality". All others used the test stub, which costs almost
  nothing.
- Every time after a change includes the pause of 300 ms in which CIE waits for more typing.
- All numbers are in [`tests/benchmark/results/phase-5`](../../tests/benchmark/results/phase-5),
  except the traversal test and the trials, which are only in this report.

## After a save

**The last 40 commits of CIE, each played as one save,** with the real rust-analyzer and the
embedding model. A commit is much larger than a usual save.

| Ready | Median | 95 of 100 within | Slowest | Expected in ADR 0021 |
|---|---|---|---|---|
| Change accepted | 11 ms | 31 ms | 34 ms | |
| Names, structure, word search | 0.7 s | 1.5 s | 1.6 s | About 1.3 s |
| Search by meaning | 9.3 s | 44 s | 63 s | 0.1 to 0.3 s for each new text |
| Calls and impact, 36 commits | 38 s | 78 s | 88 s | 40 to 55 s |
| Calls taken over without rust-analyzer, 4 commits | 0.8 s | | 0.8 s | |

- Of the time for calls, rust-analyzer needs nearly all: 36 s in the median. CIE itself adds 2 s,
  at most 3.5 s, including the pause.
- The first index took 3.2 s for names, 74 s for calls and 279 s for 2,188 texts with the model.
- The 40 commits brought 985 new fact sets and 2,547 new texts. Everything else was there already.

**Small edits in CIE, not saved.** Time until names are right, median of 15:

| Pause | The same program | Another program hands in the change |
|---|---|---|
| 0 ms | 0.29 s | |
| 100 ms | 0.38 s | |
| **300 ms, the setting** | **0.59 s** | **0.70 s**, if CIE looks every 250 ms, the setting |
| 1,000 ms | 1.27 s | |

Looking every 50 ms gives 0.62 s, and every 1,000 ms gives 1.47 s.

## Larger projects

| | CIE | `tokio` 1.55.0 | Made-up project |
|---|---|---|---|
| Files | 246 | 591, with 156,000 lines of Rust | 10,102 |
| Indexer for calls | rust-analyzer | rust-analyzer | Stand-in, so every call is a guess |
| First index: names | 3.2 s | 16 s | Not measured alone |
| First index: all stages | 279 s, with the model | 33 s, without the model | 202 s, without the model |
| Change accepted, median | 11 ms | 19 ms | 155 ms |
| Names after a small change, median | 0.6 s | 1.1 s | 5.2 s, slowest 10 s |
| Calls after a save | 38 s, median of commits | 20 to 27 s, 3 saves | 60 s, slowest 76 s |
| Comparing two versions, median | 0.4 s | 0.06 s | 5.5 s, slowest 10 s |
| Size after the first index | 13 MB | 47 MB | 131 MB |

- The first index of CIE was of its oldest state, `daab577`.
- CIE was compared after 1,000 changes, `tokio` after 13 and the made-up project after 310.
- With 300 stored versions, a change to the made-up project was accepted as fast as with few
  (164 ms).
- Storing a first index takes about 8 ms for each file, because each file is stored in a
  transaction of its own.
- The comparison of the made-up project took longer than the 2 s that are its default limit. It
  was measured with a higher limit.

**One slow place was found.** For each guessed call, CIE goes through all functions of the project
(`candidates` in `crates/cie-semantic/src/resolve.rs`). So this time grows much faster than the
project. In a trial with an index by name, all stages after a save took 3.3 s and not 5.5 s with
4,000 files. On `tokio` the difference was smaller than the changes from run to run. The trial was
taken back, because step 8 only measures.

## Size of the file

| | First index | After | Cleaned and shrunk |
|---|---|---|---|
| 40 commits of CIE, with the model | 13.3 MB | 43.4 MB | 17.9 MB |
| 1,000 small changes in CIE | 17.6 MB | 57.9 MB | 18.0 MB |
| 310 versions of 10,000 files | 131 MB | 175 MB | 127 MB |

- Cleaning alone does not make the file smaller. The space is used again, and shrinking is a
  separate step, which took 0.2 to 1.7 s.
- Cleaning took 5.4 s, 5.7 s and 8.4 s, in short transactions. The preview took 0.1 to 0.5 s.
- PostgreSQL needed 45 MB for one version of CIE.
- 1,000 changes did not slow down accepting: 10.0 ms in the first quarter, 10.3 ms in the last.

## Questions

Median / 95 of 100 within, in milliseconds:

| Question | CIE, at rest | CIE, while another program writes and cleans | `tokio` | 10,000 files |
|---|---|---|---|---|
| Name | 0.6 / 1.0 | 0.9 / 1.9 | 1.1 / 1.7 | 3.4 / 4.4 |
| Similar name | 27 / 29 | 30 / 39 | 67 / 88 | 375 / 379 |
| Path | 2.0 / 2.6 | 2.9 / 4.6 | 5.1 / 6.8 | 67 / 74 |
| Search by words | 16 / 18 | 18 / 22 | 33 / 40 | 101 / 104 |
| Search by vectors | 12 / 15 | 17 / 26 | 52 / 85 | 369 / 386 |
| Callers of the most called function | 22 / 25 | 26 / 32 | 58 / 84 | 6.0 / 6.5 |
| Surroundings of the most called function | 81 / 89 | 90 / 108 | 303 / 355 | 22 / 24 |

- While questions were asked all the time, a change was accepted in 11 ms in the median. The
  slowest waited 1.1 s. After 5 s a writer would give up.
- The made-up project has 50,000 texts. Each question by vectors reads them all. It has no function
  with many callers.

**Traversal,** the test of Phase 3 with 20,000 functions and 100,000 calls. Unoptimised build, as
then. Median / 95 of 100 within:

| Depth | PostgreSQL, Phase 3 | SQLite |
|---|---|---|
| 1 | 14 / 16 ms | 3.6 / 5.0 ms |
| 2 | 40 / 45 ms | 15 / 17 ms |
| 3 | 188 / 233 ms | 79 / 83 ms |
| 4 | 192 / 203 ms | 88 / 93 ms |

## Memory

| CIE itself, without rust-analyzer | At the end | Highest |
|---|---|---|
| Typing in CIE | 135 MB | 323 MB |
| 40 commits, with the model | 218 MB | 671 MB |
| `tokio` | 108 MB | 839 MB |
| 10,000 files | 161 MB | 1,745 MB |
| Five projects open in one program, all asked at once for 20 s | 192 MB | 688 MB, while indexing `tokio` |

- rust-analyzer comes on top. It runs once for each of three platforms: together up to **7.1 GB**
  for CIE, 1.9 GB for `tokio` and 1.5 GB for walkdir. This was looked at every 3 seconds.
- The five projects were CIE, `tokio`, `syn`, `regex-automata` and `hashbrown`. The slowest kind of
  question then took 1.1 s in the median, the surroundings of a function in `tokio`.

## Search quality

Measured again with the same model on the same versions of walkdir, smallvec and CIE (`5ca4f49`).

**Without the graph, every number is the same as in the [Phase 4 report](phase-4-report.md),** for
all 309 questions. The default, the model alone, still finds 64% of what is relevant in the first
10 results of the labelled tasks.

With the graph, which is off by default, the results changed a little. Share found in the first 10
results, Phase 4 and now:

| Questions | Words, graph | All sources |
|---|---|---|
| walkdir, labelled tasks | 0.220, 0.211 | 0.507, 0.478 |
| walkdir, documentation | 0.235, 0.235 | 0.647, 0.647 |
| smallvec, documentation | 0.438, 0.422 | 0.594, 0.578 |
| CIE, documentation | 0.407, 0.401 | 0.731, 0.725 |

The plan expected this from the imports that CIE now finds across files. That they are the only
cause was checked in step 3 with the test stub, not again with the model.

Accuracy on walkdir is as in Phase 3. Its tests are among the 284.

## Renames

Renames are marked as experimental and are no part of Gate B.

- **q10 and q11,** the two questions about renames: R@5 and R@10 are 1.00. They had no value before.
- **Checked by hand:** CIE found 438 renames in its own history and in 21 pairs of package versions
  on the laptop. All 59 from CIE and 80 drawn at random from the packages were looked at.
  **All 139 are right.**
- For most of them the two names and the step that found them were enough to judge. Six doubtful
  ones were checked in the code.
- Only one version of `tokio` is on the laptop, so it gave none. More than half of the packages' renames
  come from `hashbrown`, many of them headings of its list of changes.
- How many renames CIE **misses** was not counted.

## Limits of these numbers

- **Windows** is tested by hand on one laptop, Linux by GitHub for each push. The long runs were on
  Windows only, and no times were measured on Linux.
- **Equal is not the same as right.** Test 2 shows that following changes gives what a new index
  gives. Whether calls are right was measured on walkdir only, not on `tokio` or CIE.
- **Ten thousand files** were measured with very small files and without rust-analyzer. A real
  project of this size will need more time and memory.
- **The model with a large project** was not measured. CIE needed about 0.13 s for each text.
- **Similar names:** a few characters, such as ½, ² and combining marks of Hindi, count differently
  than in PostgreSQL. "Search quality is the same" holds for the benchmarks, not for every name.
- **Indexes from earlier builds of this branch:** the check can call sets from step 2 or 3 damaged
  although they are not. Deleting the data folder helps. `main` never had such files.
- Tests that differ from the plan are listed in the [plan](phase-5-plan.md#for-the-phase-5-report).

## For the owner to decide

1. Does Gate B pass?
2. Do renames lose the mark "experimental"?
3. Which limits should times, sizes and memory have from now on?
4. Should the slow place be corrected before or after the merge?
5. May `phase-5-sqlite` be merged into `main`?
