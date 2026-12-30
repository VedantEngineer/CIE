# ADR 0020: Documents, chunks and search

- Status: Proposed (Phase 4). Approved in principle on 2026-12-30; the amendments asked for
  are in this text, which waits for final acceptance.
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
| `ContextForTask` | Embedding model. Words, names and graph can be added on request. Words and names take over by themselves when the model cannot answer. |
| `SymbolLookup`, `PathLookup` | Exact and similar names in PostgreSQL. No model takes part, so similarity of meaning can never displace an exact identifier. |
| `ImpactOf`, `DependentsOf`, `Neighborhood` | The graph only. |

- Mixing sources for `ContextForTask` is experimental, and graph expansion happens only on
  request. Either becomes a default only if new questions show that it helps.
- An answer says why each item is in it, whether a limit cut it, how much of the revision was
  indexed (ADR 0019), and whether the embedding model took part.
- The graph model version becomes 3: an older index has no documents.

### Merging lists and graph expansion

Two different rules are used one after the other. Reciprocal rank fusion merges lists and
looks only at ranks. Graph expansion spreads scores along relationships, and only decides the
order within its own list.

1. Each requested text source (model, words, names) gives a list of entities, best first. A
   chunk stands for its entity.
2. The lists are merged: an entity gets `1 / (60 + rank)` from each list it is in, counted
   from rank 1.
3. If the graph is requested, the 10 best entities so far are the seeds, each with its merged
   score.
4. Graph candidates are the entities within 2 hops of a seed, over `CALLS`, `IMPORTS`,
   `TESTS` and `DOCUMENTS` in both directions, at the requested evidence grade or better. A
   candidate gets, from every seed that reaches it, the score of the seed times 0.5 for each
   hop of the shortest path. These are added up. A seed gives nothing to itself but can be
   reached from another seed.
5. The candidates are ordered by this score. From here on only their order counts.
6. That order is one more list, merged by the rule of step 2 into the scores of step 2.

- **Duplicates:** an entity counts once in each list, at its best rank. Later places do not
  take up a rank. Its gains from different lists are added.
- **Ties:** equal vector or word scores are ordered by chunk identifier, all others by entity
  key. The same index and question therefore give the same order.
- The constants were fixed before the first measurement and are not tuned on the labels.

### Embedding contract

`EmbeddingProvider` in `cie-indexing` is all that CIE knows about a model:

| Part | Promise |
|---|---|
| `model()` | A name that changes whenever any vector would (see below) |
| `dimension()` | Number of values in every vector |
| `space()` | Identity of the vectors, `<model>:<dimension>` |
| `embed_documents(texts)` | Exactly one vector of `dimension()` finite values for each text, in the same order, and whether the model read that text to its end |
| `embed_query(text)` | The same for one question, which some models encode differently |

`model()` must change with every setting that can change a vector, at least:

- weights, tokenizer and model configuration;
- how the outputs of the model become one vector (pooling);
- prefixes for questions and for texts;
- where a text is cut off, or how it is divided into windows;
- normalisation by the adapter, and numerical precision;
- the version of the adapter's own computation.

The core checks every vector before it is stored or compared. It refuses a wrong number of
vectors, a wrong number of values, NaN and infinity, and a vector of zeros, which has no
direction. A refusal is a failure of the model (see Failure behaviour), and the reason names
the vector. The core then brings every vector to Euclidean length 1, so an adapter need not.

- Nothing else about a model may appear outside its adapter. Prefixes for questions, the way
  a text becomes one vector, token limits, file formats and hardware belong to the adapter.
- The core compares vectors by cosine similarity. A model that needs another comparison does
  not fit this contract.
- The core cannot check the name. An adapter whose name misses a setting would mix vectors
  that do not belong together, so its settings and its name should come from one place.
- Core and library crates must not depend on embedding adapters, and adapters not on each
  other. Only a composition root, `cie-api` or `cie-worker`, may depend on an adapter, to
  provide the implementation. `depcheck` enforces this.
- The composition root chooses one model, or none. This is a boundary between CIE and
  models, not a system for loading plugins while a program runs. That would need its own
  decision.

### Texts that are cut off

- A model may read only the start of a long text. The adapter must say so for each text; the
  core knows nothing about tokens.
- `truncated_chunk` stores these chunks for each space. The report of indexing gives their
  number for the whole revision, also when nothing new was embedded, `truncated_chunks` lists
  them, and `spaces` counts them for the project.
- An answer says when the question itself was cut off.
- The end of such a chunk is still found by words. Smaller chunks would avoid the cut, but
  change what is measured, and are left for later.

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

If the model was to take part in `ContextForTask` but cannot, words and names answer
**automatically, also when the caller did not ask for them**. A failing model must not turn a
question that can be answered into a failed one. `ContextBundle.embedding` then says
`unavailable` and why, so a caller who does not want such an answer can refuse it. The graph
is not added by this. A caller who did not ask for the model gets exactly the sources asked
for.

| Situation | Result |
|---|---|
| No model is set up | Words and names answer; the answer says so |
| The model fails while indexing | The revision is searchable by words and names. The report holds the reason and how many chunks were embedded. The next run goes on from there. |
| The model or its vectors fail during a question | Words and names answer; the answer holds the reason |
| The revision has no vectors, or not all, of the active model | The same |
| The model in use is not the active one | The same |
| The model returns vectors that the core refuses | A failure of the model, as above; no vector of that call is stored or used |
| The vector store lost the vectors of a model, and nothing was found | Words and names answer; the answer holds the reason |
| The vector store lost the words, and nothing was found | The question fails with "not ready for search" until the revision is indexed again |

- A revision becomes `index_ready` when its words are stored. The model has no part in it.
- Falling back is never silent: `ContextBundle.embedding` is `not_requested`, `used`, or
  `unavailable` with a reason.
- If the word search itself fails, the question fails.
- A partly lost vector store is noticed only when nothing at all is found. A persistent store
  must bring its own check.

### Resource limits

- An adapter must bound the memory for computing for the whole process, not for each call:
  neither more texts, nor more callers, nor a second loaded copy may add to it. A shared
  semaphore or an equal mechanism is required. The weights of each loaded copy and the texts
  of waiting callers come on top.
- Work whose caller gave up keeps its place until it is done, so that the limit holds.
- Each adapter needs a test with many callers at once.
- The core passes at most 64 texts in one call and stores the vectors after each call, so
  little work is lost.
- There is no time limit for one call yet. It belongs to the worker in Phase 6.

### Privacy

- An adapter that sends text to another computer must be enabled for each tenant. None exists.
- The current adapter is local-only because its implementation has no network function: it
  reads three files and computes. This was reviewed in its code, and its tests give the same
  result on Linux without any network.
- As an additional guardrail, `cargo deny` rejects common HTTP clients (`hf-hub`, `reqwest`,
  `ureq`, `hyper`) in the build. This makes an accident unlikely. It does not prove that no
  code could open a connection.

## First implementation: BGE-small

This section describes one adapter, `cie-local-embeddings`. Nothing here is part of the
contract.

- `bge-small-en-v1.5` (MIT), revision `5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`, 384
  dimensions, run by Candle on the processor. The files are downloaded by hand and are not in
  the repository.
- The model name contains a hash over all settings of the list above. The same list is stored
  with each measurement, so the two cannot differ.
- The vector of the first token stands for the text. Questions get the prefix the model was
  trained with. At most 512 tokens and 16 KB of a text are read; longer texts are reported as
  cut off. In the measured projects this concerns
  2% to 7% of the chunks.
- One semaphore for the whole process lets four texts be computed at a time, in the order of
  asking. In the test, 16 callers at once needed 440 MB at most, and a single one 435 MB.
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
  indexing is incremental only while it runs. **A persistent vector store, Qdrant or another,
  is required before production use.** It is deferred and does not affect the contract.
- The measured quality justifies keeping the model. It does not make search ready for
  production.
- The first index of a large repository takes hours on a processor.
- After migration 0008, revisions indexed for search before must be indexed again.

## Not decided here

The vector database, a larger model, a graphics card, and the weights for mixing sources.
