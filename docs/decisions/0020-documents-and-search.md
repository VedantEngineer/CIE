# ADR 0020: Documents, chunks and search

- Status: Proposed (Phase 4)
- Date: 2026-12-30

## Context

Phase 4 adds documents and search. The architecture fixes the pipeline: chunks, dense and
sparse retrieval, reciprocal rank fusion, graph expansion, and a bundle that says why each
item is in it. It leaves open how documents are named, how links are read, how a chunk
relates to a revision, and how the graph takes part in the ranking.

## Decision

### Documents

- A Markdown file gives one `DocSection` for each heading, named `<path>#<heading> > <heading>`.
  Text before the first heading is `<path>`. A repeated heading path gets `~2`, `~3`. A
  plain text file is one section.
- The Markdown reader is our own. It needs headings, links, code spans and fences only, not
  rendering, and a small line reader keeps a large dependency away from untrusted input. It
  is behind `DocumentAdapter`, so a full parser can replace it.
- A documentation comment in code is one `DocSection`, named `<entity>#docs`. It documents
  its own entity with grade `Structural`, because the syntax tree shows it.
- Links from a section to code are `DOCUMENTS`:

| Signal | Grade |
|---|---|
| Path of a source file in a link, code span or fence | Declared |
| Link to a rustdoc page (`struct.A.html#method.b`) or to a Rust path, that names exactly one entity | Declared |
| Name with `::` in a code span or fence that names exactly one entity | Declared |
| Single name in a code span that names exactly one entity | Inferred |
| Path through a crate that leaves out modules, as after a re-export | Inferred |
| Any of these with 2 to 5 matches | Inferred, marked `ambiguous`, all matches kept |

- More than 5 matches say nothing and give no relationship. An absolute URL never names an
  entity of the project.

### Chunks

- A chunk is a span of one file. `ChunkId` is the hash of content hash, span and chunker
  version, so the same file content gives the same chunks at every path and revision.
- Code is cut along entities. An entity that contains others gives chunks only for the parts
  between them. A chunk above 2,000 bytes is split at line ends, preferring blank lines.
- The documentation comment of an item is part of the chunk of that item. Module comments
  and Markdown sections have their own chunks.
- The database stores no chunk text. It is read from the stored file content.
- Which chunks and entities belong to a revision is stored per revision, because the entity
  of a chunk depends on the path and package names, not only on the content.

### Search

- Candidates come from dense vectors, sparse vectors and exact names. On request the graph
  gives a fourth ranked list: entities near the best candidates, scored by candidate score times
  0.5 for each hop. All lists are merged by reciprocal rank fusion with `k = 60`.
- The graph as a list of its own can lift an entity that no text signal found. Adding a
  fraction of the neighbour's score could not, since fused scores are almost flat.
- These constants are fixed before the first measurement and are not tuned on the labels.
- A result says when a limit cut it and how much of the revision was indexed (ADR 0019).
- A revision becomes `index_ready` when its chunks and vectors are stored.
- The graph model version becomes 3: an older index has no documents.

### Measuring

- `search_queries.json` holds more labelled task queries. They were written from the source
  before any search code existed, by the author of that code. That avoids fitting the labels
  to the results but not every bias.
- A second set needs no labels: the documentation of a function is the query, that function
  is the answer, and its documentation is left out of the index.

## Embedding model: conditions (2026-12-30)

Set by the project owner before any model was measured:

- `bge-small-en-v1.5` is tried first. A larger model waits for its results, and Qdrant is
  deferred.
- Words, words with names, embeddings alone, and all three together are compared on the same
  questions: the 27 labelled ones and the documentation sets, unchanged.
- R@5, R@10, P@5, MRR, latency and memory are recorded.
- The model is kept only if it improves retrieval meaningfully.
- Graph expansion is opt-in for `ContextForTask` until a measurement justifies more.
- The model runs locally. No source code or vector leaves the computer.
- The model is one implementation of `EmbeddingProvider`, in an adapter crate. No other
  crate knows it. Search must also work with no model at all.

"Meaningfully" is fixed here, before measuring: words, names and embeddings together must
beat words and names in R@10 by at least 0.05 on the labelled questions, and must not lose
R@10 on the documentation questions of the three projects taken together.

### Result (2026-12-30)

Both conditions are met: R@10 rises from 0.360 to 0.571 on the labelled questions, and from
0.390 to 0.713 on the documentation questions. The
[Phase 4 report](../phases/phase-4-report.md) has all numbers and the cost.

The benchmark of the documentation questions was corrected during this measurement, before
the decision: the questions had not been fully removed from the index. The first condition
does not depend on it, and both were met before and after the correction.

## Not decided here

The vector database, and the weights of the candidate lists.
