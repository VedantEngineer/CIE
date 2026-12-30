# CIE Architecture Plan

> **Phase 0 amendment (approved).** Evidence grades are four **static** grades —
> `Inferred < Structural < Declared < Verified` — plus separate runtime/Operational
> evidence. Operational is not in the ordering: runtime relationships
> (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`) are selected by an explicit query
> option `runtime = Exclude (default) | Include | Only`, and never raise effective
> static grade. `min_grade` filters static grades only. **RFC 0001
> (`docs/rfc/0001-canonical-model.md`) is authoritative where this plan or
> `AGENTS.md` differs.**

## Purpose, scope and non-goals

CIE turns source code, technical documents and engineering evidence into a versioned, queryable model of a software system. Every relationship in that model carries the evidence that supports it.

CIE is an independent Rust platform with its own repository and release lifecycle. ASES and the monitoring system are its first two consumers. It deliberately knows nothing about agents, incidents or dashboards; those concepts belong to its consumers.

### In scope
- Importing repositories, IDE workspaces, technical documents and external evidence records.
- Extracting entities and relationships, each with provenance and an evidence grade.
- Hybrid retrieval (dense, keyword and symbol search) combined with graph traversal, pinned to a revision.
- Incremental, revision-aware updates for repositories that change continuously.
- A stable query API and a Rust SDK that works remotely or in-process.

### Out of scope for the first release
- A proprietary embedding model.
- A custom graph database.
- Multi-agent reasoning inside the engine.
- One microservice per crate.
- Monitoring-specific parsing or intelligence inside CIE.

## What the first consumers ask

| Consumer | Question CIE must help answer |
|---|---|
| ASES | What context does this coding task require? |
| Monitoring | Which source components are associated with this runtime behaviour? |
| Future security product | Which components depend on this vulnerable library? |

## Architectural principles

Ten principles govern every design choice below; when two designs conflict, the one that honours more of these wins.

| # | Principle | Consequence in the design |
|---|---|---|
| 1 | Canonical model first | All pipelines write the same four abstractions: Artifact, Entity, Relationship, Evidence. No consumer gets a private index. |
| 2 | Provenance on every claim | A relationship without evidence is rejected. An inferred relationship is never silently treated as verified. |
| 3 | Revision-aware from day one | Every fact and every query is scoped to a revision. There is no implicit latest. |
| 4 | Consumers own domain meaning | CIE stores repositories, files, symbols, relationships, documents, versions and evidence. Agents, incidents and dashboards live in adapters. |
| 5 | Replaceable backends | Tree-sitter, Qdrant and embedding models never appear in the model or the public API. |
| 6 | Modular monolith first | Independent crates with enforced dependency direction, deployed as two binaries. Split a crate out only on measured need. |
| 7 | Incremental by default | Unchanged content is never re-processed. A full rebuild is a recovery path, not the normal path. |
| 8 | Structural tenant isolation | Tenant scope is a required type in every storage call, not a filter someone remembers to add. |
| 9 | Deterministic indexing | The same revision, configuration and producer versions yield the same IDs and facts. |
| 10 | Stable responsibilities over speculation | Abstractions follow responsibilities that already exist. Hypothetical future requirements do not get traits yet. |

## System context and consumers

CIE sits between engineering inputs and its consumers, and consumers own the domain meaning. The monitoring adapter both queries CIE and writes runtime evidence back; ASES reads context and may record agent findings at inferred grade.

| Consumer | Uses CIE for | Owns outside CIE |
|---|---|---|
| ASES | Code understanding, impact analysis, agent context, debugging, refactoring | Agents, tasks, prompts |
| Monitoring | Source-to-telemetry mapping, dependency understanding, change correlation | Telemetry, incidents, dashboards |
| Future security product | Dependents of a vulnerable library | Vulnerability data, policy |

CIE knows about repositories, files, symbols, relationships, documents, versions and evidence. Anything beyond that belongs to a consumer.

## Canonical knowledge model

Everything CIE stores is an Artifact, Entity, Relationship or Evidence record, scoped to a tenant, a project and a revision. This model is the contract between every module, so it is specified before any indexing code is written.

| Abstraction | Meaning | Key fields |
|---|---|---|
| Artifact | A source file, document, configuration or external record | artifact ID, kind, URI, content hash, language or format, size |
| Entity | A function, class, module, service, test or other identifiable object | entity key, kind, qualified name, symbol ID, source span, signature, content hash, validity range |
| Relationship | A typed, directed connection between two entities | kind, source, target, attributes, validity range, evidence references |
| Evidence | The source and method that support a relationship or claim | method, grade, confidence, producer and version, revision, raw reference |

### Identity rules
- Artifacts are identified by content hash plus project-relative path. Identical bytes at two paths are two artifacts sharing one stored blob.
- Entities have a stable `EntityKey` derived from project, kind and qualified name, which includes the owning type and trait. The SCIP symbol and content hash are attributes, not part of the key (RFC 0002). Each revision range of an entity is a separate version row under the same key.
- Relationships are identified by kind, source key, target key and an optional qualifier such as a call-site span. Re-extraction merges evidence into the existing relationship rather than duplicating it.
- Renames and moves create a new entity key linked to the old one by a `SUPERSEDES` relationship at inferred grade. Identity across renames is an open question (see Risks).
- All IDs are typed newtypes in `cie-core` (`TenantId`, `ProjectId`, `RevisionId`, `ArtifactId`, `EntityKey`, `RelationshipId`, `EvidenceId`). Mixing them is a compile error.

### Entity kinds

The core defines `Repository`, `Package`, `Module`, `Type`, `Function`, `Test`, `ConfigKey`, `Service`, `DocSection`, `ExternalDependency` and `PackageVersion`. Domain extensions add namespaced kinds such as `monitoring.Operation`. The core treats extension kinds as opaque names with validated attributes.

### Reference shape

```rust
pub struct Entity {
    pub key: EntityKey,
    pub kind: EntityKind,
    pub name: String,
    pub qualified_name: String,
    pub symbol: Option<SymbolId>,
    pub location: Option<SourceSpan>,   // artifact + byte range
    pub signature: Option<String>,
    pub content_hash: Option<String>,
    pub valid: RevisionRange,
}

pub struct Relationship {
    pub id: RelationshipId,
    pub kind: RelationshipKind,
    pub source: EntityKey,
    pub target: EntityKey,
    pub attrs: Attributes,              // validated per kind
    pub valid: RevisionRange,
    pub evidence: Vec<EvidenceId>,      // never empty
}

pub struct Evidence {
    pub id: EvidenceId,
    pub method: EvidenceMethod,
    pub grade: EvidenceGrade,
    pub confidence: Option<f32>,
    pub producer: ProducerRef,          // name + version
    pub revision: RevisionId,
    pub reference: EvidenceRef,         // span, index record, model run or external record
}
```

The worked example from the product brief maps directly: in repository snapshot 42, the artifact `auth/service.rs` contains the entity `validate_credentials()`. That entity has a `CALLS` relationship to `create_session()`, backed by an evidence record from the semantic index.

## Relationship taxonomy, evidence grades and trust rules

CIE keeps static, declared and runtime facts in separate relationship kinds, and grades every fact by how it was established. This prevents a runtime guess from being read as a source-code fact.

### Relationship kinds

| Kind | Class | Meaning | Typical evidence |
|---|---|---|---|
| `CONTAINS` | Structural | Artifact to entity, or entity nesting | Syntax tree |
| `DEFINES`, `REFERENCES` | Semantic | Where a symbol is defined and used | Semantic index |
| `CALLS` | Semantic | Static call from one callable to another | Semantic index plus call-site syntax |
| `IMPLEMENTS`, `EXTENDS` | Semantic | Type relationships | Semantic index |
| `OVERRIDES` | Semantic | Method overrides or implements a trait or base-type method | Semantic index |
| `IMPORTS` | Structural | Module-level import | Syntax tree, resolved by semantic index |
| `DEPENDS_ON` | Architectural | Module, package or service dependency | Manifest, lockfile, semantic index, inference |
| `TESTS` | Structural | Test to subject under test | Naming and call analysis, inference |
| `DOCUMENTS` | Document | Doc section to code entity | Explicit reference, or similarity |
| `CONFIGURES` | Declared | Configuration key to the entity that reads it | Parsed config plus code reference |
| `SUPERSEDES` | Lineage | New entity key replaces an old one after a rename or move | Heuristic |
| `OBSERVED_IN` | Operational | Entity observed in an external runtime record | Runtime observation |
| `EXECUTED_AS` | Operational | Verified association between a code entity and a runtime operation | Runtime observation plus matching revision |
| `DEPLOYED_IN` | Operational | Source revision to deployment | Deployment record |

Targets of operational relationships are external-record entities defined by a domain extension. The core never interprets them.

### Evidence grades

| Grade | Produced by | Example |
|---|---|---|
| `Verified` | Compiler or semantic index resolution | A function call resolved to a single definition |
| `Structural` | Syntax-tree analysis | A method contained in a class |
| `Declared` | A manifest, lockfile or document states it | A dependency listed in `Cargo.toml` |
| `Inferred` | An LLM or heuristic | An architectural dependency between two services |
| `Operational` | Observed at runtime | A span attributed to a function at a known deployment revision |

`Declared` is a proposed addition to the four grades in the original brief, because manifests are neither compiler-verified nor guesses. It is listed as an open decision.

### Trust rules

1. A grade is never upgraded implicitly. Promotion requires a new evidence record from a stronger method.
2. A relationship can hold several evidence records. Its effective grade is the strongest one valid at the queried revision.
3. Every query has a minimum grade, by default structural. Inferred results are returned only when the caller asks for them (ADR 0018).
4. Every returned edge carries its grade and evidence references.
5. Operational evidence is time-bound. `EXECUTED_AS` requires an indexed Git revision that matches the deployment revision.
6. Evidence becomes invalid when its source revision is superseded and it has not been re-derived.
7. Each producer has a grade ceiling. External assertions, including agent-supplied ones, cannot exceed inferred unless the producer is a registered verifier.
8. LLM-inferred records store the model identifier, prompt version and an input hash, so they can be audited and recomputed.

## Rust workspace and crate architecture

CIE is a modular monolith: thirteen crates with stable interfaces, each independently testable, deployed as two binaries. A CI check over `cargo metadata` fails the build when a crate depends on a layer above it.

### Repository layout

```text
code-intelligence-engine/
  apps/        cie-api, cie-worker
  crates/      cie-core ... cie-sdk (13 crates)
  adapters/    languages, repositories, vector-stores,
               document-formats, domain-extensions
  migrations/
  tests/
  Cargo.toml
```

### Crate responsibilities

| Crate | Layer | Responsibility | Owns interface |
|---|---|---|---|
| `cie-core` | Foundation | Canonical data structures, typed IDs, revision references, error types. No I/O. | - |
| `cie-evidence` | Provenance | Evidence records, grades, producer identity, trust and promotion rules | - |
| `cie-ingestion` | Producers | Import repositories, workspaces and documents; build revision manifests; apply ignore rules | `SourceConnector` |
| `cie-parsing` | Producers | Syntax extraction and parse orchestration (tree caching, incremental edits, limits) | `LanguageAdapter` |
| `cie-semantic` | Producers | Symbol resolution and references | `SemanticProvider` |
| `cie-documents` | Producers | Document segmentation and document-to-code linking | `DocumentAdapter` |
| `cie-entities` | Derivation | Entity identification, normalization and stable keys | - |
| `cie-relationships` | Derivation | Relationship extraction, schema validation, deduplication | `DomainExtension` registry |
| `cie-graph` | Persistence | Graph persistence and bounded traversal | `GraphStore` |
| `cie-indexing` | Persistence | Chunking, embeddings, vector and lexical indexes | `EmbeddingProvider`, `VectorStore` |
| `cie-retrieval` | Sync + query | Query planning, fusion, graph expansion, context bundles | - |
| `cie-sync` | Sync + query | Change sets, incremental runs, revision lifecycle | - |
| `cie-sdk` | Entry points | Client interface with remote and in-process implementations | `CodeIntelligence` |

### Dependency rules
- Dependencies point downward only. The CI check enforces it.
- `cie-core` performs no I/O and keeps a minimal dependency set.
- Concrete technologies stay in designated places. Tree-sitter is confined to `cie-parsing` and language adapters. Qdrant clients and embedding SDKs live under `adapters/`. None of their types appear in `cie-core` or in any public API.
- `cie-retrieval` and `cie-sync` reach storage only through the `GraphStore`, `VectorStore` and `EmbeddingProvider` traits.
- `cie-api` and `cie-worker` are the only composition roots. They choose adapters and wire them at startup; no other crate may depend on an adapter.
- `cie-sdk` re-exports public model and query types only. Storage types never leak through it.

## Data architecture

PostgreSQL is the system of record, object storage holds file contents, and the vector index is a derived store that can always be rebuilt. This keeps the graph and its history in one transactional place while the retrieval backend stays replaceable.

### Stores and their roles

| Store | Holds | Source of truth? |
|---|---|---|
| PostgreSQL | Tenants, projects, revisions, artifact metadata, entities, relationships, evidence, chunk metadata, job queue | Yes |
| Object storage (S3-compatible) | Artifact contents keyed by content hash | Yes |
| Vector store (Qdrant first) | Dense and sparse vectors per chunk, with filterable payload | No, rebuildable |

The job queue lives in PostgreSQL (`FOR UPDATE SKIP LOCKED`), so the first deployment needs no separate broker.

### Logical schema

| Table group | Purpose |
|---|---|
| `tenant`, `project`, `repository` | Ownership and isolation boundaries. `tenant_id` leads every primary key. |
| `revision` | One row per workspace, Git or deployment revision: kind, parent, base revision, Git SHA, status, readiness flags. |
| `revision_manifest` | Path to content-hash mapping per revision, stored as a delta against the base revision. |
| `artifact`, `artifact_blob` | Artifact metadata and the pointer to its stored content. |
| `entity`, `entity_version` | Stable entity keys and their per-revision-range attributes. |
| `relationship`, `relationship_version` | Typed edges with validity ranges. |
| `evidence` | Provenance records referenced by relationships. |
| `chunk`, `embedding_space` | Retrieval chunks and the embedding model and dimension each vector belongs to. |
| `index_job`, `index_state` | Queue entries and per-stage progress per revision. |

### Two kinds of facts

The key storage decision is how facts are shared across revisions.

- **Artifact-local facts** (syntax entities, containment, chunks) depend only on one file's bytes and the producer version. They are keyed by content hash and shared by every revision that contains that file.
- **Cross-artifact facts** (resolved calls, references, dependencies) depend on several files. They are stored with a validity range over revisions and recomputed only for the affected subgraph when something changes.

A workspace revision is a base Git revision plus an overlay of changed artifacts. Queries on it read the overlay first and fall back to base facts for unchanged files.

### Graph storage and traversal

The graph is stored relationally and traversed with bounded recursive queries (depth limit, per-hop fan-out cap, timeout). A custom graph database is out of scope. Adjacency caching or a dedicated graph engine is considered only if the benchmark shows traversal cost that PostgreSQL cannot meet.

### Vector backend

The `VectorStore` trait covers upsert, delete by filter and hybrid query (dense plus sparse). Qdrant is the first implementation because its multi-stage queries support combining dense and sparse retrieval. Each vector point carries tenant, project, artifact, entity and chunk-hash payload.

Revision scoping works in two ways. Heads of tracked refs use a payload flag updated incrementally. Historical revisions over-fetch candidates and filter them against the revision manifest in PostgreSQL. The cost of the second path is validated early in the benchmark.

### Keyword and symbol search

Exact symbol and path lookup uses PostgreSQL B-tree and trigram indexes. Keyword relevance uses sparse vectors in the vector backend. A separate lexical engine such as Tantivy stays an alternative if sparse retrieval underperforms on identifiers.

## Ingestion and parsing pipeline

Every revision flows through the same stages, and content already indexed under the same hash skips parsing entirely. Facts are persisted stage by stage so readiness can advance before the whole run ends.

### Stages

| Stage | What happens | Output |
|---|---|---|
| Connect | A `SourceConnector` reads a repository, filesystem or IDE workspace and yields a change set | Raw artifacts and change events |
| Snapshot | Create the revision, build the path-to-hash manifest as a delta against the base revision, apply ignore and size rules | Revision and manifest |
| Hash check | Look up each content hash; reuse artifact-local facts for hashes already indexed | Reuse list and parse list |
| Parse | A `LanguageAdapter` parses the file and extracts entities and structural relationships | `ExtractionBatch` at structural grade |
| Resolve | A `SemanticProvider` adds definitions and references; cross-artifact relationships are computed for the affected set | Relationships at verified grade |
| Derive and validate | `cie-entities` normalizes keys; `cie-relationships` validates and deduplicates; evidence is attached | Validated facts |
| Persist and index | Facts are written transactionally; chunks are produced, embedded and indexed | Graph rows and vectors |
| Mark ready | Readiness flags advance | Queryable revision |

Readiness maps onto the stages: `syntax_ready` after structural facts persist, `semantic_ready` after resolved relationships persist, and `index_ready` after chunks are searchable.

### Parsing behaviour
- **Error tolerant.** Tree-sitter returns a tree even for broken code, which matters in an IDE where files are often mid-edit. Entities taken from a tree with errors are flagged as degraded, and relationships derived from them stay at structural grade.
- **Resource bounded.** Per-file size, time and memory limits apply. A file that exceeds them is recorded as skipped with a reason and does not fail the revision.
- **Classified before parsing.** Ignore rules, vendored directories, generated code and binary files are classified at snapshot time. Generated code can be indexed with a `generated` label and excluded from default retrieval.
- **Deterministic.** Stages sort their inputs and use stable hashing, so a rerun reproduces identical IDs.
- **Failure isolated.** One failing file marks the revision partial with per-file errors instead of failing the whole run.

## Semantic analysis and relationship extraction

Syntax alone cannot tell which function a call targets, so CIE adds a semantic pass and records how reliable each resolved relationship is. The pass is pluggable per language through the `SemanticProvider` interface.

### Semantic providers
1. **SCIP indexes first.** SCIP gives standardized symbol definitions and references across supported languages. CIE ingests the index files produced by language indexers and maps each SCIP symbol to an `EntityKey`.
2. **LSP as a fallback.** Languages without a usable SCIP indexer are queried through a language server on demand. This path is slower and stateful, so it is limited to the files a request needs.
3. **Compiler information** is a later provider for languages where it is richer than the index.

Indexers run as sandboxed subprocesses launched by `cie-worker`, with CPU, memory and wall-clock limits. This keeps non-Rust toolchains outside the Rust process.

### Deriving relationships
- **CALLS.** SCIP records references, not call semantics. CIE combines a semantic reference to a callable symbol with a syntactic check that the occurrence sits in call position. The result is verified grade.
- **REFERENCES, DEFINES, IMPLEMENTS, EXTENDS.** Taken directly from the semantic index at verified grade.
- **CONTAINS, IMPORTS.** Taken from the syntax tree at structural grade, upgraded when the semantic index resolves the target.
- **DEPENDS_ON.** Parsed from manifests and lockfiles (for example `Cargo.toml` and `package.json`) at declared grade. The logical package, its resolved version and the declaration in a manifest are separate entities (`Package`, `PackageVersion`, `ExternalDependency`; see ADR 0018), which also serves the future security consumer.
- **TESTS.** Derived from test-entity detection and call analysis, with name-based matches kept at inferred grade.

### When resolution fails

Dynamic dispatch, reflection and macros often leave a call unresolved. CIE then emits candidate edges at inferred grade with an `ambiguous` attribute and never picks one silently. Consumers that need certainty filter by minimum grade and see the gap.

### Optional inference

Architectural relationships such as service boundaries may need model assistance. This runs behind an `InferenceProvider` interface and a feature flag, off by default. Its output is always inferred grade, with the model, prompt version and input hash recorded. CIE does not train or host models.

### Validation before persistence

Before a relationship reaches storage, `cie-relationships` checks that:
- Both endpoints exist at the target revision.
- The endpoint entity kinds are allowed for that relationship kind.
- At least one evidence record is attached and within the producer's grade ceiling.
- Duplicates are merged on kind, source, target and qualifier, with evidence appended.

## Document intelligence

Documents are first-class artifacts, versioned and linked to code the same way source files are. Phase 4 delivers Markdown and plain text; richer formats follow the same `DocumentAdapter` interface.

### Processing
1. Parse the document into a heading tree through a `DocumentAdapter`.
2. Segment it along headings. Each section becomes a `DocSection` entity with a source span, so it can be cited and versioned.
3. Chunk sections for retrieval, prefixing each chunk with its heading path so a paragraph keeps its context.
4. Link sections to code entities by creating `DOCUMENTS` relationships.

### How documents link to code

| Signal | Resulting grade |
|---|---|
| A path or qualified name in a link, code span or fence that resolves to exactly one entity | Declared |
| A bare identifier that matches one entity in the project | Inferred, with the match recorded |
| Embedding similarity between a section and an entity | Inferred, with the score recorded |

Ambiguous matches are stored as candidates and flagged, not resolved by guesswork.

### Candidate document types
- Markdown documentation and READMEs.
- Architecture decision records and runbooks.
- API specifications such as OpenAPI, added as a domain extension that creates endpoint entities.
- Doc comments and docstrings, which arrive through source parsing rather than a document adapter.

### Untrusted content

Documents and code comments are untrusted text. CIE stores them with provenance and never executes or interprets instructions inside them. Consumers that pass retrieved text to a language model, such as ASES, must treat it as data and apply their own injection defences.

## Indexing and hybrid retrieval

Retrieval combines three search signals with graph traversal, and every result explains why it was included. This is how CIE answers a question like "what context does this task need" without returning an unexplained pile of similar text.

### Chunking and embeddings
- Code is chunked along entity boundaries. Each chunk carries its signature, container path and doc comment. Oversized entities are split on syntax boundaries.
- A `ChunkId` is a hash of content hash, span and chunker version, so unchanged chunks are never re-embedded.
- The `EmbeddingProvider` interface records model identifier and dimension per `embedding_space`. Vectors from different models are never mixed. A model change creates a new space that is filled in the background and switched over atomically.

### Retrieval pipeline
1. **Resolve scope.** Tenant, project and revision are fixed at the start of the query.
2. **Plan.** The query planner picks a strategy by query type (table below).
3. **Generate candidates.** Dense, sparse and symbol lookups run in parallel.
4. **Fuse.** Candidate lists are merged with reciprocal rank fusion.
5. **Expand through the graph.** From the top entities, traverse chosen relationship kinds to a bounded depth, filtered by minimum evidence grade, with scores decaying per hop.
6. **Budget and package.** Overlapping spans are merged, an optional reranker runs, and the result is trimmed to the requested size.

Each item in the returned `ContextBundle` carries the entity, artifact span, text, the reason it was included (match score or graph path), its evidence summary and the resolved revision. Results report `truncated` when depth, fan-out or time limits cut the traversal.

### Query types

| Query | Typical caller | Strategy |
|---|---|---|
| `ContextForTask` | ASES | Hybrid search, then expand over `CALLS`, `IMPORTS`, `TESTS` and `DOCUMENTS`, then budget |
| `SymbolLookup`, `PathLookup` | Monitoring, ASES | Exact lookup through symbol and path indexes |
| `Neighborhood` | Any | Bounded traversal from an entity over chosen kinds |
| `ImpactOf` | ASES, security | Reverse traversal over `CALLS`, `REFERENCES` and `DEPENDS_ON` |
| `DependentsOf` | Security | Reverse `DEPENDS_ON` from a `PackageVersion`, or from every version of a `Package` |
| `ChangesBetween` | Monitoring, ASES | Entity and relationship difference between two revisions |

The API stays domain-neutral. The monitoring adapter turns runtime attributes into `SymbolLookup` and `PathLookup` calls; CIE never sees the word incident.

## Versioning and incremental indexing

CIE tracks three different revisions of the same project and never lets a query mix them. The online IDE makes this essential: a user can edit a function while the deployed service still runs the previous commit.

### Three revision kinds

| Revision | Represents | Written by | Lifetime |
|---|---|---|---|
| Workspace | Latest edits, including uncommitted changes | The IDE or workspace connector | Short-lived, compacted by retention policy |
| Git | A committed repository snapshot | Repository connector | Immutable, retained by policy |
| Deployment | The code actually running in an environment | CI or the monitoring adapter | Interval record pointing at a Git revision |

A deployment revision is not a new code snapshot. It records that a specific Git revision ran in a named environment and service during a time window. That record produces `DEPLOYED_IN` relationships.

### Query rules
1. Every query carries a `RevisionRef`: `workspace:<id>`, `git:<sha>` or `deployment:<environment>/<service>`.
2. The reference is resolved to a concrete revision ID once, at the start of the query, so a multi-step retrieval reads one consistent snapshot.
3. There is no implicit latest inside a query. Callers that want head ask for it by name.
4. Every response echoes the resolved revision and the index readiness level.
5. Workspace queries fall back to base Git facts for artifacts the workspace has not changed.

### Project state

Each project tracks its repository identity, current Git commit, current workspace revision, indexed snapshots, entity and relationship versions, and indexing status per stage.

### Incremental algorithm

A change set drives every update, whether it comes from a commit, a push or an IDE save.

1. Diff the new manifest against the base revision to find added, changed and removed artifacts.
2. Reuse stored facts for any artifact whose content hash is already indexed.
3. Re-parse only changed artifacts. Tree-sitter incremental parsing is used when edit ranges are known; otherwise the single file is parsed fresh.
4. Compute the affected set: entities whose definitions changed, plus their reverse dependencies. Go one hop for body-only changes and transitively when a signature changed.
5. Re-resolve cross-artifact relationships only for the affected set.
6. Re-chunk and re-embed only chunks whose hash changed, and tombstone removed ones.
7. Commit the revision atomically and publish a change event listing changed entities.

### Staged readiness

A revision becomes queryable in stages: `syntax_ready`, then `semantic_ready`, then `index_ready`. Retrieval states which level a result reflects, so an IDE can use syntax-level answers within moments of an edit while deeper results catch up.

Edit storms are handled by debouncing keystroke-level changes, indexing on pause or save, and allowing one active indexing run per workspace lineage. Semantic and embedding stages run on save or explicit request.

### Retention

Workspace revisions are compacted after a retention window. Content-hash facts are garbage-collected by reference count once no retained revision uses them.

## Extension and adapter interfaces

CIE defines interfaces around the responsibilities that already exist and implements each technology behind one of them. Replacing Qdrant or Tree-sitter then never touches the entity model or the retrieval API.

### Extension points

| Interface | Responsibility | First implementations |
|---|---|---|
| `SourceConnector` | Read repositories, filesystems and IDE workspaces; stream change sets | Git, local filesystem, IDE workspace |
| `LanguageAdapter` | Extract entities and structural relationships | Rust first, then languages the consumers need |
| `SemanticProvider` | Provide symbol definitions and references | SCIP ingestion, LSP fallback |
| `DocumentAdapter` | Parse documents into section trees | Markdown, plain text |
| `EmbeddingProvider` | Turn text into vectors | One model chosen by benchmark |
| `VectorStore` | Hybrid vector storage and query | Qdrant, plus an in-memory test store |
| `GraphStore` | Persist and traverse the graph | PostgreSQL |
| `DomainExtension` | Register namespaced kinds, validators and external-evidence ingestion | Monitoring |
| `InferenceProvider` | Optional model-assisted inference | None in the first release |

These are architectural commitments, not a requirement to build all of them at once. Each trait is created in the phase that first needs it.

### Sketches

```rust
pub struct ExtractionBatch {
    pub entities: Vec<Entity>,
    pub relationships: Vec<Relationship>,
    pub evidence: Vec<Evidence>,
}

pub trait LanguageAdapter: Send + Sync {
    fn id(&self) -> ProducerRef;               // name + version, stored in evidence
    fn supported_languages(&self) -> Vec<Language>;
    fn capabilities(&self) -> AdapterCapabilities;

    fn extract(
        &self,
        source: &SourceArtifact,
        ctx: &ExtractionContext,
    ) -> Result<ExtractionBatch, AdapterError>;
}

pub trait VectorStore: Send + Sync {
    async fn upsert(&self, scope: &TenantScope, points: Vec<ChunkPoint>) -> Result<()>;
    async fn delete(&self, scope: &TenantScope, filter: PointFilter) -> Result<()>;
    async fn query(&self, scope: &TenantScope, q: HybridQuery) -> Result<Vec<Hit>>;
}

pub trait DomainExtension: Send + Sync {
    fn namespace(&self) -> &str;
    fn entity_kinds(&self) -> Vec<KindSpec>;
    fn relationship_kinds(&self) -> Vec<RelationshipSpec>;
    fn grade_ceiling(&self) -> EvidenceGrade;
}
```

### Design rules
- **Adapters return batches, not writes.** An adapter produces an `ExtractionBatch`. The core validates it and persists it, so no adapter can bypass evidence rules.
- **Capabilities are declared.** An adapter states whether it supports incremental extraction and which grades it can emit.
- **Producer identity is recorded.** Every evidence record stores the adapter name and version, so a bug can be traced and its output recomputed.
- **Static registration.** Adapters are compiled in and wired at startup. Dynamic plugin loading is deferred because a stable plugin ABI is a large cost with no current consumer.
- **Shared conformance suite.** Every adapter implementation passes the same tests: golden fixtures, determinism and evidence-grade checks.
- **Dispatch.** Traits that need dynamic dispatch use `async-trait` or enum dispatch, because native async trait methods are not object-safe.
- **Tenant scope is mandatory.** Storage traits take a `TenantScope`, so cross-tenant access does not compile.

## Consumer integrations

Each consumer translates its own concepts into CIE's neutral queries and evidence, and CIE stays unaware of what the consumer is. Consumer adapters live in the consumer's repository and talk to CIE only through `cie-sdk`. Only the small domain extension that must run inside CIE (namespaced kinds and validators) is registered with the engine.

### ASES adapter

ASES needs code understanding, impact analysis, agent context, debugging and refactoring support.

| ASES need | CIE capability |
|---|---|
| Context for a coding task | `ContextForTask` with a size budget and optional anchor entities |
| What a change may break | `ImpactOf` with a minimum evidence grade |
| Where a symbol is used | `SymbolLookup` and `Neighborhood` |
| Keeping agent context fresh | Change events listing entities that changed in a revision |
| Recording agent findings | External assertions, capped at inferred grade, tagged with the agent's producer identity |

Agent concepts, task state and prompts stay inside ASES. CIE returns evidence-graded context and ASES decides what to do with it.

### Monitoring adapter

The monitoring system needs source-to-telemetry mapping, dependency understanding, incident investigation and change correlation. CIE provides the static model, and the adapter contributes runtime evidence.

CIE stores references to runtime records and distilled observations. Raw traces, metrics and logs stay in the monitoring store.

| Signal | Available when | Relationship produced | Grade |
|---|---|---|---|
| Span carries code attributes such as `code.file.path` and `code.function.name`, plus build revision metadata | Instrumentation emits them | `EXECUTED_AS` | Operational, only if the revision matches an indexed Git revision and the symbol resolves uniquely |
| Service identity plus deployed revision | Deployment metadata exists | `DEPLOYED_IN` | Operational |
| Service-level observation only, such as eBPF | No source attributes | `OBSERVED_IN` at service level | Operational |
| Name or path match without revision evidence | Partial attributes | `OBSERVED_IN` candidates, marked ambiguous | Inferred |

Service-level eBPF observations do not tell us which function executed. They are never promoted to `EXECUTED_AS` without instrumentation, revision metadata or corroborating evidence. Corroboration rules live in the monitoring adapter and are recorded as new evidence.

**Slow authentication example.** When monitoring observes a slow authentication operation, the adapter can ask CIE for:
1. The source function responsible, when attributes and revision allow a unique match.
2. The functions that function calls.
3. Database and service dependencies.
4. Related configuration.
5. Relevant tests.
6. Source changes between the previous and current deployment revisions (`ChangesBetween`).

Incident, alert and dashboard concepts remain in the monitoring system.

### Future consumers

A security product would use `DependentsOf` over `PackageVersion` entities. A second consumer such as monitoring is the test of whether the abstractions are truly reusable; any need that forces monitoring concepts into the core is a design defect to fix.

## API and SDK design

CIE exposes one versioned HTTP/JSON API and a Rust SDK that implements the same interface remotely or in-process. HTTP/JSON with an OpenAPI description is chosen first because non-Rust consumers can use it directly. gRPC remains an option if streaming needs outgrow server-sent events.

### One interface, two implementations

The SDK defines a `CodeIntelligence` trait. `RemoteClient` implements it over HTTP. `LocalEngine` implements it by running the engine inside the caller's process, which makes tests and local development simple and keeps the modular monolith honest.

### Resource groups

| Group | Purpose |
|---|---|
| Projects and sources | Register repositories, workspaces and document sources |
| Revisions and indexing | Create revisions, submit change sets, read readiness and job status |
| Queries | `SymbolLookup`, `PathLookup`, `Search`, `ContextForTask`, `Neighborhood`, `ImpactOf`, `DependentsOf`, `ChangesBetween` |
| Evidence and assertions | Ingest external evidence and relationship assertions with producer identity |
| Events | Server-sent stream of revision-ready and entities-changed events |
| Administration | Re-index, backfill, embedding-space migration, retention |

### Conventions
- Tenant scope comes from the authenticated token, never from a request field.
- Revision is required or defaults to a named ref. Responses always echo the resolved revision and readiness level.
- Evidence grade is returned on every edge. Queries accept a minimum grade.
- Pagination uses opaque cursors.
- Writes accept idempotency keys, so retried ingestion is safe.
- Errors use stable machine-readable codes.
- Versioning: `/v1` paths. Within a major version only additive changes are allowed.

### What the SDK hides

Storage types, vector-store details and internal IDs of derived rows never appear in SDK types. Consumers see entities, relationships, evidence, revisions and bundles, which is what lets backends change underneath.

## Security, tenancy and privacy

CIE holds customers' source code, so isolation is built into types and storage rather than added as query filters. A cross-tenant retrieval is a release-blocking failure.

### Tenant isolation
- **Type-level scoping.** Every storage trait takes a `TenantScope`. Code that lacks one does not compile.
- **Database.** `tenant_id` leads every primary key and index. PostgreSQL row-level security is enabled as a second layer.
- **Vector store.** The `VectorStore` wrapper injects a mandatory tenant filter into every query. Tenants with stricter needs can get a dedicated collection.
- **Object storage.** Keys are prefixed by tenant, and credentials are scoped accordingly.
- **Verification.** Cross-tenant retrieval tests run in CI and gate every release.

### Authentication and authorization

Service tokens identify the tenant, the consumer and the producer identity. Roles are reader, writer and administrator per project. Producer scopes carry the evidence-grade ceiling, so an external producer cannot assert verified facts.

### Confidentiality of source code
- **Secrets in repositories.** Ingestion skips configured paths such as environment files and scans content for high-entropy secrets. Flagged artifacts are excluded from embedding and from retrieval results.
- **Embedding providers.** Sending code to a hosted embedding model is data egress. The provider is a per-tenant setting, and a local model is supported through the same interface.
- **Sensitivity labels.** Artifacts carry a label that retrieval and export respect.

### Hardening the pipeline
- Parsers and indexers process untrusted input. Each runs under size, time and memory limits, with subprocess isolation for external indexers.
- Parsing and extraction crates are fuzzed.
- Crates forbid `unsafe` except in thin FFI wrappers.
- Dependencies are checked in CI with `cargo-deny` and `cargo-audit`.

### Audit, retention and deletion

Queries and ingestion events are logged with tenant, project, revision and caller. Deleting a project removes its blobs, graph rows and vector points, and a test verifies that no residue remains.

## Deployment, scaling and observability

CIE ships as two binaries built from one workspace: a stateless `cie-api` and a queue-driven `cie-worker`. Both depend on PostgreSQL, object storage and a vector store. A single-process embedded mode covers local development and tests.

### Job model
- Indexing work is a graph of idempotent stage jobs per revision, keyed by project, revision, stage and producer version.
- Jobs live in a PostgreSQL queue. Failures retry with backoff and then move to a dead-letter state with a recorded reason.
- Scheduling is fair across tenants, with per-tenant concurrency limits, so one large repository cannot starve the rest.
- Each stage checkpoints, so a restart resumes instead of redoing the whole run.

### Scaling pressures

| Pressure | Mechanism |
|---|---|
| Large initial index | Per-file stages fan out across a worker pool with bounded memory and checkpoints |
| High edit rate in the IDE | Debouncing and one active run per workspace lineage |
| Query load | More `cie-api` replicas, PostgreSQL read replicas, vector store scaling |
| Many tenants | Quotas, fair scheduling, optional dedicated vector collections |
| Non-Rust language tooling | Indexers run as sandboxed subprocesses or sidecars behind `SemanticProvider` |

### When to split the monolith

The crate boundaries are already enforced, so a split is a deployment change rather than a rewrite. A crate moves into its own service only when measurement shows contention that separate binaries do not solve, for example retrieval latency suffering from indexing load on shared storage.

### Observability

CIE emits structured logs, traces (`tracing` with OpenTelemetry export) and metrics, all tagged with tenant, project and revision. The monitoring product can observe CIE itself.

- Queue depth and job age per stage.
- Index lag: time from revision creation to each readiness level.
- Stage duration against revision size.
- Retrieval latency broken down by candidate generation, fusion, expansion and packaging.
- Embedding volume and cost per tenant.
- Distribution of relationship evidence grades per project.
- Optional per-query explain traces for debugging retrieval quality.

### Recovery and migration

PostgreSQL and object storage are backed up as the source of truth. The vector store is rebuilt from them, and the rebuild runbook is tested. Schema migrations live in `migrations/` and follow expand-then-contract. A change to the model or to a producer version triggers a planned re-index, recorded per project.

## Quality, testing and benchmarks

Successful indexing is not the success criterion; measured correctness is. A small, manually verified benchmark repository exists before any model or index is optimized, and every later change is judged against it.

### Acceptance metrics

| Metric | What it evaluates | Ground truth | Release gate |
|---|---|---|---|
| Entity extraction accuracy | Were the correct functions, types and modules identified? | Hand-labelled entity list per benchmark repository | No regression beyond a tolerance set after the first baseline |
| Relationship precision | Are extracted relationships valid, per evidence grade? | Hand-verified sample of edges | Verified-grade precision tracked separately from inferred |
| Retrieval Recall@K | Did retrieval return the relevant code and documents? | Labelled queries with relevant entities | No regression against baseline |
| Retrieval precision | How much returned material is relevant? | Same labelled queries | No regression against baseline |
| Revision consistency | Does every result come from the requested revision? | Multi-revision fixtures | 100% |
| Incremental indexing latency | How quickly are edits reflected, per readiness level? | Timed edit scenarios | Budgets set after baseline |
| Tenant isolation | Can one tenant ever retrieve another's data? | Adversarial cross-tenant tests | 100% |

Numeric targets are set from the first measured baseline rather than guessed now.

### Benchmark repository

The benchmark starts with one small repository in the first implemented language, labelled by hand with entities, relationships and their expected grades, plus a set of retrieval queries with known relevant results. It grows to cover each additional language and to include revisions, renames and ambiguous calls. Ground truth is versioned in `tests/` alongside the code.

### Test layers
- Unit and property tests per crate, including determinism of IDs and revision-range invariants.
- Golden tests for each adapter against fixture repositories, run by the shared conformance suite.
- Fuzzing of parsers and extractors.
- Integration tests with an ephemeral PostgreSQL instance and an in-memory vector store.
- **Incremental equals full.** Indexing revision N incrementally must produce exactly the facts a full index of N produces. This single invariant catches most incremental-indexing bugs.
- **Ablations.** Retrieval is measured with and without graph expansion, and with each candidate source disabled, so every component proves its value.
- Tenant isolation tests in the release pipeline.

### Feedback loop

Once consumers run in production, wrong or missing results reported by ASES and monitoring become new labelled cases in the benchmark.

## Phased roadmap with exit criteria

Each phase ends when its exit criterion is measured, not when the code exists. Two gates separate the foundation, the intelligence layer and the consumer integrations.

### How to execute it
- **Thin vertical slice first.** Through phases 1 to 5, take Rust from ingestion to retrieval end to end before adding languages or document formats.
- **Benchmark in every phase.** The benchmark repository is created in phase 0 and extended each phase, never left to the end.
- **Traits on demand.** Each interface is created in the phase that first needs it.
- **Overlap late.** Phases 7 and 8 can run in parallel once phase 6 freezes the v1 API.
- **Phase review.** Each phase closes with a review against the acceptance metrics.

### Where each phase lands

| Phase | Deliverable | Where the work lands |
|---|---|---|
| 0 | Canonical knowledge model and architecture specification | `cie-core`, `cie-evidence` design, benchmark selection |
| 1 | Repository ingestion and artifact management | `cie-ingestion`, revision and artifact tables |
| 2 | AST parsing and entity extraction | `cie-parsing`, `cie-entities`, graph persistence in `cie-graph` |
| 3 | Semantic relationships and dependency graph | `cie-semantic`, `cie-relationships`, graph traversal |
| 4 | Documentation indexing and hybrid retrieval | `cie-documents`, `cie-indexing`, `cie-retrieval` |
| 5 | Incremental indexing and version management | `cie-sync` |
| 6 | Retrieval API and Rust SDK | `cie-api`, `cie-worker`, `cie-sdk` |
| 7 | Monitoring integration adapter | Monitoring domain extension and the adapter in the monitoring repository |
| 8 | ASES agent integration | ASES adapter in the ASES repository |

## Risks, open questions and decisions to freeze

Seven decisions are frozen now because every later module depends on them; the biggest risks are identity across renames, uneven semantic coverage and over-claiming runtime links.

### Decisions to freeze

| Decision | Revisit when |
|---|---|
| Independent, reusable engine with its own repository | A consumer needs something that cannot be expressed through the neutral API |
| Rust modular monolith | Measured contention that separate binaries do not resolve |
| Canonical, versioned knowledge model | Never without an RFC; this is the contract between modules |
| PostgreSQL plus a replaceable vector backend | Benchmarks show a hard limit on traversal or hybrid retrieval |
| Tree-sitter plus semantic adapters | A language where this pair cannot reach acceptable accuracy |
| Hybrid retrieval plus graph traversal | Ablations show graph expansion adds no value |
| Domain-specific extensions instead of domain logic in the core | A domain need repeats across several consumers |

### Not building yet
- A proprietary embedding model.
- A custom graph database.
- A complex multi-agent reasoning system inside CIE.
- Numerous microservices.
- A monitoring-specific intelligence pipeline inside CIE.

### Risks

| Risk | Impact | Mitigation |
|---|---|---|
| Entity identity breaks across renames and moves | History and impact analysis lose continuity | `SUPERSEDES` lineage at inferred grade, benchmark cases for renames, explicit open decision below |
| Semantic coverage varies by language | Graph precision differs per language | Per-language capability matrix and grades that make gaps visible |
| Recursive graph queries too slow at depth | Retrieval latency | Early traversal benchmark, adjacency caching, a dedicated graph engine only on evidence |
| Revision-scoped vector filtering is costly | Slow historical queries | Head-flag fast path, early measurement of over-fetch cost |
| Embedding cost and model churn | Spend and re-index time | Chunk-hash reuse, versioned embedding spaces, background migration |
| Edit storms from the online IDE | Index lag and wasted compute | Debouncing, one run per workspace lineage, staged readiness |
| Runtime links over-claim | Wrong incident or impact conclusions | Separate relationship kinds, grade ceilings, revision matching rules |
| Consumer concepts leak into the core | The engine stops being reusable | Review checklist, domain extensions, the monitoring consumer as design test |
| Cross-tenant leakage | Severe confidentiality breach | Type-level scoping, row-level security, release-gating tests |
| LLM-inferred edges pollute the graph | Reduced trust in results | Off by default, inferred grade only, minimum-grade filters, evaluation before use |

### Open questions
1. How is entity identity preserved across renames and moves: symbol-based, Git-history-based, or both?
2. Does `Declared` become a fifth evidence grade?
3. Which languages come after Rust, ordered by ASES and monitoring needs?
4. Hosted or local embedding model, given code-confidentiality requirements?
5. How does a project span several repositories, and how are cross-repository relationships represented?
6. How long do workspace overlays live, and what is retained for audit?
7. HTTP/JSON only, or gRPC as well for streaming?
8. What handling applies to indexed third-party and vendored code?

## Next step

The first engineering deliverable is the CIE Architecture RFC: the canonical entity schema, relationship taxonomy, evidence representation, versioning rules and Rust interfaces. It becomes the contract for every module, so it is written and reviewed before any indexing code.
