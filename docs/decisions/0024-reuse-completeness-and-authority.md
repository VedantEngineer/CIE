# ADR 0024: When a result may be used again, and who may prove

- Status: Proposed (2026-12-31). Step 4 of the [Phase 5 plan](../phases/phase-5-plan.md) does not
  start before the owner has approved this document.
- Date: 2026-12-31
- Needs: [ADR 0021](0021-incremental-indexing.md), [ADR 0022](0022-storage-in-sqlite.md)
- Would amend: ADR 0021 (sections 2, 4 and 5), 0015 (registered producers), 0022 (tables)

## Context

From step 4 on, results are used again while code changes, programs restart and tools are
updated. The owner asked for four contracts to be exact before that: the inputs of a stage, what a
result is built on, incomplete results, and who may prove a fact.

ADR 0021 describes all four. For this document, its text was compared with the code of step 3,
and doubtful places were tried out with temporary tests. "Tried" below means that the fault was
seen, "read" that it follows from the code.

| # | Fault | How known | What could go wrong |
|---|---|---|---|
| 1 | A result that must not be used again is still used for its own revision | Tried, for a changed input and for the mark itself | Calls found while a download was under way, or from a file cut short by the time limit, count as final |
| 2 | Withdrawn trust has no effect on stored results | Tried | `Verified` answers from a producer that is no longer trusted |
| 3 | A broken `Cargo.toml` and a document that is no valid text are not named as gaps | Tried | "Complete", although dependencies or documents are missing |
| 4 | An answer about callers looks only at files without any index. A Rust file that was read in part is not mentioned. | Read | The same for calls |
| 5 | The format number of the sets is no input of a stage | Tried | After an update, results in the old format still answer, and the check of the file calls healthy sets damaged |
| 6 | The resolver reads `CONTAINS` and `DEPENDS_ON`, but the hash of what it is built on covers only entities | Read | Calls resolved with other packages or modules count as fitting. Today only a time limit can cause this. |
| 7 | The version of rust-analyzer is asked once, when the program starts | Read | A program that runs for days signs with an old version |

What was tried and holds: a producer that is not registered cannot give `Verified`, a registered
one cannot give it with a method that only guesses, and a changed document neither starts
rust-analyzer nor makes calls useless.

## Decision

### 1. The exact inputs of each stage

A stage may be skipped only if all fields below are equal. The list is complete: what is not here
is not an input, and a new field raises a number.

| Stage | Numbers and limits (a result with others answers nothing) | All else (a result with others is outdated) |
|---|---|---|
| Syntax | Format of the sets (**new**), graph's meaning, parser, manifest reader, document reader, chunker, word splitter, four limits for reading a file | Identifier of the revision. It covers the repository and every file with path, content, kind and labels. |
| Semantic | Format of the sets (**new**), graph's meaning, parser, manifest reader, resolver, the same four limits, permissions (**new**, section 4) | Path and content of each Rust and Cargo file, and of each other file whose name appears in one; name and version of rust-analyzer; platforms; limits of the process; version of Rust; whether the sources of the standard library are there; Cargo's settings of the user; for each package of a `Cargo.lock` from outside, whether it is downloaded; number of forced runs (planned in ADR 0021) |
| Vectors | Word splitter | The hash of each text, and the identity of the model |

- **Asked each time.** All fields from the computer are read before and after each run, also the
  version of rust-analyzer.
- **Missing is a value, unknown is not.** "Rust is not installed" is a value like any other. If a
  field cannot be found out, because a program fails or takes too long, the result may be
  published but is not final (section 3).
- **Format of the sets.** Each set stores the number of its format. The check of the file compares
  hashes only for the present format and reports the others as "older format", not as damage.
- **Still not seen:** environment variables, the linker, a changed file inside a downloaded
  package, and files outside the project that code names by an absolute path. A forced run is the
  answer to these, as ADR 0021 says.

### 2. What a result is built on

The input says what a stage reads from the files and the computer. *Built on* says which part of
the **syntax result** it reads. Both must be equal before a result is used.

| Stage | Built on |
|---|---|
| Semantic | All entities except document sections and the repository, with all their fields. All `CONTAINS` and `DEPENDS_ON` relationships by kind and both ends (**new**). |
| Vectors | The hashes of all texts |

The rule for later: if the resolver starts to read another part of the syntax result, that part
joins this hash in the same commit. To make this hard to forget, the resolver gets only a type that
holds exactly these parts and the parsed files, and the hash is made from the same type.

What a change does to calls and vectors that are already there:

| Change | Calls | Vectors |
|---|---|---|
| A document that no code names | Stay | Only new texts |
| A document that code names, such as with `include_str!` | rust-analyzer runs | Only new texts |
| A comment in a Rust file | rust-analyzer runs, because places move | Only new texts |
| The number of the document reader | Stay, if the hash is the same | Only new texts |
| The number of the parser or the manifest reader | rust-analyzer runs | Only new texts |
| The name of the repository | A new revision takes the calls over | Stay |

### 3. Incomplete results

Three questions are kept apart. One word such as "partial" must not answer two of them.

| Question | Values | Decides |
|---|---|---|
| Is something missing? | Complete, or a list of gaps | What the answer says |
| Would the same input give the same again? | Final, or not final | Whether the result may be used again |
| Does it describe the present state? | Up to date, or outdated | What the answer says, and whether a run is due |

**Gaps.** Each gap has a file and one of these reasons: no valid text, too large, nested too
deeply, the parser failed, manifest or lockfile unreadable, cut short by the time limit. This
holds for Rust files, `Cargo.toml`, `Cargo.lock` and documents. Files that the rules skip are no
gaps; the revision lists them. Pieces of text that the model did not read to their end are
reported as today.

**Not final** is a result if a file was cut short by the time limit, if an input changed during the
run or could not be found out, or if it was built on a result that is not final.

| | Final | Not final |
|---|---|---|
| Answers questions | Yes | Yes, and the answer says so |
| Another revision takes it over | Yes | Never |
| Makes its own stage count as done | Yes | **No** (changed) |
| May replace a final result with the same input and built on the same | - | No |

A stage whose result is not final is due again when the workspace moves to this revision, also by
an undo, at the next start, and on request. Each of these gives one new run, not a series. So a
file that always takes too long cannot keep the computer busy.

**Failed** runs publish nothing, as in ADR 0021. If rust-analyzer fails for one platform, the
whole stage fails. Calls for two of three platforms would look like a complete answer.

**What an answer says.** Every answer names the gaps of all stages it used, with files and reasons.
If nothing is found and there are gaps, it says "not found, but these files were not fully read".
An answer about callers is complete only if all Rust files and manifests were read to their end
and indexed.

### 4. Who may prove

**Permission.** The program that starts `cie-sync` gives permissions. A producer cannot give one
to itself. A permission has four parts: name of the producer, stage, methods, highest grade.
Nothing else is allowed, so a producer without a permission is refused. Today it may still use the
usual grade of its method.

| Producer | Stage | Highest grade |
|---|---|---|
| CIE's parser | Syntax | `Structural` |
| CIE's manifest reader | Syntax | `Declared` |
| CIE's document linker | Syntax | `Declared` |
| CIE's guesses | Semantic | `Inferred` |
| rust-analyzer with CIE's resolver | Semantic | `Verified`, only with the method `SemanticIndex` |

- **Bound to the run.** `cie-sync` accepts evidence only from the component that it has just run,
  under the identity asked before this run, and from CIE's own producers of that stage. No
  component can sign with the name of another.
- **Permissions are a setting of the project,** like its limits. Only the program that runs the
  stages changes them. Each semantic result stores the hash of the permissions it was made with.
  If they change, it answers nothing until the stage has run again. So withdrawn trust works at
  once.
- **What can be checked later.** For each `Verified` relationship CIE can show the producer with the
  version of its tool, the revision and place in the code, the hash of the inputs, the time of the
  run and the permissions.
- **What this does not prove.** The version is what the tool reports. CIE does not check that the
  program on the computer is the real rust-analyzer. Whoever can write to the project file can
  also change facts in it, because it is not signed. `Verified` therefore means: found by the
  permitted tool, on a computer that its owner trusts.

## Tests

Each is written first and must fail with the code of step 3. They extend tests 3, 4, 6, 12 and 14 of
the plan.

| Fault | Test |
|---|---|
| 1 | An input changes during the run and then changes back: the next request runs the stage. The same for a file cut short. An undo to such a revision gives exactly one new run. |
| 2 | Permission withdrawn: the calls answer no more. Permission given back: the stage runs again. |
| 3, 4 | One project with every kind of gap: each is named with its reason, in answers about names, callers and search |
| 5 | Another format number: all stages run again, and the check finds no damage |
| 6 | Another `DEPENDS_ON` or `CONTAINS` with the same entities: the calls do not fit |
| 7 | Another version of the tool while the program runs: the stage runs again and signs with the new one |
| Inputs | Each field of section 1 is changed alone, and so are things that are no input |
| Permission | A component signs as another one, uses another stage, another method, or has no permission: refused |

## Consequences

- These corrections come first in step 4, each as a commit of its own, before any work on the
  editor.
- They need one migration with columns for the format of a set and the hash of the permissions.
- Indexes made before are computed again once.
- Files that always exceed the time limit cost one more run after each start.
- Answers mention gaps more often. They were there before, but nobody was told.

## Not decided here

- Signing the project file, or checking the program file of rust-analyzer. Both matter once CIE
  runs on a shared server (Phase 6).
