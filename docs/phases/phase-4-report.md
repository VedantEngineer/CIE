# Phase 4 report: documents and search

- Status: **In review.** The embedding adapter is approved, and ADR 0020 in principle. The amendments
  asked for are made.
- Date: 2026-12-30
- Decision record: [ADR 0020](../decisions/0020-documents-and-search.md), proposed

## Built

- Markdown, plain text and documentation comments become `DocSection` entities, linked to
  code by `DOCUMENTS` with a grade that says how sure the link is.
- Files are cut into chunks along entities and headings. An unchanged chunk is never
  embedded again.
- `ContextForTask` with a local embedding model. Words, names and graph can be added on
  request and are merged by reciprocal rank fusion. Words and names take over when there is
  no model or it fails, and the answer says so.
- Changing the model takes two deliberate steps, and the progress can be read. Every item says why it is included, and an answer says when a
  limit cut it or when part of the project was not indexed.
- The query types `ContextForTask`, `SymbolLookup`, `PathLookup`, `Neighborhood`,
  `ImpactOf` and `DependentsOf`.
- The interfaces for embedding models and vector databases, with a test stub and a store
  in memory.

## Not built

| Part | Reason |
|---|---|
| Storage for vectors that outlives the program | Comes with the vector database |
| Qdrant adapter | Deferred by the project owner |
| Cost of the two ways to limit search to a revision | Only meaningful with Qdrant |

Both ways exist and give the same answers, tested on the store in memory.

## Documents

All 5 labelled `DOCUMENTS` links of walkdir are found at `Declared`. There are 65 `Declared`
links in total. The other 60 have no labels, so their precision is not measured.

## Search quality

R@5 and R@10 are the share of relevant entities among the first 5 and 10 results, P@5 is the
share of relevant results among the first 5, and MRR is the mean of 1 / rank of the first
relevant result. "Better/worse" counts questions whose R@10 changed through the graph.

"Test vectors" come from the stub, which only counts words. They say nothing about a real
model.

**Labelled tasks on walkdir, 27 questions:**

| Sources | R@5 | R@10 | P@5 | MRR | Better/worse |
|---|---|---|---|---|---|
| Words | 0.231 | 0.351 | 0.156 | 0.364 | |
| Words, graph | 0.109 | 0.220 | 0.081 | 0.240 | 1/9 |
| Words, names | 0.240 | 0.360 | 0.163 | 0.388 | |
| Words, names, graph | 0.119 | 0.230 | 0.089 | 0.258 | 1/9 |
| Test vectors | 0.139 | 0.314 | 0.081 | 0.330 | |
| All without graph | 0.237 | 0.286 | 0.163 | 0.407 | |
| All | 0.186 | 0.273 | 0.126 | 0.244 | 2/4 |
| All without words | 0.180 | 0.247 | 0.126 | 0.215 | |

**The first sentence of a function's documentation as the question**, with documentation
left out of the index. Only one entity counts as relevant. R@10 / MRR:

| Project | Questions | Words | Words, names | Words, graph |
|---|---|---|---|---|
| walkdir | 51 | 0.255 / 0.110 | 0.255 / 0.110 | 0.235 / 0.105 |
| CIE itself | 167 | 0.449 / 0.201 | 0.449 / 0.200 | 0.407 / 0.186 |
| smallvec | 64 | 0.344 / 0.134 | 0.344 / 0.128 | 0.438 / 0.179 |

**Correction.** An earlier version of this table was measured wrongly. The comments were not
removed but had become part of the chunk of the surrounding module, so the exact question
stood in the index under a wrong answer. The benchmark now blanks them out and reports any
question it still finds in the index; there are none. The questions are unchanged, and the
labelled tasks were not affected.

### Does graph expansion earn its place?

**No.** On the labelled tasks it makes results clearly worse. On documentation questions it
helps in smallvec and hurts in walkdir and CIE. It is therefore off by default.

The cause on the labelled tasks is visible in the answers. Entities that nearly everything is
connected to, such as `WalkDir::new`, which most tests call, collect score from many
candidates. The graph list has the same weight as word search, so they push out good matches.
With the embedding model it still lowers R@10, from 0.571 to 0.507 on the labelled tasks.

The constants were not changed after seeing this, since the same labels could not then show
whether the change helps.
`ImpactOf`, `DependentsOf` and `Neighborhood` use the graph directly and are not affected.

### Does the embedding model earn its place?

**Yes, by the rule fixed before measuring** (ADR 0020). The model is
`bge-small-en-v1.5` at revision `5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`, run on the
processor of a laptop. It was read from a local folder; no text or vector left the computer.

| Condition | Needed | Measured |
|---|---|---|
| R@10 on the labelled tasks, against words and names | +0.05 | +0.211 |
| R@10 on all 282 documentation questions | no loss | 0.390 to 0.713 |

**Labelled tasks, 27 questions.** "Better/worse" counts questions whose R@10 differs from
words and names.

| Sources | R@5 | R@10 | P@5 | MRR | Better/worse | Median time |
|---|---|---|---|---|---|---|
| Words | 0.231 | 0.351 | 0.156 | 0.364 | 0/1 | 9 ms |
| Words, names | 0.240 | 0.360 | 0.163 | 0.388 | | 8 ms |
| Model alone | 0.469 | 0.637 | 0.326 | 0.716 | 16/3 | 44 ms |
| Words, names, model | 0.410 | 0.571 | 0.259 | 0.604 | 14/2 | 47 ms |

**Documentation questions:**

| Project | Sources | R@5 | R@10 | P@5 | MRR | Better/worse |
|---|---|---|---|---|---|---|
| walkdir | Words, names | 0.157 | 0.255 | 0.031 | 0.110 | |
| | Model alone | 0.804 | 0.843 | 0.161 | 0.601 | 31/1 |
| | Words, names, model | 0.549 | 0.667 | 0.110 | 0.371 | 21/0 |
| CIE itself | Words, names | 0.323 | 0.449 | 0.065 | 0.200 | |
| | Model alone | 0.719 | 0.820 | 0.144 | 0.542 | 71/9 |
| | Words, names, model | 0.629 | 0.766 | 0.126 | 0.405 | 56/3 |
| smallvec | Words, names | 0.188 | 0.344 | 0.037 | 0.128 | |
| | Model alone | 0.562 | 0.672 | 0.113 | 0.394 | 24/3 |
| | Words, names, model | 0.547 | 0.609 | 0.109 | 0.274 | 18/1 |

**The model alone is better than the mixture in all four sets.** Word search has the same
weight as the model but is much weaker, so it pulls the mixture down. Whether to weight them
differently must be decided on new questions, because these have now been seen. The project
owner made the model alone the default for `ContextForTask`; mixing stays an experiment.

`tests/benchmark/results` holds each measurement with the model and tokenizer hashes,
chunking, hardware, code version and dataset hash. Changed files named there are only the
result files written just before.

**Cost:**

| | Without a model | With the model |
|---|---|---|
| Memory of the process, highest | 38 MB | 459 to 501 MB |
| Memory after loading | | 148 MB |
| Indexing 220 chunks (walkdir) | 0.2 s | 37 s |
| Indexing 1,246 chunks (CIE) | not measured | 180 s, with another run beside it |
| Download | | 133 MB |

- Indexing is the real price: 0.1 to 0.3 s for each chunk. A chunk is embedded only once,
  so later versions cost little. A first index of a large repository would take hours.
- More threads, larger batches and newer processor instructions did not help much. A graphics
  card was not tried.
- Time per question includes the database and compares every vector. Times of different
  tables should not be compared, since the laptop slows down when it is warm.
- The model reads at most 512 tokens, so the end of some chunks is missing from their
  vectors: 15 of 220 in walkdir, 66 of 1,246 in CIE and 8 of 372 in smallvec. Indexing
  reports them, and words still find them.
- 16 callers at once needed 440 MB at most, a single one 435 MB.
- Quality did not change by any digit between the last two measurements. Speed did: the same
  walkdir index took between 26 and 37 s.

### Limits of these numbers

- 27 labelled questions about one small project are few. They were written before the search
  code, but by its author.
- The three documentation sets are easier than real questions: a sentence that describes one
  function, by the author of that function.
- Even with the model, about four in ten relevant entities of the labelled tasks are missing
  from the first 10 results.
- All projects are small, and all are written in Rust.

## Other labelled queries

| Query | R@5 | R@10 |
|---|---|---|
| q01 to q04, symbol lookup | 0.50, 0.50, 0.25, 0.75 | the same |
| q07, q08, impact | 0.40, 0.33 | 0.60, 0.33 |
| q09, dependencies | 0.50 | 1.00 |
| q10, q11, renames | needs Phase 5 | |

Several labels also list related entities, such as the type of a method, which an exact lookup
does not return.
