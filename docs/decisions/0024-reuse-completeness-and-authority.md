# ADR 0024: When a result may be used again, and who may prove

- Status: Accepted (2026-12-31), second version after the owner's review. Its corrections come
  first in step 4 of the [Phase 5 plan](../phases/phase-5-plan.md).
- Date: 2026-12-31
- Needs: [ADR 0021](0021-incremental-indexing.md), [ADR 0022](0022-storage-in-sqlite.md)
- Amends: RFC 0001 (`Evidence` and its identifier), ADR 0015 (registered producers), 0021
  (sections 2, 4 and 5) and 0022 (tables)

## Context

From step 4 on, results are used again while code changes, programs restart and tools are
updated. Before that, four contracts must be exact: the inputs of a stage, what a result is built
on, incomplete results, and who may prove a fact.

The text of ADR 0021 was compared with the code of step 3. "Tried" means that the fault was seen
in a temporary test, "read" that it follows from the code.

| # | Fault | How known | What could go wrong |
|---|---|---|---|
| 1 | A result that must not be used again is still used for its own revision | Tried | Calls from a file cut short by the time limit count as final |
| 2 | An input that changes during a run and changes back before its end is not noticed | Read | A result made under mixed conditions counts as final |
| 3 | Withdrawn trust has no effect on stored results | Tried | `Verified` answers from a producer that is no longer trusted |
| 4 | A broken `Cargo.toml` and a document that is no valid text are not named as gaps | Tried | "Complete", although dependencies or documents are missing |
| 5 | An answer about callers looks only at files without any index, not at files read in part | Read | The same for calls |
| 6 | The format number of the sets is no input of a stage | Tried | Results in the old format still answer, and the check of the file calls healthy sets damaged |
| 7 | The resolver reads `CONTAINS` and `DEPENDS_ON`, but what it is built on covers only entities | Read | Calls resolved with other packages or modules count as fitting. Today only a time limit can cause this. |
| 8 | The version of rust-analyzer is asked once, at the start of the program, and only its short form is kept | Read | A program that runs for days signs with an old version. Two nightly builds of one version look the same. |
| 9 | Merging and normalising facts, and preparing vectors, belong to no number | Read | Old results stay after such code has changed |

What was tried and holds: a producer that is not registered cannot give `Verified`, a registered
one cannot give it with a method that only guesses, and a changed document neither starts
rust-analyzer nor makes calls useless.

## Decision

### 1. One input type for each stage

Each stage has one type that holds everything it may use: `SyntaxInput`, `SemanticInput`,
`VectorInput`. **The stage gets this value and nothing else, and its fingerprint is computed from
the same value.** For example, the private copy for rust-analyzer is written from the list of files
in `SemanticInput`. Today the copy and the fingerprint each choose their files themselves.

A stage may be skipped only if the fingerprints are equal, and what it is built on (section 3).

| Stage | Fields |
|---|---|
| Syntax | Identifier of the revision. It covers the repository and every file with path, content, kind and labels. |
| Semantic | Path and content of each Rust and Cargo file, and of each other file whose name appears in one. Name and whole version text of rust-analyzer. Platforms. Limits of the process. Whole version text of Rust. Whether the sources of the standard library are there. Hash of Cargo's settings of the user. For each package of a `Cargo.lock` from outside, whether it is downloaded. Number of forced runs. |
| Vectors | The hash of each text, and the identity of the model: weights, tokenizer, settings, number of the adapter |

**Numbers.** Every part of CIE's code that can change a result belongs to exactly one number. They
are stored apart, because a result with other numbers answers nothing.

| Number | Covers | Syntax | Semantic | Vectors |
|---|---|---|---|---|
| Graph's meaning | What entities and relationships mean | Yes | Yes | |
| Parser | Reading Rust files, connecting imports | Yes | Yes | |
| Manifest reader | `Cargo.toml`, `Cargo.lock` | Yes | Yes | |
| Document reader | Documents and their links | Yes | | |
| Chunker, word splitter | Texts, words | Yes | | |
| Resolver | Reading the index of rust-analyzer, resolving, coverage | | Yes | |
| Normaliser (**new**) | Merging, normalising and checking facts | Yes | Yes | |
| Format of the sets (**new** here) | Dividing facts, writing sets | Yes | Yes | |
| Vector preparation (**new**) | Checking a vector, giving it length 1, writing it | | | Yes |
| Limits for reading a file | Size, nesting, nodes, time | Yes | Yes | |

The word splitter leaves the numbers of the vectors. It never changed a vector. The number of the
vector preparation is also part of the identity under which vectors are stored, so raising it
makes all vectors anew. The vectors that exist today count as number 1.

The test that guards the numbers keeps its earlier records, so one number cannot stand for two
different sets of facts. Commit `9ef4968` replaced a record without raising a number. This would
then fail.

**The fingerprint** is defined once for all stages:

| Rule | Meaning |
|---|---|
| Domain | `cie:input:syntax`, `cie:input:semantic`, `cie:input:vectors`, `cie:built-on:semantic`, `cie:built-on:vectors`. Equal content of two stages never gives equal fingerprints. |
| Version | The first field is the version of this scheme. Changing fields, order or writing raises it. |
| Fields | JSON of the type, with every field in the order of its declaration, none left out |
| Lists | Sorted by the bytes of their key: files by path, packages by name, version and source, entities by key. Two entries with one key are an error. Only the platforms keep their order, because the first one alone is used for projects without platform code. |
| Values from the computer | `{"value": …}` or `"absent"`. An empty text is a value. `"unknown"` is never compared: such a result is not final (section 4). |
| Fixed by a test | Recorded fingerprints of a fixed input for each stage, and one changed input for each field |

JSON puts values in quotes. Today they are joined with a zero byte between them, so a value that
contains one could look like two.

### 2. Changes during a run

Comparing inputs before and after a run misses one that changed and changed back. Three rules
replace this comparison:

1. **Fix what can be fixed.** Files are analysed as a private copy. The environment of
   rust-analyzer is set when it starts. New: CIE finds the active Rust toolchain before the run and
   passes it on as `RUSTUP_TOOLCHAIN`. Choosing another Rust during the run then changes nothing.
2. **Count what CIE changes itself.** Limits, platforms, forced runs and permissions are settings of
   the project. Each change raises one number in the project file. The transaction that publishes
   compares it with the number from before the run.
3. **Mark what others can change.** For the rest, the time of the last change is taken before and
   after the run, together with the values: of Cargo's settings file, of the list of components of
   the toolchain (an update replaces it), of the archive of each downloaded package, or of its
   folder if there is no archive, and, if packages are missing, of the folder where they would
   appear.

A result is final only if all values are equal, the number of the settings is equal, all marks are
equal, and every value and mark could be read.

Marks are no part of the fingerprint. Otherwise copying a folder would make good results useless.

- **Tried:** a file that was changed and changed back had another time, and so had a folder in which
  something was added and removed. A whole run for walkdir changed none of these marks, so CIE does
  not disturb itself. rust-analyzer and `rustc` follow `RUSTUP_TOOLCHAIN`.
- **Not tried yet:** updating Rust during a run. This belongs to the tests.
- **Cost:** an unrelated download during the run can make a good result not final. That gives one
  more run.
- **What CIE cannot see:** a program that sets the old time again; a settings file of Cargo that is
  created and deleted within one run; a changed file inside an unpacked package or toolchain; files
  outside the project that code names by an absolute path; Rust installed without `rustup`, except
  for its version. For these, a run can be forced (ADR 0021). The answer does not promise more than
  this list.

### 3. What a result is built on

*Built on* says which part of the **syntax result** a stage reads.

| Stage | Type | Exact content |
|---|---|---|
| Semantic | `BuiltOnSyntax` | Of each entity except document sections and the repository: key, kind, name, full name, place. Of each `CONTAINS` and `DEPENDS_ON`: kind, source, target. |
| Vectors | `BuiltOnTexts` | The hash of each text |

- **Not used, so not in it:** the attributes, qualifiers and evidence of relationships, such as the
  required version or the platform of a dependency; signature, body hash and symbol of an entity.
  The code of the resolver was read for this list. rust-analyzer reads dependencies from
  `Cargo.toml` itself, and that file is in `SemanticInput`.
- **Enforced by types.** The resolver gets `BuiltOnSyntax`, the parsed files and the index, and no
  longer `Entity` and `Relationship`. So it cannot read a field that is missing in the fingerprint.
  A field that it needs later joins the type, and with it the fingerprint.
- **Parsed files** (text, places of calls and `impl` blocks, folders of the packages, files that
  could not be read) follow from the files, the numbers and the
  limits, which are in the input. Only the time limit can change them, and then nothing is final.
- What a relationship says about a dependency still reaches answers. It comes from the syntax
  result directly.

| Change | Calls | Vectors |
|---|---|---|
| A document that no code names | Stay | Only new texts |
| A document that code names, such as with `include_str!` | rust-analyzer runs | Only new texts |
| A comment in a Rust file | rust-analyzer runs, because places move | Only new texts |
| Number of the document reader | Stay, if this part is the same | Only new texts |
| Number of the parser, manifest reader, normaliser, or format of the sets | rust-analyzer runs | Only new texts, so mostly none |
| Permissions of the syntax stage | Stay, if this part is the same | None |
| The name of the repository | A new revision takes the calls over | Stay |

**Rebuilding a result is not computing every vector.** If the syntax stage runs again, the vector
stage only compares its list of texts. The model is asked only for texts without a vector.

### 4. Incomplete results

Three questions are kept apart:

| Question | Values | Decides |
|---|---|---|
| Is something missing? | Complete, or a list of gaps | What the answer says |
| Would the same input give the same again? | Final, or not final | Whether the result may be used again |
| Does it describe the present state? | Up to date, or outdated | What the answer says, and whether a run is due |

**Gaps.** Each has a file, a reason and, where there is one, the message:

| Reason | Meaning | Applies to | Final? |
|---|---|---|---|
| `invalid_encoding` | The file is no valid text | All files that are read | Yes |
| `manifest_parse_failed` | Readable, but no valid TOML | `Cargo.toml` | Yes |
| `manifest_incomplete` | Valid TOML, but a part cannot be understood, such as a dependency that no workspace declares | `Cargo.toml` | Yes |
| `lockfile_parse_failed` | Readable, but no valid TOML | `Cargo.lock` | Yes |
| `parser_failed` | The parser gave up, or understood only a part | Rust files, documents | Yes |
| `size_limit`, `nesting_limit`, `node_limit` | A fixed limit stopped the reading | Rust files | Yes |
| `time_limit` | The clock stopped the reading | Rust files | **No** |

So a result can be **final and incomplete**: a broken `Cargo.toml` gives the same gap each time.
The time limit has a reason of its own, because it alone depends on how busy the computer is.
Files that the rules skip are no gaps; the revision lists them.

**Not final** is a result if a file was cut short by the time limit, if a rule of section 2 was not
met, or if it was built on a result that is not final.

| | Final | Not final |
|---|---|---|
| Answers questions | Yes | Yes, and the answer says so |
| Another revision takes it over | Yes | Never |
| Makes its own stage count as done | Yes | **No** (changed) |
| May replace a final result with the same input and built on the same | - | No |

A stage whose result is not final is due again when the workspace moves to this revision, also by
an undo, at the next start, and on request. Each of these gives one new run, not a series. Single
vectors stay usable, because each depends only on its text and the model.

**Failed** runs publish nothing, as in ADR 0021. If rust-analyzer fails for one platform, the whole
stage fails. Calls for two of three platforms would look like a complete answer.

**What an answer says.** It names the gaps of all stages it used. If nothing is found and there are
gaps, it says "not found, but these files were not fully read". An answer about callers is complete
only if all Rust files, manifests and lockfiles were read to their end and all Rust files are
indexed.

### 5. Who found a fact, and who accepted it

`Verified` needs two parties, and both are kept.

| Role | For calls and other `Verified` facts | What it does |
|---|---|---|
| Producer | `rust-analyzer`, with its whole version text | Says which definition a name in the code leads to |
| Verifier | `cie-resolver`, with its number | Accepts this only if the place exists in a file of the revision, the definition stands at an entity with this name and a fitting kind, and the symbol leads to exactly one entity |

The verifier does not repeat the work of rust-analyzer. It checks that the result fits the stored code.

`Evidence` gets a field `verifier`. It must be there for `Verified` and must be empty for all other
grades. It becomes part of `EvidenceId`. Today one name stands for both roles.

| To be shown for a `Verified` fact | Stored with |
|---|---|
| Producer and verifier with versions, method, place | The evidence |
| Revision | The question. Evidence is stored without it (ADR 0021). |
| Number of the run, its time, fingerprint of the input, fingerprint of the permissions | The result |

The run stands with the **result** and not with the evidence on purpose. Equal facts of two runs
must give equal sets. With the run inside, each run would store all facts again, and "incremental
equals full" could never hold. From an answer, CIE goes from the fact to its result and shows all
of this in one record. A result that is taken over names the run that computed it, and the revision
that run was for.

### 6. Permissions

A producer cannot give itself a permission. A permission names the producer, stage, kinds of
relationships, methods, highest grade, and the verifier if the grade is `Verified`. What is not
listed is refused. Today an unknown producer may still use the usual grade of its method.

| Producer | Stage | Kinds | Methods and highest grade | Verifier |
|---|---|---|---|---|
| CIE's parser | Syntax | `CONTAINS`, `IMPORTS` | `SyntaxTree`: `Structural` | - |
| CIE's manifest reader | Syntax | `CONTAINS`, `DEPENDS_ON` | `Manifest`: `Declared` | - |
| CIE's document reader | Syntax | `DOCUMENTS` | `SyntaxTree`: `Structural`; `DocumentReference`: `Declared`; `Heuristic`: `Inferred` | - |
| CIE's guesses | Semantic | `CALLS`, `TESTS` | `Heuristic`: `Inferred` | - |
| `rust-analyzer` | Semantic | `CALLS`, `REFERENCES`, `DEFINES`, `IMPLEMENTS`, `EXTENDS`, `OVERRIDES` | `SemanticIndex`: `Verified` | `cie-resolver` |

**Each kind belongs to one stage.** This rule of ADR 0021 stays and is enforced in four places:

1. One function names the stage of each kind. It has no "all others" case, so a new kind does not
   compile until somebody decides. This exists.
2. The check before storing refuses a kind from another stage. This exists.
3. A permission with a kind of another stage cannot be created. New.
4. The check of the file finds a kind in a set of another stage. New.

**Bound to the run.** `cie-sync` accepts evidence only from the component it has just run, under the
identity asked before this run, and from CIE's own producers of that stage. No component can sign
as another.

**Where permissions are kept.** The project file is the only source, not the program that happens to
run the stages.

- A new project starts with the table above. It is part of CIE's code.
- Only one operation changes permissions. It is an interface of its own, which neither `Indexer` nor
  `SyncStore` offers. A program offers it to the owner of the project. A program that only runs
  stages must not use it.
- It names the number of the settings that the caller has read, and fails if they changed since.
  Each change is kept with its time.
- A program that takes over the stages reads the permissions from the file. It cannot bring its own.
  If it has a component without permission, that component does not run, and the stage fails with
  this reason. Nothing is added silently.
- If a new version of CIE has another standard table, a project that still has the old standard gets
  the new one with the migration, noted like any other change. A table that the owner changed stays as it is.

**Fingerprint for each stage.** The syntax and the semantic result each store the fingerprint of the
permissions of their own stage. Vectors have none, because they hold no evidence.

| Change | Syntax result | Calls | Vectors |
|---|---|---|---|
| Permission of a syntax producer | Answers nothing until the stage has run again | Not used until then. Afterwards they count again without rust-analyzer, if the part they are built on is the same. | The same, without asking the model |
| Permission of a semantic producer | Stays | Answer nothing until the stage has run again | Stay |

- A withdrawn permission works at once, because every question compares the fingerprints.
- A fact above its highest grade is refused, never lowered silently. So without a permission for
  CIE's own parser, the syntax stage fails and says why.
- If permissions change during a run, the run publishes nothing (section 2, rule 2).

**What this does not prove.** This is trust in a computer and its owner, not cryptographic proof.
The version is what the tool reports, and CIE does not check that the program is the real
rust-analyzer. Whoever can write to the project file can change facts and permissions in it, because it
is not signed. `Verified` therefore means: found by the permitted tool and accepted by CIE's
resolver, on a computer that its owner trusts.

## Tests

Each is written first and must fail with the code of step 3, unless it guards a rule that holds
already. They extend tests 3, 4, 6, 12 and 14 of the plan.

| Fault or rule | Test |
|---|---|
| 1 | A result that is not final: the next request runs the stage. An undo to such a revision gives exactly one new run. |
| 2 | An input changes **and changes back while the stand-in for rust-analyzer runs**: not final. The same for a setting of the project. An input that changes back only **after** the run: also not final. A value that cannot be read: not final. |
| 3 | A permission is withdrawn: the facts of that stage no longer answer. For a syntax producer and for a semantic one. The other stage starts neither rust-analyzer nor the model. |
| 4, 5 | One project with every kind of gap, with a broken `Cargo.toml` and a broken `Cargo.lock`: each is named with its reason, in answers about names, callers and search. The broken files give final results, the time limit does not. |
| 6 | Another format of the sets: syntax and semantic stage run again, **the model is asked for no text**, and the check of the file finds no damage |
| 7 | Another `DEPENDS_ON` or `CONTAINS` with the same entities: the calls do not fit. Another attribute only: they fit. |
| 8 | Another version text of the tool while the program runs: the stage runs again and signs with the new one |
| 9 | The records of the numbers: a second set of facts under the same numbers is refused |
| Fingerprint | Recorded values, each field changed alone, files in another order, absent and empty and unknown, a value with a zero byte, two entries with one key, equal content in two stages |
| Evidence | `Verified` without a verifier, or a verifier with another grade: refused. The record of a fact names producer, verifier, run, inputs and permissions, also after a result was taken over. |
| Permission | A component signs as another one, uses another stage, kind or method, or has no permission: refused. A second program with other wishes takes over: the permissions of the file count. Two changes at the same time: the second is refused. |
| Kinds | A set with a kind of another stage, written past the check: the check of the file finds it |

## Consequences

- These corrections come first in step 4, each as a commit of its own, before any work on the editor.
- One migration adds the format of a set, the verifier, the run, the fingerprints of permissions, and
  the settings of the project with their number.
- Indexes made before are computed again once. Their vectors stay. The check of the file compares only
  sets in the present format and lists others as "older format".
- `EvidenceId` of `Verified` facts changes once.
- Files that always exceed the time limit cost one more run after each start.
- Answers mention gaps more often. They were there before, but nobody was told.

## Changes while building

The corrections were built on 2026-12-31. They differ from the text above in these points:

- The name of the Rust toolchain is part of the fingerprint, not only passed on.
- The build platforms and the limits of rust-analyzer are not settings in the project file. They are
  fixed while a program runs, and they are part of the input of the semantic stage. Forced runs and
  permissions are in the file.
- `size_limit` is also named for a manifest above its limit of 4 MB. `manifest_incomplete` is also
  named for a package without a name, for a manifest with neither a package nor a workspace, for a
  section that is no table, and for a dependency that is neither a text nor a table.
- A producer has one permission for each method, so CIE's document reader has three.
- A producer from outside cannot use a name that begins with `cie-`.
- **Found by a new test:** code nested very deeply ended the program, because the parser and the
  search for functions inside functions called themselves once for each level. Such a file is now
  read, or its gap is named.
- A run whose result was replaced stays in the table of runs. Since step 7, cleaning up removes it.
- Updating Rust during a run was still not tried with a real update.

## Not decided here

- Signing the project file, checking the program file of rust-analyzer, and who counts as the owner
  when several people use one server. All three belong to Phase 6.
