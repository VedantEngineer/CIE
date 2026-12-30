# ADR 0020: Documents, chunks and search

- Status: Proposed (Phase 4)
- Date: 2026-12-30

## Context

Phase 4 adds documents and search. The architecture fixes the pipeline: chunks, dense and
sparse retrieval, reciprocal rank fusion, graph expansion, and a bundle that says why each
item is in it. It leaves open how documents are named, how links are read, how a chunk
relates to a revision, how the graph takes part in the ranking, and what CIE may assume about
an embedding model.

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

### Search by query type

There is no single ranking for every question:

| Query | Method |
|---|---|
| `ContextForTask` | Embedding model. Words, names and graph can be added on request. |
| `SymbolLookup`, `PathLookup` | Exact and similar names in PostgreSQL. No model takes part, so similarity of meaning can never displace an exact identifier. |
| `ImpactOf`, `DependentsOf`, `Neighborhood` | The graph only. |

- If several sources are requested for `ContextForTask`, their lists are merged by reciprocal
  rank fusion with `k = 60`. The graph list holds entities near the best candidates, scored by
  candidate score times 0.5 for each hop. These constants were fixed before the first
  measurement and are not tuned on the labels.
- Mixing is experimental. It becomes a default only if new questions show that it helps.
- An answer says why each item is in it, whether a limit cut it, how much of the revision was
  indexed (ADR 0019), and whether the embedding model took part.
- The graph model version becomes 3: an older index has no documents.

### Embedding contract

`EmbeddingProvider` in `cie-indexing` is all that CIE knows about a model:

| Part | Promise |
|---|---|
| `model()` | A name that changes whenever the vectors would: other weights, tokenizer or settings |
| `dimension()` | Length of every vector |
| `space()` | Identity of the vectors, `<model>:<dimension>` |
| `embed_documents(texts)` | One vector of length 1 for each text, in order |
| `embed_query(text)` | The same for a question, which some models encode differently |

- Nothing else about a model may appear outside its adapter. Prefixes for questions, the way
  a text becomes one vector, token limits, file formats and hardware belong to the adapter.
- The core compares vectors by cosine similarity. A model that needs another comparison does
  not fit this contract.
- The core checks the number and length of the vectors. It cannot check the other promises.
- An adapter is a crate that nothing may depend on (`depcheck` enforces this). A program
  chooses one when it starts, or none.

### Identity and compatibility

- Vectors of different spaces are never compared or mixed.
- `embedding_space` records the model name, dimension and state for each project. The vectors
  are stored under their space. `revision_space` records which revisions have all their
  vectors in which space.
- The chunk identifier contains the chunker version. Cutting files differently gives new
  chunks, which are embedded again.
- Words have a space of their own and do not depend on any model.

### Lifecycle

1. **First model.** The first model used in a project becomes active by itself.
2. **Indexing.** Only chunks without a vector in the space are embedded. A revision counts as
   embedded once all its chunks are.
3. **Changing the model** takes two deliberate steps:
   - `enable_model` allows the new model. Until then, indexing with it embeds nothing and
     says why, so a changed setting cannot start hours of work.
   - `activate_space` lets it answer, after the wanted revisions were indexed again. Until
     then the old model can go on answering.
4. **Progress.** `spaces` lists every model of a project, whether it is active, and how many
   of the searchable revisions it has embedded.
5. **Going back** is another `activate_space`, as long as the old vectors exist.
6. **Removing** the vectors of an old model is not built yet. It belongs to retention in
   Phase 5.

### Failure behaviour

| Situation | Result |
|---|---|
| No model is set up | Words and names answer; the answer says so |
| The model fails while indexing | The revision is searchable by words and names. The report holds the reason and how many chunks were embedded. The next run goes on from there. |
| The model or its vectors fail during a question | Words and names answer; the answer holds the reason |
| The revision has no vectors, or not all, of the active model | The same |
| The model in use is not the active one | The same |
| The model returns a wrong number or length of vectors | Treated as a failure; that group of vectors is not stored |

- A revision becomes `index_ready` when its words are stored. The model has no part in it.
- Falling back is never silent: `ContextBundle.embedding` is `not_requested`, `used`, or
  `unavailable` with a reason.
- If the word search itself fails, the question fails.

### Resource limits

- An adapter must bound its own memory, however many texts or callers there are.
- The core passes at most 64 texts in one call and stores the vectors after each call, so
  little work is lost.
- There is no time limit for one call yet. It belongs to the worker in Phase 6.

### Privacy

- An adapter that sends text to another computer must be enabled for each tenant. None exists.
- `cargo deny` rejects the usual HTTP clients (`hf-hub`, `reqwest`, `ureq`, `hyper`) in the
  build.

## First implementation: BGE-small

This section describes one adapter, `cie-local-embeddings`. Nothing here is part of the
contract.

- `bge-small-en-v1.5` (MIT), revision `5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`, 384
  dimensions, run by Candle on the processor. The files are downloaded by hand and are not in
  the repository.
- The model name contains a hash of the weights, tokenizer, configuration and question prefix.
- The vector of the first token stands for the text. Questions get the prefix the model was
  trained with. At most 512 tokens are read; the rest of a long chunk is ignored.
- Four texts are computed at a time, whoever asks, in the order of asking. Texts are cut at
  16 KB before they are split into tokens.
- **Dependency risk:** Candle needs `paste`, which is no longer maintained
  ([RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436.html)). It is a notice
  and not a known weakness, and the crate runs only while compiling. It stays inside this
  adapter. To be looked at again with each Candle update.

## Evidence

- `search_queries.json` holds more labelled task queries. They were written from the source
  before any search code existed, by the author of that code. That avoids fitting the labels
  to the results but not every bias.
- A second set needs no labels: the documentation of a function is the question, that function
  is the answer, and its documentation is left out of the index.
- The rule for keeping a model was fixed before measuring: words, names and the model together
  must beat words and names in R@10 by at least 0.05 on the labelled questions, without a loss
  on the documentation questions of the three projects taken together.

| R@10 | Questions | Words, names | Words, names, model | Model alone |
|---|---|---|---|---|
| Labelled | 27 | 0.360 | 0.571 | 0.637 |
| Documentation | 282 | 0.390 | 0.713 | 0.791 |

- Both conditions are met, and the project owner approved the adapter on 2026-12-30.
- That the model alone is best was seen in these same results, not predicted. The default for
  `ContextForTask` therefore needs confirmation on new questions.
- The first measurement of the documentation questions was wrong, because the questions had
  not been fully removed from the index. It was corrected before the approval; both conditions
  were met before and after.
- Each measurement is stored in `tests/benchmark/results` with the model and tokenizer hashes,
  chunking, hardware, code version and dataset hash. All numbers and the cost are in the
  [Phase 4 report](../phases/phase-4-report.md).

## Consequences

- Without a persistent `VectorStore`, words and vectors are lost when the program ends, and
  indexing is incremental only while it runs. The interface exists; Qdrant is deferred. This
  must be solved before production use, but does not affect the contract.
- The first index of a large repository takes hours on a processor.
- After migration 0008, revisions indexed for search before must be indexed again.

## Not decided here

The vector database, a larger model, a graphics card, and the weights for mixing sources.
