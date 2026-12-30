# Phase 4 report: documents and search

- Status: **In progress.** The parts that need a download are waiting for a decision.
- Date: 2026-12-30
- Decision record: [ADR 0020](../decisions/0020-documents-and-search.md), proposed

## Built

- Markdown, plain text and documentation comments become `DocSection` entities, linked to
  code by `DOCUMENTS` with a grade that says how sure the link is.
- Files are cut into chunks along entities and headings. An unchanged chunk is never
  embedded again.
- Search over words, vectors and exact names, merged by reciprocal rank fusion, with
  optional graph expansion. Every item says why it is included, and an answer says when a
  limit cut it or when part of the project was not indexed.
- The query types `ContextForTask`, `SymbolLookup`, `PathLookup`, `Neighborhood`,
  `ImpactOf` and `DependentsOf`.
- The interfaces for embedding models and vector databases, with a test stub and a store
  in memory.

## Not built

| Part | Reason |
|---|---|
| Embedding model | Must be downloaded, then chosen by benchmark (ADR 0003) |
| Qdrant adapter | Needs a client library and the Qdrant image |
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
left out of the index. Only one entity counts as relevant.

| Project | Questions | Words R@10 / MRR | Words, graph R@10 / MRR | Better/worse |
|---|---|---|---|---|
| walkdir | 51 | 0.294 / 0.083 | 0.353 / 0.148 | 7/4 |
| CIE itself | 167 | 0.425 / 0.152 | 0.395 / 0.185 | 15/20 |
| smallvec | 64 | 0.391 / 0.119 | 0.438 / 0.181 | 8/5 |

### Does graph expansion earn its place?

**Not as designed.** On the labelled tasks it makes results clearly worse. On documentation
questions the first right answer moves up in all three projects, but R@10 rises in two and
falls in the largest.

The cause on the labelled tasks is visible in the answers. Entities that nearly everything is
connected to, such as `WalkDir::new`, which most tests call, collect score from many
candidates. The graph list has the same weight as word search, so they push out good matches.

The constants were not changed after seeing this, since the same labels could not then show
whether the change helps. The proposal is to leave expansion out of `ContextForTask` unless a
caller asks for it, and to measure again with a real embedding model.
`ImpactOf`, `DependentsOf` and `Neighborhood` use the graph directly and are not affected.

### Limits of these numbers

- 27 labelled questions about one small project are few. They were written before the search
  code, but by its author.
- Word search does not know that "symbolic link" and `symlink` mean the same.
- Overall quality is low. These are baselines, not a claim that search is good.

## Other labelled queries

| Query | R@5 | R@10 |
|---|---|---|
| q01 to q04, symbol lookup | 0.50, 0.50, 0.25, 0.75 | the same |
| q07, q08, impact | 0.40, 0.33 | 0.60, 0.33 |
| q09, dependencies | 0.50 | 1.00 |
| q10, q11, renames | needs Phase 5 | |

Several labels also list related entities, such as the type of a method, which an exact lookup
does not return.
