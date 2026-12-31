# RFC 0001: CIE Canonical Model, Evidence, Versioning, and Interfaces

- Status: Proposed (awaiting approval)
- Date: 2026-12-20
- Amended by: RFC 0003 (Phase 5)
- Amended by: ADR 0024 for `Evidence` (`verifier`) and `EvidenceId` (§5)
- Phase: 0
- Amended by: RFC 0002 for `EntityKey` derivation and `content_hash` (§2.2, §5) and `OVERRIDES` (§4)
- Applies to: all CIE crates

## 1. Purpose

This RFC freezes the Phase 0 contract for the Code Intelligence Engine (CIE): canonical data model, relationship taxonomy, evidence rules, revision semantics, ID derivation, and the Rust interface boundaries. Implementation phases 1+ build against this contract. Changes after approval require a new RFC.

CIE is a neutral code-intelligence platform. It stores repositories, files, symbols, relationships, documents, versions, and evidence. It does not model consumer concepts (agents, incidents, alerts, dashboards).

## 2. Canonical Model

Every stored fact is one of: `Artifact`, `Entity`, `Relationship`, or `Evidence`. Every fact is scoped by tenant, project, and revision.

### 2.1 Artifact
A source file, document, configuration, or external record.

Required fields:
- `id: ArtifactId` (derived; see §5)
- `kind: ArtifactKind` (`source_file | document | configuration | external_record`)
- `uri: String` (project-relative path or external URI)
- `content_hash: String` (blake3 hex of content bytes)
- `language: Option<Language>`
- `size_bytes: u64`
- `generated: bool`, `vendored: bool` (labels; default retrieval excludes them)

Identity rule: same bytes at two project-relative paths => two artifacts sharing one stored blob (content-addressed blob key = content hash). Artifact identity is `(project_id, path, content_hash)`.

### 2.2 Entity
An identifiable object (function, type, module, service, test, config key, doc section, external dependency, or namespaced extension kind).

Required fields:
- `key: EntityKey` (stable; see §5)
- `kind: EntityKind`
- `name: String`
- `qualified_name: String`
- `symbol: Option<SymbolId>` (e.g. SCIP symbol)
- `location: Option<SourceSpan>` (`artifact_id + byte/line range`)
- `signature: Option<String>`
- `valid: RevisionRange`

Identity rule: stable `EntityKey` derived from `(project_id, kind, qualified_name_or_symbol)`. Per-revision-range attributes are version rows under the same key. A rename/move that changes qualified name or defining symbol creates a new key linked by `SUPERSEDES` (Inferred) per ADR-0001.

### 2.3 Relationship
A typed, directed connection between two entities.

Required fields:
- `id: RelationshipId` (derived; see §5)
- `kind: RelationshipKind`
- `source: EntityKey`
- `target: EntityKey`
- `attrs: Attributes` (validated per kind)
- `valid: RevisionRange`
- `evidence: Vec<EvidenceId>` (**must not be empty**)

Identity rule: derived from `(kind, source, target, qualifier)`. Re-extraction merges evidence into the existing relationship (no duplicate edge).

### 2.4 Evidence
The source and method supporting a relationship/claim.

Required fields:
- `id: EvidenceId` (derived; see §5)
- `method: EvidenceMethod`
- `grade: EvidenceGrade`
- `confidence: Option<f32>` (`0.0..=1.0` when present)
- `producer: ProducerRef` (`name`, `version`)
- `revision: RevisionId`
- `reference: EvidenceRef` (`source_span | index_record | model_run | external_record | manifest`)

## 3. Entity Kinds

Core kinds (v1):
`Repository, Package, Module, Type, Function, Test, ConfigKey, Service, DocSection, ExternalDependency, PackageVersion`.
`PackageVersion` was added by ADR 0018, which also defines how it relates to `Package` and `ExternalDependency`.

Extension kinds are namespaced strings (e.g. `monitoring.Operation`) and treated as opaque by core; domain extensions register validators/semantics.

## 4. Relationship Taxonomy and Allowed Endpoint Kinds

Validation rejects edges whose endpoints are not allowed for the kind, or that lack evidence.

| Kind | Class | Meaning | Allowed source kinds | Allowed target kinds | Typical evidence / grade |
|---|---|---|---|---|---|
| `CONTAINS` | Structural | Structural containment | Repository, Package, Module, Type, Function, Test, Service, Artifact-like container entities | Package, Module, Type, Function, Test, ConfigKey, DocSection, Service; PackageVersion from Package only | Syntax tree / Structural; lockfile / Declared |
| `DEFINES` | Semantic | Symbol definition | Module, Type, Function, Test, Service | Type, Function, Test, ConfigKey, Service, Module | Semantic index / Verified |
| `REFERENCES` | Semantic | Symbol reference/use | Function, Type, Module, Test, Service, DocSection | Function, Type, Module, ConfigKey, Service, ExternalDependency | Semantic index / Verified |
| `CALLS` | Semantic | Static call | Function, Test | Function | Semantic index + call-position syntax / Verified (ambiguous candidate: Inferred) |
| `IMPLEMENTS` | Semantic | Type implements interface/trait | Type | Type | Semantic index / Verified |
| `EXTENDS` | Semantic | Type/module extension/inheritance | Type, Module | Type, Module | Semantic index / Verified |
| `IMPORTS` | Structural | Import/use dependency | Module, Package, Repository | Module, Package, ExternalDependency | Syntax / Structural (resolved upgrade allowed) |
| `DEPENDS_ON` | Architectural | Declared or inferred dependency | Repository, Package, Module, Service, ExternalDependency | Package, ExternalDependency, PackageVersion, Service, Module; ExternalDependency only to Package or PackageVersion | Manifest-lockfile / Declared; inference / Inferred |
| `TESTS` | Structural | Test covers subject | Test, Function | Function, Type, Module, Service | Call/name analysis / Inferred (stronger when proven) |
| `DOCUMENTS` | Document | Doc section describes code entity | DocSection | Any non-external core entity (Module, Type, Function, Service, ConfigKey, Package, Repository, Test) | Explicit ref / Declared; unresolved identifier or similarity / Inferred |
| `CONFIGURES` | Declared | Config key affects entity | ConfigKey | Function, Type, Module, Service, Package, Repository | Parsed config + code ref / Declared |
| `SUPERSEDES` | Lineage | New entity replaces old after rename/move | Any core entity kind | Same kind as source | Heuristic (git rename + signature match) / Inferred |
| `OBSERVED_IN` | Operational | Entity observed in external runtime record | Function, Service, Module, ExternalDependency, extension kinds | Extension-defined external record entity | Runtime observation / Operational or Inferred (ambiguous) |
| `EXECUTED_AS` | Operational | Verified code-to-runtime operation mapping | Function, Service | Extension-defined runtime operation entity | Runtime observation + matching indexed git revision + unique symbol / Operational |
| `DEPLOYED_IN` | Operational | Source revision deployed to environment | Repository, Service, Package | Extension-defined deployment/environment entity | Deployment record / Operational |

Notes:
- Extension relationship kinds are namespaced (`namespace.KIND`) and validated by the registering domain extension.
- Core never interprets operational target entities; they are defined by domain extensions.
- `cie-relationships` owns the canonical allowlist and rejects unknown/invalid combinations.

## 5. ID Derivation (Deterministic)

All IDs are typed newtypes in `cie-core`. Encoding is fixed:

```text
id = hex(blake3(domain || 0x00 || field1 || 0x00 || field2 || ...))
```

Rules:
- Domain is a stable ASCII constant.
- Fields are UTF-8 strings. Integers are decimal strings. Booleans are `true`/`false`.
- Optional qualifier is always present as a field; empty string when absent.
- Output is lowercase hex (blake3 default hex).

| ID | Domain | Fields |
|---|---|---|
| `TenantId` | `cie:tenant` | `tenant_name` |
| `ProjectId` | `cie:project` | `tenant_id`, `project_name` |
| `ArtifactId` | `cie:artifact` | `project_id`, `project_relative_path`, `content_hash` |
| `EntityKey` | `cie:entity` | `project_id`, `entity_kind`, `qualified_name_or_symbol` (`symbol` if present else `qualified_name`) |
| `RelationshipId` | `cie:relationship` | `relationship_kind`, `source_entity_key`, `target_entity_key`, `qualifier` (empty if none) |
| `EvidenceId` | `cie:evidence` | `producer_name`, `producer_version`, `revision_id`, `reference_locator` (stable canonical reference string) |

The reference locator for evidence is a canonical string form of `EvidenceRef` (e.g. `span:<artifact>:<start>:<end>`, `index:<locator>`, `manifest:<artifact>:<locator>`, `external:<system>:<id>`, `model:<model>:<prompt_version>:<input_hash>`). The exact canonical formatter is implemented in `cie-core` and test-locked.

## 6. Evidence Grades and Trust Rules

Static grades (weakest to strongest, per ADR-0002 as amended):
`Inferred < Structural < Declared < Verified`.

`Operational` is **not** part of the static grade ordering. Runtime evidence is tracked separately and never raises a fact's effective static grade.

Numeric/order semantics (static filtering only): `Inferred=0, Structural=1, Declared=2, Verified=3`. A fact satisfies a static minimum-grade filter when `effective_static_grade(fact) >= min_grade`.

| Grade | Rank | Class | Produced by | Example |
|---|---:|---|---|---|
| Inferred | 0 | Static | Heuristic / LLM / unverified assertion | Name-based test match |
| Structural | 1 | Static | Syntax-tree analysis | Function contained in module |
| Declared | 2 | Static | Manifest/lockfile/explicit doc reference | Cargo dependency, explicit doc link |
| Verified | 3 | Static | Compiler/semantic index resolution | SCIP-resolved call/definition |
| Operational | n/a | Runtime (separate) | Runtime observation with provenance | Deployment record / observed span |

**Static minimum-grade filter behavior (`min_grade` applies to static grades only):**

| min_grade | Includes | Excludes |
|---|---|---|
| Inferred | Inferred, Structural, Declared, Verified | (none) |
| Structural | Structural, Declared, Verified | Inferred |
| Declared | Declared, Verified | Inferred, Structural |
| Verified | Verified only | Inferred, Structural, Declared |

A query that states no minimum grade uses `Structural`, so `Inferred` facts must be requested (ADR 0018).

**Runtime selection (orthogonal to `min_grade`):** runtime relationships (`OBSERVED_IN`, `EXECUTED_AS`, `DEPLOYED_IN`) are selected by explicit query option `runtime = Exclude | Include | Only` (default `Exclude`).

| runtime mode | Static relationships | Runtime relationships |
|---|---|---|
| `Exclude` (default) | Returned when they pass `min_grade` | Never returned |
| `Include` | Returned when they pass `min_grade` | Returned (runtime evidence tracked separately; no static-grade filter applied to runtime evidence) |
| `Only` | Never returned | Returned |

Rules (enforced by `cie-evidence` / validation):
1. No implicit grade upgrade. Promotion requires a new evidence record.
2. A relationship may have multiple evidence records; effective static grade is the strongest static evidence valid at the queried revision. Runtime evidence is tracked separately and never raises effective static grade.
3. Every query states a minimum static grade and a runtime mode (default `Exclude`). Every returned edge carries grade/evidence references; runtime evidence is labeled as runtime.
4. Operational/runtime evidence is time-bound; `EXECUTED_AS` requires matching indexed Git revision + unique symbol.
5. Evidence is invalid when its source revision is superseded and not re-derived.
6. Each producer has a static grade ceiling. External/agent assertions cannot exceed `Inferred` unless producer is a registered verifier.
7. LLM-inferred evidence stores model identifier, prompt version, and input hash.

## 7. Revisions and Versioning

### 7.1 Revision kinds
- `workspace:<id>` — mutable workspace overlay over a base Git revision; short-lived (default retention 7 days, configurable).
- `git:<sha>` — immutable committed snapshot.
- `deployment:<environment>/<service>` — interval record pointing to a Git revision; not a new snapshot.

### 7.2 Query rules
- Every query carries a `RevisionRef`; it resolves to a concrete `RevisionId` once at query start.
- No implicit "latest" inside a query.
- Responses echo resolved revision and readiness level.
- Workspace queries read overlay first, fall back to base Git facts for unchanged artifacts.

### 7.3 Readiness
`pending -> syntax_ready -> semantic_ready -> index_ready`. Results state the readiness level reflected.

### 7.4 Fact classes
- **Artifact-local facts** (syntax entities, containment, chunks): keyed by content hash + producer version; shared across revisions.
- **Cross-artifact facts** (resolved calls, refs, deps): revision-range validity; recomputed for affected set only.

## 8. Tenancy and Security Invariants

- `TenantScope { tenant_id, project_id }` is required by all storage-facing traits/operations.
- `tenant_id` leads every primary key/index (Phase 1+ schema).
- Tenant scope comes from authenticated token, never request fields (Phase 6).
- Documents/comments are untrusted data; never interpreted as instructions.
- No source code/documents sent to hosted services without explicit per-tenant enablement (embeddings default local/stub).

## 9. Shared Types and Interface Placement

This section settles the Phase 0 placement questions.

### 9.1 Placement

| Type / trait | Location | Rationale |
|---|---|---|
| Canonical model (`Artifact/Entity/Relationship/Evidence`), IDs, `RevisionRef/Range`, `TenantScope`, `ExtractionBatch`, errors | `cie-core` | Shared foundation; no I/O; used by all layers |
| Query/response DTOs (`SymbolLookupQuery`, `PathLookupQuery`, `ContextForTaskQuery`, `NeighborhoodQuery`, `ImpactOfQuery`, `DependentsOfQuery`, `ChangesBetweenQuery`, `HybridQuery`, `Hit`, `ContextBundleItem`, `ContextBundle`, `RevisionResolution`) | `cie-core` | Shared by API, SDK, retrieval; avoids same-layer deps |
| `CodeIntelligence` trait | `cie-sdk` (Phase 6 implementation; sketch below) | SDK owns client contract; re-exports core DTOs |
| `GraphStore` trait | `cie-graph` (Phase 2) | Owned by persistence crate that uses it |
| `VectorStore`, `EmbeddingProvider` traits | `cie-indexing` (Phase 4) | Owned by indexing crate |
| `SourceConnector` | `cie-ingestion` (Phase 1) | Producer-owned |
| `LanguageAdapter` | `cie-parsing` (Phase 2) | Producer-owned |
| `SemanticProvider` | `cie-semantic` (Phase 3) | Producer-owned |
| `DocumentAdapter` | `cie-documents` (Phase 4) | Producer-owned |
| `DomainExtension` | `cie-relationships` (Phase 7 needs registry; trait defined when first needed) | Validation/registration owner |

`cie-sdk` re-exports public model/query types from `cie-core`. Storage traits/types never leak through SDK.

**Layering / no same-layer exception:** `CodeIntelligence` and all shared query/response DTOs live in `cie-core` (foundation) or are owned by `cie-sdk` only as a trait that uses core DTOs. Therefore `cie-api` and `cie-worker` (Entry/composition roots) depend downward on `cie-sdk` and/or `cie-core` as needed; they do **not** require a same-layer exception. The depcheck rule is strict downward-only (no same-layer deps), with no api/worker->sdk exception.

### 9.2 Interface sketches (non-executable until owning phase)

```rust
// cie-sdk (Phase 6)
#[async_trait::async_trait]
pub trait CodeIntelligence: Send + Sync {
    async fn symbol_lookup(&self, scope: &TenantScope, q: SymbolLookupQuery) -> Result<SymbolLookupResult>;
    async fn path_lookup(&self, scope: &TenantScope, q: PathLookupQuery) -> Result<PathLookupResult>;
    async fn search(&self, scope: &TenantScope, q: SearchQuery) -> Result<SearchResult>;
    async fn context_for_task(&self, scope: &TenantScope, q: ContextForTaskQuery) -> Result<ContextBundle>;
    async fn neighborhood(&self, scope: &TenantScope, q: NeighborhoodQuery) -> Result<ContextBundle>;
    async fn impact_of(&self, scope: &TenantScope, q: ImpactOfQuery) -> Result<ContextBundle>;
    async fn dependents_of(&self, scope: &TenantScope, q: DependentsOfQuery) -> Result<ContextBundle>;
    async fn changes_between(&self, scope: &TenantScope, q: ChangesBetweenQuery) -> Result<ChangesResult>;
}

// cie-parsing (Phase 2)
pub trait LanguageAdapter: Send + Sync {
    fn id(&self) -> ProducerRef;
    fn supported_languages(&self) -> Vec<Language>;
    fn extract(&self, source: &SourceArtifact, ctx: &ExtractionContext) -> Result<ExtractionBatch>;
}

// cie-indexing (Phase 4)
#[async_trait::async_trait]
pub trait VectorStore: Send + Sync {
    async fn upsert(&self, scope: &TenantScope, points: Vec<ChunkPoint>) -> Result<()>;
    async fn delete(&self, scope: &TenantScope, filter: PointFilter) -> Result<()>;
    async fn query(&self, scope: &TenantScope, q: HybridQuery) -> Result<Vec<Hit>>;
}
```

These sketches are illustrative; exact signatures are finalized in the phase that introduces the trait.

## 10. Validation Invariants (must hold from Phase 2 onward)

- A `Relationship` with empty `evidence` is invalid.
- Relationship endpoints must exist at target revision and satisfy the kind allowlist (§4).
- Evidence grade must be <= producer ceiling; Verified requires registered verifier.
- `RevisionRange.start <= end` when end is present.
- IDs are deterministic for identical inputs.
- Adapters produce `ExtractionBatch`; they do not write storage.

## 11. Benchmark Seed (Phase 0)

Ground truth is stored under `tests/benchmark/`:
- `repo/`: tiny Rust crate (`greeter`) with modules/functions/tests.
- `ground_truth/entities.json`: hand-labeled entities.
- `ground_truth/relationships.json`: hand-labeled relationships with expected grades.
- `ground_truth/queries.json`: retrieval/lookup/impact queries with relevant entities.

This seed is extended in later phases (renames, ambiguous calls, revisions, more queries).

## 12. Open Items (explicitly deferred)

- Rename/move identity confidence beyond heuristic `SUPERSEDES` (ADR-0001).
- Local embedding model selection (Phase 4 benchmark, ADR-0003).
- Second language after Phase 6 approval.
- Cross-repo relationships (v1 out of scope).
- gRPC (only if SSE/HTTP insufficient).

## 13. Approval

Phase 0 exit requires approval of this RFC. After approval, schema/taxonomy/interfaces are frozen; changes require a new RFC.
