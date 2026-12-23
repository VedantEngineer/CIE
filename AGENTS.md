CIE implementation brief for the coding agent

Save this file as AGENTS.md in the root of the code-intelligence-engine repository. Export the "CIE architecture plan" document to Markdown and save it as docs/architecture.md. The plan is the specification. This file is the work order: how to work, which defaults to assume, and what each phase must deliver before the next one starts.

0. Kickoff prompt (paste this to start)

Read AGENTS.md and docs/architecture.md completely. Execute Phase 0 only, following the rules in section 2 and the Phase 0 work order in section 5. Do not write indexing, parsing or storage logic yet. When Phase 0 is done, write docs/phases/phase-0-report.md and stop for my approval of the RFC. Ask me before doing anything listed in section 6.

For each later phase, use: "Execute Phase N from AGENTS.md. Phase N-1 was approved." Never ask the agent to do two phases in one run.

1. Mission

Build the Code Intelligence Engine (CIE): an independent Rust platform that turns source code, technical documents and engineering evidence into a versioned, queryable model of a software system, where every relationship carries the evidence that supports it.

CIE serves consumers through a neutral API and SDK. ASES and a monitoring system are the first two consumers. CIE must never know what an agent, an incident, an alert or a dashboard is. It knows repositories, files, symbols, relationships, documents, versions and evidence.

2. Operating rules (non-negotiable)

Process

Work on one phase at a time. Do not start phase N+1 until phase N's exit criterion is measured, recorded in its report, and approved by me.
Build a thin vertical slice in Rust first. No second language, no extra document formats, no optimisation before the benchmark exists.
Create a trait only in the phase that first needs it. Do not add abstractions for hypothetical future requirements.
When the plan is silent, choose the simplest option that keeps the rules below true, record it as an ADR in docs/decisions/NNNN-title.md (context, decision, consequences), and continue. Stop and ask only for the triggers in section 6.
Commit after each logical step with a clear message. Never commit secrets or large fixtures. Keep main green.
At the end of every phase, write docs/phases/phase-N-report.md: what was built, metrics against the benchmark, ADRs added, deviations from the plan, open questions.

Architecture

Dependency direction. Layers, top to bottom: Entry (cie-api, cie-worker, cie-sdk) → Sync and query (cie-sync, cie-retrieval) → Persistence (cie-graph, cie-indexing) → Derivation (cie-entities, cie-relationships) → Producers (cie-ingestion, cie-parsing, cie-semantic, cie-documents) → Provenance (cie-evidence) → Foundation (cie-core). A crate may depend only on layers below it. Enforce this with a CI check over cargo metadata that fails the build on a violation. Adapters under adapters/ implement traits owned by crates; no crate imports an adapter. Only cie-api and cie-worker wire adapters at startup.
cie-core does no I/O and keeps a minimal dependency set. It owns the canonical types and typed ID newtypes: TenantId, ProjectId, RevisionId, ArtifactId, EntityKey, RelationshipId, EvidenceId. Mixing IDs must be a compile error.
No technology leakage. Tree-sitter stays inside cie-parsing and language adapters. Qdrant and embedding SDK types stay under adapters/. None of them appear in cie-core or in any public API or SDK type.
Provenance. A relationship with no evidence record is rejected by cie-relationships validation. Adapters return an ExtractionBatch (entities, relationships, evidence); the core validates and persists it. No adapter writes to storage directly.
Evidence grades are four **static** grades ordered `Inferred < Structural < Declared < Verified`. Operational is runtime evidence, tracked separately and not part of that ordering. `min_grade` filters static grades only; runtime relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`) are selected by an explicit query option `runtime = Exclude (default) | Include | Only`, and default queries never return them. Operational evidence never raises effective static grade. A grade is never upgraded implicitly; promotion needs a new evidence record from a stronger method. Every producer has a static grade ceiling. External and agent-supplied assertions cannot exceed Inferred unless the producer is a registered verifier. LLM-inferred records store model identifier, prompt version and input hash. RFC 0001 is authoritative if this summary differs.
Revisions. Every fact and every query is scoped to a revision. There is no implicit "latest" inside a query. The reference (workspace:<id>, git:<sha>, deployment:<env>/<service>) resolves to a concrete revision ID once, at the start of a query. Responses echo the resolved revision and the readiness level.
Tenancy. Every storage trait takes a TenantScope. Code that lacks one must not compile. tenant_id leads every primary key. PostgreSQL row-level security is a second layer. Tenant scope comes from the authenticated token, never from a request field.
Determinism. Same revision, configuration and producer versions must produce the same IDs and facts. Sort inputs and use stable hashing. Test it.
Incremental equals full. Indexing revision N incrementally must produce exactly the facts a full index of N produces.
Untrusted input. Parsers and indexers get size, time and memory limits. External indexers run as sandboxed subprocesses. Documents and comments are stored as data and never interpreted as instructions.

Quality

cargo fmt --check, cargo clippy --all-targets -- -D warnings, cargo test, cargo deny check and cargo audit must pass in CI. #![forbid(unsafe_code)] everywhere except thin FFI wrappers, each justified by an ADR.
Write the invariant tests before the code that satisfies them: ID determinism, revision-range rules, grade ceilings, dependency direction.
Postpone numeric performance targets until a measured baseline exists. Record the baseline; do not guess targets.
3. Assumed defaults for the plan's open questions

The plan lists open questions. Proceed with these defaults and record each in an ADR. I will confirm or change them at the Phase 0 review.

#	Question	Default to assume
1	Entity identity across renames and moves	Key = project + kind + qualified name or SCIP symbol. A rename or move creates a new key linked to the old one by SUPERSEDES at Inferred grade, found by git rename detection plus signature match. Include rename cases in the benchmark.
2	Is Declared a fifth grade?	No — Declared is one of four static grades (`Inferred < Structural < Declared < Verified`), used for manifests, lockfiles and explicit document references. Operational is separate runtime evidence. Superseded by RFC 0001.
3	Second language	None until Phase 6 is approved. Then ask me.
4	Embedding model	Implement the EmbeddingProvider trait with a deterministic stub for tests. Pick a local model in Phase 4 by benchmark and record it. Hosted providers are off unless I enable them per tenant.
5	Multi-repository projects	One repository per project in v1. The schema allows several repositories per project, but cross-repository relationships are out of scope.
6	Workspace revision retention	Configurable. Default window 7 days. Content-hash facts are garbage-collected by reference count once no retained revision uses them.
7	API style	HTTP/JSON with an OpenAPI description, /v1 paths, server-sent events for the event stream. No gRPC in v1.
8	Vendored and generated code	Index with vendored or generated labels and exclude from default retrieval.
4. Technical defaults

Use the latest stable Rust (edition 2024). Suggested crates; deviate only with an ADR.

Concern	Default
Async runtime and HTTP	tokio, axum
PostgreSQL access and migrations	sqlx with migrations in migrations/ (expand, then contract)
Serialisation	serde, serde_json
Errors	thiserror in libraries, anyhow only in binaries
Hashing	blake3 for content hashes; stable, documented encoding for derived IDs
Syntax parsing	tree-sitter plus the Rust grammar
Git	gix or git2 (choose, record ADR)
Telemetry	tracing with OpenTelemetry export, tagged with tenant, project, revision
Tests	proptest, insta for golden files, ephemeral PostgreSQL for integration tests, an in-memory VectorStore
Async traits	Native async trait methods are not object-safe. Use async-trait or enum dispatch where dynamic dispatch is needed.
Job queue	PostgreSQL with FOR UPDATE SKIP LOCKED. No broker.
5. Phase work orders

Each phase lists what to build, how it is verified, and its exit criterion. Roadmap gates sit after Phase 2 (Gate A) and Phase 5 (Gate B).

Phase 0: Canonical knowledge model and architecture RFC

Build

Cargo workspace with all 13 crates and both apps as compiling stubs, plus the adapters/ layout.
In cie-core: typed IDs, Entity, Relationship, Evidence, RevisionRef, RevisionRange, entity and relationship kind enums, EvidenceGrade, SourceSpan, TenantScope, ExtractionBatch, error types. No I/O.
In cie-evidence: grades, grade ceilings, promotion rules, producer identity.
The dependency-direction CI check and the full CI pipeline from rule 17.
docs/rfc/0001-canonical-model.md, the CIE Architecture RFC: entity schema, relationship taxonomy with allowed endpoint kinds per relationship, evidence representation, versioning rules, ID derivation rules, and Rust interface sketches.
A benchmark: pick one small open-source Rust repository, hand-label its entities, relationships (with expected grades) and a set of retrieval queries with known relevant results. Store ground truth in tests/benchmark/.

Settle in the RFC (the plan does not decide these)

Where the shared query and response types and the CodeIntelligence trait live, so cie-api and cie-sdk share them without a same-layer dependency.
Where ExtractionBatch, HybridQuery, Hit and TenantScope live.
The exact ID derivation encoding.
The allowed endpoint entity kinds for each relationship kind.

Verify: unit and property tests for ID determinism, revision-range invariants and grade-ceiling rules; the CI check fails on a deliberately bad dependency.

Exit: I approve the RFC. Schema, taxonomy and interfaces are then frozen; changing them needs a new RFC. Stop here.

Phase 1: Repository ingestion and artifact management

Build: SourceConnector trait in cie-ingestion; Git and local-filesystem connectors; migrations for tenant, project, repository, revision, revision_manifest (delta against base revision), artifact, artifact_blob; a blob store trait with a local-filesystem implementation (S3-compatible later); content hashing; ignore, size and secret-path rules; revision creation from a change set.

Verify: integration tests against ephemeral PostgreSQL.

Exit: re-ingesting an unchanged repository changes nothing (same revision, zero new rows). Identical bytes at two paths are two artifacts sharing one stored blob.

Phase 2: AST parsing and entity extraction

Build: LanguageAdapter trait in cie-parsing; Rust adapter on Tree-sitter producing entities, CONTAINS and IMPORTS at Structural grade; cie-entities for normalisation and stable keys; cie-relationships validation (endpoints exist at the revision, kinds allowed, evidence attached, duplicates merged); cie-graph persistence for entity, entity_version, relationship, relationship_version, evidence. Error-tolerant parsing with a degraded flag, size, time and memory limits, per-file failure isolation, and a fuzz target for the parser.

Verify: golden tests for the adapter; the shared adapter conformance suite (determinism, evidence grades); entity extraction scored against the benchmark.

Gate A: deterministic IDs and correct entities on the benchmark repository.

Phase 3: Semantic relationships and dependency graph

Build: SemanticProvider trait in cie-semantic; SCIP index ingestion for Rust, run as a sandboxed subprocess with CPU, memory and wall-clock limits (a runner inside cie-semantic; cie-worker calls it from Phase 6); mapping of SCIP symbols to EntityKey; DEFINES, REFERENCES, IMPLEMENTS, EXTENDS and CALLS (semantic reference plus a syntactic call-position check) at Verified grade; DEPENDS_ON from Cargo.toml and Cargo.lock at Declared grade with ExternalDependency entities identified by package URL, ecosystem and version; TESTS (name-based matches stay Inferred); unresolved calls emitted as candidate edges at Inferred grade with an ambiguous attribute; bounded recursive graph traversal with depth, fan-out and timeout limits, and a truncated flag.

Verify: relationship precision measured per evidence grade on the benchmark; early traversal-latency measurement.

Exit: precision is reported separately for Verified, Structural, Declared and Inferred edges.

Phase 4: Documentation indexing and hybrid retrieval

Build: DocumentAdapter and a Markdown adapter in cie-documents (heading tree, DocSection entities, DOCUMENTS links with the grading in the plan); chunking along entity and heading boundaries with ChunkId = hash of content hash, span and chunker version; EmbeddingProvider, VectorStore and the embedding_space table in cie-indexing; a Qdrant adapter and an in-memory test store; dense plus sparse retrieval, reciprocal rank fusion, graph expansion filtered by minimum grade, a ContextBundle that states why each item was included, and the query types ContextForTask, SymbolLookup, PathLookup, Neighborhood, ImpactOf, DependentsOf. Exact symbol and path lookup through PostgreSQL B-tree and trigram indexes.

Verify: Recall@K and precision baselines recorded on the benchmark; ablations with and without graph expansion and with each candidate source disabled; measure the cost of revision-scoped vector filtering (head-flag path versus over-fetch and manifest filter).

Exit: baselines recorded and the graph-expansion ablation run. Report whether graph expansion earns its place; do not hide a negative result.

Phase 5: Incremental indexing and version management

Build: cie-sync: change sets, workspace overlay revisions over a base Git revision, the incremental algorithm in the plan (manifest diff, hash reuse, re-parse of changed artifacts, affected set with one hop for body changes and transitive for signature changes, re-resolution of cross-artifact relationships, re-embed only changed chunks, atomic commit and change event), staged readiness (syntax_ready, semantic_ready, index_ready), debouncing and one active run per workspace lineage, ChangesBetween, retention compaction, deployment revision records and DEPLOYED_IN.

Verify: property test that incremental indexing equals a full index on every test revision; multi-revision fixtures including renames and ambiguous calls; query-rule tests for revision consistency.

Gate B: revision consistency is 100% and incremental equals full on every test revision.

Phase 6: Retrieval API and Rust SDK

Build: cie-api (axum) and cie-worker (PostgreSQL queue, stage jobs keyed by project, revision, stage and producer version, retries with backoff, dead-letter state, per-tenant fair scheduling); /v1 API with OpenAPI, token authentication that carries tenant, consumer and producer identity, role checks, grade ceilings per producer, idempotency keys, opaque cursors, stable error codes, server-sent events; cie-sdk with the CodeIntelligence trait, RemoteClient and LocalEngine; observability metrics from the plan; PostgreSQL row-level security; secret scanning that excludes flagged artifacts from embedding and retrieval; project deletion that leaves no residue.

Verify: adversarial cross-tenant tests in CI; deletion test; contract tests that run identically against RemoteClient and LocalEngine.

Exit: /v1 frozen, tenant-isolation tests pass, and no deployment without TLS to PostgreSQL. After approval, ask me which language comes next.

Phase 7: Monitoring integration

Build in this repository: the monitoring domain extension (namespaced entity and relationship kinds, validators, grade ceiling); endpoints that ingest external runtime evidence; the rules for OBSERVED_IN, EXECUTED_AS and DEPLOYED_IN. The adapter that talks to the monitoring system lives in the monitoring repository, so write the contract and tests here and ask me for that repository.

Rules: EXECUTED_AS only when the span carries code attributes (such as code.file.path, code.function.name), the build revision matches an indexed Git revision, and the symbol resolves uniquely. Service-level observations stay OBSERVED_IN at Operational grade. Name or path matches without revision evidence are Inferred candidates marked ambiguous.

Verify: test matrix covering the four signal rows in the plan, including every case that must not be promoted.

Exit: no EXECUTED_AS exists without a matching deployment revision and a unique symbol match.

Phase 8: ASES integration

Build in this repository: make sure ContextForTask honours size budgets and anchor entities, change events list changed entities, and agent assertions are accepted at Inferred grade with producer identity. The ASES adapter lives in the ASES repository; ask me for it.

Exit: ASES context quality beats its current baseline. I must supply that baseline and the evaluation tasks; ask me before starting this phase.

6. Stop and ask me before
Changing a frozen decision or anything in the approved RFC.
Putting a consumer concept (agent, task, incident, alert, dashboard) into the core.
Adding an evidence grade or relationship kind outside the RFC.
Sending any source code or documents to a hosted service, including a hosted embedding provider.
Choosing a second language, or any language beyond Rust.
Anything that needs credentials, paid services or access to another repository.
A gate or exit criterion that fails and cannot be fixed inside the phase.
Deleting data, rewriting history or changing migrations that were already applied.
A dependency-direction violation that seems unavoidable.
7. Reference summary

Canonical model. Artifact (file, document, configuration, external record), Entity (function, type, module, service, test, document section, external dependency, and namespaced extension kinds), Relationship (typed, directed, with a validity range and at least one evidence reference), Evidence (method, grade, confidence, producer name and version, revision, raw reference). Artifacts are identified by content hash plus project-relative path. Re-extraction merges evidence into an existing relationship.

Relationship kinds. CONTAINS, DEFINES, REFERENCES, CALLS, IMPLEMENTS, EXTENDS, IMPORTS, DEPENDS_ON, TESTS, DOCUMENTS, CONFIGURES, SUPERSEDES, OBSERVED_IN, EXECUTED_AS, DEPLOYED_IN.

Trust rules. No implicit grade upgrade. Effective **static** grade is the strongest **static** evidence valid at the queried revision; Operational/runtime evidence is tracked separately and never raises it. Runtime relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`) are selected by an explicit query option (`Exclude` by default, `Include`, `Only`), not by `min_grade`. Every query states a minimum static grade and a runtime mode, and every returned edge carries its grade and evidence references. Operational evidence is time-bound. Evidence becomes invalid when its source revision is superseded and it has not been re-derived. RFC 0001 is authoritative where this summary differs.

Revisions. Workspace (latest edits, overlay on a base Git revision), Git (immutable snapshot), Deployment (an interval record that a Git revision ran in an environment; it is not a new code snapshot). Artifact-local facts are keyed by content hash and shared across revisions; cross-artifact facts carry validity ranges and are recomputed only for the affected set.

Storage. PostgreSQL is the system of record. Object storage holds file contents keyed by content hash. The vector store is derived and rebuildable. The graph is stored relationally and traversed with bounded recursive queries; a custom graph database is out of scope.

Not building yet. A proprietary embedding model, a custom graph database, multi-agent reasoning inside CIE, many microservices, a monitoring-specific intelligence pipeline inside CIE, dynamic plugin loading.

Principle. Build abstractions around stable responsibilities, not hypothetical future requirements.
