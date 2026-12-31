# ADR 0023: Changes between revisions, renames, events and deployments

- Status: Accepted (2026-12-31)
- Date: 2026-12-31
- Needs: [RFC 0003](../rfc/0003-sqlite-and-revisions.md),
  [ADR 0021](0021-incremental-indexing.md)
- Amends: [ADR 0001](0001-entity-identity-rename-supersedes.md) (how renames are found, and
  which questions use them)

## Context

- The [architecture](../architecture.md) names two users. ASES wants events that list the
  changed entities. Monitoring asks for the "source changes between the previous and current
  deployment revisions".
- Two benchmark questions wait for this: q10, "Where did src/tests.rs move to?", and q11, about
  two moved files. `relationships.json` labels the three renames behind them.
- Nothing of it exists today. `ChangesBetween`, `SUPERSEDES` and `DEPLOYED_IN` are only names.
- One rule is set (ADR 0001, default 1 in `AGENTS.md`): a new name is a new entity, and a
  rename is a guess that links the two, found with Git's help. But Git compares the files of
  commits. An unsaved state is no commit, and a moved function is no moved file.

ADR 0021 explains revisions, references, stages and fact sets. Here, the **header** of an item
is everything before its body, and a **guess** is a fact of grade `Inferred`.

## Decision

### 1. `ChangesBetween`

The caller names an older and a newer side. Each is a reference, or the identifier of a
revision that an answer or event has named. From `deployment:production/api` to
`workspace:editor` means "what is new since the last deployment". Both are resolved and read in
one read transaction (ADR 0022), so from one state of the file.

- Any two revisions of a project can be compared, also those of two branches. CIE does not
  check which is older. For the same revision twice, the answer is empty and says so.
- If a side is no longer kept, or its syntax stage is not finished, the question fails and
  names it.

**Finding the differences.** CIE compares the two file lists and the two lists of sets. A set
in both lists is equal and is not loaded. But a relationship with evidence in two files stands
in two sets, and if one changed, the other may still hold it. So the evidence of each
relationship found this way is read from all sets of both revisions before anything is
reported.

**Files** are added, removed or changed (other content, kind or label). The content hash is
given, so a file that moved without a change can be recognised. A changed constant, macro or
attribute such as `#[inline]` belongs to no entity and shows only here.

**Entities** can have several of these marks at once:

| Mark | Meaning |
|---|---|
| Added, removed | Kind and full name exist only in the newer, or only in the older revision |
| Moved | The same entity stands in another file, as when `src/a.rs` becomes `src/a/mod.rs` |
| Other signature | The header differs. All of it counts, also a parameter on its third line, but not spaces and comments. |
| Other body | The hash of the body differs: the code of a function, the fields of a type, the text of a document section |
| Not reported | Only its lines shifted |

Modules, packages, versions and the repository are only added or removed. They have no header
and no body, and the stored place of a module can be the line `mod a;` in another file.

**Relationships** with the same kind, ends and qualifier are the same. They are added, removed
or changed (other grade or attributes). Other evidence alone is not a change.

- Links of a document are `DOCUMENTS` relationships. A new version in `Cargo.lock` removes one
  `PackageVersion` and adds another. A new requirement in `Cargo.toml` changes an attribute of
  `DEPENDS_ON`.
- After a rename, relationships of the old name are removed and those of the new name added.
- Minimum grade and runtime mode filter each side before the comparison. A call that was a
  guess and is now `Verified` is therefore "added" by default, and "changed" if guesses are
  asked for.

**Stages.** The syntax stage is always compared, the semantic stage only if both revisions have
it. If not, the answer says that calls and the other relationships of this stage were **not
compared**, which side lacks them, and whether the stage is waiting, running, failed or not
planned. They are never shown as removed. The answer also gives the coverage of both sides and
says if a result is outdated, because "removed" can then mean "not found". Words and vectors
are not compared.

**Order and limits.** Files are ordered by path, entities by full name and kind, relationships
by kind, ends and qualifier, renames by new name. The limits are those of ADR 0017: 500 entries
in each list, at most 10,000, and 2 s, at most 30 s.

- A list that is too long is cut, after renames were found. The answer says so, gives the full
  number, and can be continued after its last entry, unless a compared result was replaced in
  between.
- If the time runs out, a list is given whole or not at all, and the missing ones are named. A
  half-read comparison would call entities removed that were only not read yet.

### 2. Renames

CIE compares the entities that only the older revision has with those that only the newer one
has. A pair needs **exactly one candidate on each side**, and an entity is in at most one pair.
If several fit, a later step may decide. Otherwise there is no rename.

1. **Same code.** Kind, short name, header and body are the same: it moved. Items without a
   body, such as modules, get no pair here.
2. **Same contents**, for modules and types without a pair, the deepest level first. If more
   than half of what stood directly in the older one is now, by the pairs found so far,
   directly in one newer one of the same kind, the newer replaces it. Here the older one may
   still exist, because its name can be in use again. If two older ones lead to the same newer
   one, neither gets a pair. All contents of the older one count, also those in sets that did
   not change: `src/lib.rs` and `src/main.rs` are one module.
3. **Same surroundings.** For each older module or type that still exists or has a pair, from
   the outside inwards, what is left in it is compared with what is left in its newer self and
   its partner. First, the same kind, header and name within it, such as `<Display>::fmt` or
   `f::unix`: it came along, perhaps edited. Then the same kind, body and header apart from the
   name: it was renamed. A module has no header, so there kind and name decide.

- A **short body**, one with fewer than 20 tokens such as `{ *self }`, says little. In step 1 it
  makes a pair only if the types and traits around the function have the same names on both
  sides, as `BitSet::capacity` has. In step 2 it counts, but one item must have a pair for a
  better reason. In step 3 it never pairs two different names. (Changed after the trial on real
  packages, see the notes below.)
- An item **stands directly in** a module or type if a `CONTAINS` relationship leads to it:
  functions, tests, types and modules, but not what lies deeper.
- A pair says nothing about the contents. Each item in it needs a pair of its own, or it is
  removed or added.
- All candidates of a step or level are collected before one is accepted, so the order of the
  input does not matter. The two sides cannot be exchanged, because step 2 counts from the
  older one.
- Document sections take part in step 1 only. The comment of an item follows its item.
  Packages, versions, dependencies and the repository take no part.

**Example.** `src/shapes.rs` becomes `src/geometry.rs`. `Circle` and `Square` each have a `new`
with the same code. `area` was edited, and `round` is now called `round_mm`.

| Older | Newer | Found by |
|---|---|---|
| `shapes::Circle`, `shapes::Square` | `geometry::Circle`, `geometry::Square` | Step 1: same name, header and fields |
| `shapes` | `geometry` | Step 2: two of the three items directly in it, which are `Circle`, `Square` and `round` |
| `shapes::Circle::new` (`Square` likewise) | `geometry::Circle::new` | Step 1 finds two candidates. In step 3 there is only one inside `Circle`. |
| `shapes::Circle::area` | `geometry::Circle::area` | Step 3, same header and name |
| `shapes::round` | `geometry::round_mm` | Step 3, same body, other name |

**The result** is experimental: it is `SUPERSEDES`, from the newer entity to the older one,
always `Inferred`. It is computed for each question and not stored, because it belongs to two
revisions (RFC 0003).

- It is given only if guesses are asked for, in place of "removed" and "added". Questions about
  impact and history no longer follow it. They ask for the changes between two revisions.
- Its evidence has the method `Heuristic`, the producer `cie-renames` with the number of this
  rule as version, the newer revision, and the place of the newer entity. Attributes name the
  step, and for step 2 how many of how many items.

**What the rule cannot find:** a renamed item with a short body, and a short function without a
type around it that moved alone. A function that moved to another module and was edited, unless
its module or type has a pair. An item that was renamed and edited, which includes a function
that calls itself. A module divided into halves, or two joined into one, although their
functions are still found.

**Same name, unrelated.** If `a::util` is deleted and an unrelated `b::util` added, they are
not joined: they share no contents, and `b` did not replace `a`. In the same place, both have
the same full name and are one entity (ADR 0001). Then only the contents show as removed and
added.

**Trial.** Steps 1 and 2 found the three labelled renames, with 56 of 56, 47 of 47 and 3 of 3
functions. Over 70 commits of CIE, steps 1 and 3 reported 27 moves. The 15 that were checked,
chiefly those with the shortest code, were right. How many the rule misses is not known. The
numbers are to be taken again with the finished code.

### 3. Events

There are two types of events. A **stage event** says that what answers for one stage of one
reference has changed: a stage was published, a new result with other facts replaced an
outdated one, or the reference moved. The transaction that makes the change stores the event,
so neither exists without the other.

It holds the generation of events, a running number, the time, the reference, the stage, the
identifiers of the revision that answered before and of the one that answers now, and the
changed entities with key, kind, full name and marks. So it can still be read when these
revisions and entities are gone. For the syntax stage these are the entities with a mark of
section 1. For the syntax and the semantic stage, an entity also counts if a relationship of
that stage changed at it, guesses included. Renames show as removed and added. The vector stage
lists no entities. An event of the syntax stage also gives the number of changed files, because
a changed constant or macro belongs to no entity. An empty list of entities therefore does not
mean that nothing changed. `ChangesBetween` names the files. Above 10,000, only their number is
stored.

| Case | Events |
|---|---|
| First index | One for each stage when it is finished, from "nothing" to this revision. None for vectors without a model. |
| Change from R1 to R2 | None when it is accepted, then one for each finished stage. If only a document changed, the semantic stage has an empty list: calls now hold for R2. |
| Undo, back to R1 | At once, one for each stage that had answered from R2. None for a stage that still answered from R1. |
| Late result of rust-analyzer for R3, the workspace is at R5 | One, from R1 to R3. None if the workspace has gone back to R1, which goes on answering. |
| New base | At once for the stages that the base has finished, later for the others |
| Forced run | With the same facts none, with other facts one from R1 to R1 |
| Another embedding model becomes active | One for the vector stage of each reference for which another result answers now |
| Workspace closed, or Git revision removed | One for each stage that had answered, to "nothing" |

If several references stand for one revision, each gets its own event. The list is worked out
before the transaction, without the limits of section 1. When a stage is published, the newer
side is its new list of sets, which is not stored yet. Inside the transaction, CIE checks for
each of these references that the same results still answer. If not, because another program
moved the reference or a stage was published meanwhile, the list is worked out again.

**Reading.** `events_after(generation, number)` gives the later events in order. The reader
keeps its own position.

- A new reader asks for the present state together with the generation and the newest number,
  and goes on from there. For each reference and stage, an event starts where the one before it
  ended. Following them therefore leads to the present state.
- Events are kept for 7 days. The oldest go first, and their numbers are not used again.
- Events **begin anew** in a new project file, after a copy was restored, and after an update
  of CIE that makes old results useless (ADR 0021). In one transaction, before any stage runs,
  all old events go and the project gets a new random generation. Every reader notices this, also
  one who had read everything.
- If the generation is another one, or the event after the given number is gone, the answer is
  "history not available". It is never an empty list, which would mean that nothing changed.
  The reader then compares its last revision with the present one. The same helps after an
  event that holds only a number.
- Without an older revision to compare, as after a first index, a forced run or a cleaning, the
  reader reads the present revision again.

### 4. Deployments

A record says that a commit ran in an environment. It comes from outside and is no new
revision. It holds who reported it (name and version) and its identifier there, environment,
service, the full identifier of the commit, start, end, and the package if only one was
deployed. Times are kept in UTC.

- **Trust.** The program that starts CIE names the reporters it trusts, as it does for producers.
  Records of others are refused, because a wrong record would change what
  `deployment:production/api` stands for. Phase 6 ties this to the login of the caller.
- **Order.** Records are ordered by start, not by arrival. CIE stores the end that was reported
  and works out the real one when reading: the earlier of the reported end and the start of the
  next record for the same environment and service. If only one of them exists, it is that one.
  If neither exists, the record is open. So a deployment that ended at 10:15 stays ended then,
  even if the next one starts at 10:30, and nothing ran in between.
- **Late.** If a record for 10:00 arrives at 11:00, it falls into its place: the one that
  started at 09:00 now ends at 10:00, the late one ends where the next started at 10:30, and
  that one stays open.
- **Sent twice.** The same environment, service, commit and start are the same record. A
  repetition can add or correct the end and the package, but a missing value never removes a
  known one. The first reporter stays.
- **Refused** are an end before the start, another commit with the same environment, service
  and start, a shortened commit identifier, and an environment with `/`, because
  `deployment:production/api` is divided at the first `/`.

**The reference** `deployment:<environment>/<service>` stands for the commit of the open
record. If there is none, or its commit is not indexed, the question fails and says so. A
record changes no facts, but it can change what the reference stands for.

**Deployment events.** Every accepted record that changes something stores a deployment event
in the same transaction: a new record, a late one, a new end or a corrected package. It holds
the reference, the record, its start and end as worked out now, and the commit for which the
reference stood before and stands now, or "none". It has no stage. Repeating a record without a
change gives no event.

**Comparing two deployments.** CIE lists the records of an environment and service, the newest
start first. The caller compares the commits of two of them with `ChangesBetween`. After a
return to an older commit, the changes show as taken back.

**`DEPLOYED_IN`** is made from the records when a question about the deployed commit asks for
runtime relationships. It is not stored with the facts, so a record never changes a revision.

- Source: the `Repository` entity, which every revision now has (ADR 0021), or the named
  `Package`. If the commit has no such package, it is the `Repository`, and an attribute keeps
  the name.
- Target: an entity of the kind `deployment.Environment`, named `<environment>/<service>`. The
  core brings this kind (RFC 0003). It stands in no set, so no question can start from it. Who
  wants to know what runs there uses the reference.
- Evidence: the record, with its reporter as producer, the method `RuntimeObservation` and no
  static grade. Several records of one commit are several pieces of evidence for one
  relationship, and an attribute lists their times.

Records cannot be computed again. Neither cleaning up nor a new index removes them, and they
need copies ([ADR 0022](0022-storage-in-sqlite.md)).

## Consequences

- q10 and q11 become questions about two commits that ask for guesses. The
  [plan](../phases/phase-5-plan.md) says how they are measured.
- Events and `ChangesBetween` use the same comparison, in `cie-sync`, so they cannot disagree.
- To compare calls, both revisions need a run of rust-analyzer, 41 to 53 s for a commit of CIE.
- How long a comparison takes has not been measured.

## Notes from building it

All four sections are built. Decided on the way, where the text above left room:

- **The adapter works out events itself.** ADR 0022, section 14, wanted those who accept and
  publish to hand them over. Now each change goes through one function of the adapter, which
  looks what answers before and after it. So no caller can forget an event. The rules for
  comparing stay in `cie-sync`.
- **A change with events is made twice.** The first time shows what would answer and is taken
  back. Then the lists are worked out while others may write, and the change is made again with
  them. Undo and publishing need this, saving a new state does not.
- **"More than half"** is meant strictly: two of four items are not enough.
- **Whose results answer.** The project file keeps the numbers of the CIE that runs its stages. Events
  follow these numbers, whichever program writes them. If the next one to run stages has other
  numbers, events begin anew. A program that only reads changes nothing.
- **The check of a file** also finds missing events, and events that do not lead to what answers
  now.
- **Continuing a list** gives only that list. It fails if the question, or a result of either
  side, is another one.
- **A question about a file** (`src/tests.rs`) is one about its module. For the benchmark, q10 and
  q11 therefore count only renamed modules.
- **Times of a deployment** may lie at most five minutes in the future, for a clock that is
  ahead. Otherwise time alone would change what a reference stands for, and no event would tell.
  Empty names are refused too.
- **The first valid record of a trusted reporter makes the project file.** Refused ones do not.
- **The age of an answer** about a deployment counts from the start of the deployment.
- **Where a reader of events begins,** CIE also says which commit each deployment reference
  stands for. An event of a deployment has no type column; it is one that has no stage.
- **Two commits with the same files are one revision,** but perhaps only one was deployed.
  `DEPLOYED_IN` therefore belongs to the commit in the question. A question that names a
  revision gets the deployments of all its commits, and one about a workspace gets none.

**Trial with the finished code.** The three labelled renames are found, with 56, 47 and 3
functions. Between the state of CIE before Phase 5 and the end of step 4, 155 files differ, and
the rule reported 12 renames. All 12 have the same code and were judged right by their names. A
comparison of these two states, with about 3,500 entities in the newer one, took 0.8 s on the
owner's laptop.

**Trial on real packages.** After it, the owner asked for a more careful rule. 21 pairs of
versions of public packages gave 391 pairs of entities, 130 of them headings of change logs. All
391 were reviewed by reading their names and, for the short ones, their code:

- Three were wrong or probably wrong, and one led to the wrong one of two traits. All four had
  bodies of 3 to 16 tokens, and another type, trait or function name on the other side. With
  22 tokens or more, all pairs with such a difference were right.
- With the present rule, all four are gone and one of them is paired correctly. Nine right ones
  are lost too, for example `buckets` to `num_buckets`. A missed rename does less harm than a
  wrong one.
- The limit of 20 was chosen with these packages, so they do not prove it. Twelve stretches of
  CIE's own history, which had no part in the choice, gave 39 pairs with the old and with the new
  rule. All of them look right. They held no case in which the two rules differ.
- How many renames the rule misses is still not known, and no share of right ones is claimed.

## Not decided here

- How events reach other programs (Phase 6), and who may report a deployment.
- Questions about a past time, such as "what ran last Tuesday". The records would allow them.
- Removing a wrong deployment record.
- Finding renames that were edited heavily. That needs a measure of similar code and more
  labels.
