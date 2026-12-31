# ADR 0003: v1 scope defaults (language, embedding, repos, retention, API, vendored)

- Status: Accepted (Phase 0 defaults, pending RFC approval)
- Date: 2026-12-20
- Amended by: RFC 0003, ADR 0022 (Phase 5)

## Context
The plan leaves several scope choices open. Phase 0 needs defaults so the RFC and schema are concrete.

## Decision
- **Second language:** none until Phase 6 is approved; Rust-only vertical slice first.
- **Embedding model:** define `EmbeddingProvider` trait; use a deterministic stub in tests. Select a local model by benchmark in Phase 4. Hosted embedding providers are off unless explicitly enabled per tenant.
- **Multi-repo projects:** one repository per project in v1; schema allows multiple repositories per project later, but no cross-repo relationships in v1.
- **Workspace revision retention:** configurable, default 7 days. Content-hash facts are garbage-collected by reference count once no retained revision references them.
- **API style:** HTTP/JSON + OpenAPI, `/v1` paths, SSE for events. No gRPC in v1.
- **Vendored/generated code:** index with `vendored`/`generated` labels; exclude from default retrieval.

## Consequences
- Keeps Phase 0-5 focused and measurable.
- Avoids premature egress/cost commitments for embeddings.
- Requires explicit approval before expanding language/provider/scope.
