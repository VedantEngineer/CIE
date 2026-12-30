//! Phase 2 graph persistence: entity, entity_version, relationship,
//! relationship_version and evidence. Every operation takes `TenantScope`.

use crate::state::{self, GRAPH_MODEL_VERSION};
use crate::traversal::{Traversal, TraversalRequest};
use async_trait::async_trait;
use cie_core::ids::canonical_evidence_ref;
use cie_core::{
    ArtifactId, CieError, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceId,
    EvidenceMethod, EvidenceRef, ExtractionBatch, IndexCoverage, Relationship, RelationshipId,
    RelationshipKind, RevisionId, RevisionRange, RuntimeMode, SourceSpan, SymbolId, TenantScope,
};
use cie_entities::normalize_batch;
use cie_evidence::ProducerRegistration;
use cie_relationships::{ValidationOptions, validate_batch};
use serde_json::Value as JsonValue;
use sqlx::{PgConnection, PgPool, Row};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GraphError {
    #[error("graph storage error: {0}")]
    Storage(String),
    #[error(transparent)]
    Core(#[from] CieError),
    /// Discard the index and index the revision again.
    #[error("revision {0} was indexed with another graph model and must be indexed again")]
    StaleIndex(RevisionId),
}

impl From<sqlx::Error> for GraphError {
    fn from(err: sqlx::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, GraphError>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphCommitStats {
    pub new_entities: u64,
    pub new_entity_versions: u64,
    pub new_relationships: u64,
    pub new_relationship_versions: u64,
    pub new_evidence: u64,
    pub new_relationship_evidence: u64,
}

impl GraphCommitStats {
    pub fn total_new_rows(&self) -> u64 {
        self.new_entities
            + self.new_entity_versions
            + self.new_relationships
            + self.new_relationship_versions
            + self.new_evidence
            + self.new_relationship_evidence
    }
}

/// Persistence contract for the canonical knowledge graph (RFC 0001 §9.1).
/// `TenantScope` is mandatory on every method; there is no implicit latest revision.
#[async_trait]
pub trait GraphStore: Send + Sync {
    /// Normalise, validate and atomically persist a syntax/derivation batch for `revision`.
    /// Re-committing an identical batch is a no-op (zero new rows).
    async fn commit_extraction(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        batch: &ExtractionBatch,
    ) -> Result<GraphCommitStats>;

    async fn load_entities(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Entity>>;

    async fn load_relationships(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Relationship>>;

    async fn load_evidence(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Evidence>>;

    /// Bounded breadth-first traversal at one revision.
    async fn traverse(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        request: &TraversalRequest,
    ) -> Result<Traversal>;

    /// Records what the semantic index of `revision` covers, replacing earlier values.
    async fn commit_coverage(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        coverage: &IndexCoverage,
    ) -> Result<()>;

    /// `None` when no coverage was recorded.
    async fn load_coverage(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<IndexCoverage>>;

    /// Removes the facts of a stale revision, so that it can be indexed again. Keeps
    /// its source snapshot. Returns `false` and changes nothing when it is not stale.
    async fn discard_index(&self, scope: &TenantScope, revision: &RevisionId) -> Result<bool>;
}

/// A commit this large changes the data enough to need new planner statistics.
const ANALYZE_AFTER_ROWS: u64 = 1_000;

/// Keeps one statement small enough for the memory of client and server.
const ROWS_PER_STATEMENT: usize = 5_000;

/// One column of `rows`, to be sent as an array.
pub(crate) fn column<'a, T, V>(rows: &'a [T], value: impl Fn(&'a T) -> V) -> Vec<V> {
    rows.iter().map(value).collect()
}

/// Gathers statistics for a table that never had any. Without them PostgreSQL checks
/// each foreign key by reading the whole project instead of one row, so the time to
/// store a project grows with the square of its size.
async fn analyze_if_new(tx: &mut PgConnection, table: &str, analyze: &'static str) -> Result<()> {
    let known: bool =
        sqlx::query_scalar("SELECT reltuples > 0 FROM pg_class WHERE oid = $1::text::regclass")
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
    if !known {
        sqlx::query(analyze).execute(tx).await?;
    }
    Ok(())
}

fn to_json(value: &impl serde::Serialize) -> Result<JsonValue> {
    serde_json::to_value(value).map_err(|err| GraphError::Storage(err.to_string()))
}

pub struct PostgresGraphStore {
    pool: PgPool,
    producers: Vec<ProducerRegistration>,
}

impl PostgresGraphStore {
    /// A store with no registered producers: `Verified` evidence is rejected.
    pub fn new(pool: PgPool) -> Self {
        Self::with_producers(pool, Vec::new())
    }

    /// Registrations are trust configuration supplied by the composition root,
    /// never taken from a batch. Only a registered verifier may emit `Verified`.
    pub fn with_producers(pool: PgPool, producers: Vec<ProducerRegistration>) -> Self {
        Self { pool, producers }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    async fn ensure_current(&self, scope: &TenantScope, revision: &RevisionId) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        state::ensure_current(&mut connection, scope, revision).await
    }

    /// Without statistics for new rows, PostgreSQL plans traversal as a scan of the
    /// whole project (measured: 249 ms instead of 1.4 ms). Autovacuum would refresh
    /// them only after a while.
    async fn refresh_statistics(&self) {
        // The data is already committed and correct, so a failure only costs speed.
        let _ = sqlx::query(
            "ANALYZE entity, entity_version, relationship, relationship_version, \
             evidence, relationship_evidence",
        )
        .execute(&self.pool)
        .await;
    }
}

fn grade_str(grade: EvidenceGrade) -> &'static str {
    match grade {
        EvidenceGrade::Inferred => "inferred",
        EvidenceGrade::Structural => "structural",
        EvidenceGrade::Declared => "declared",
        EvidenceGrade::Verified => "verified",
    }
}

fn parse_grade(value: Option<&str>) -> Option<EvidenceGrade> {
    value.map(|v| match v {
        "inferred" => EvidenceGrade::Inferred,
        "structural" => EvidenceGrade::Structural,
        "declared" => EvidenceGrade::Declared,
        "verified" => EvidenceGrade::Verified,
        _ => EvidenceGrade::Inferred,
    })
}

fn method_str(method: &EvidenceMethod) -> String {
    match method {
        EvidenceMethod::Extension(name) => format!("extension:{name}"),
        other => serde_json::to_value(other)
            .unwrap_or(JsonValue::Null)
            .as_str()
            .unwrap_or("")
            .to_owned(),
    }
}

fn parse_method(value: &str) -> EvidenceMethod {
    if let Some(name) = value.strip_prefix("extension:") {
        return EvidenceMethod::Extension(name.to_owned());
    }
    match value {
        "syntax_tree" => EvidenceMethod::SyntaxTree,
        "semantic_index" => EvidenceMethod::SemanticIndex,
        "manifest" => EvidenceMethod::Manifest,
        "document_reference" => EvidenceMethod::DocumentReference,
        "heuristic" => EvidenceMethod::Heuristic,
        "llm_inference" => EvidenceMethod::LlmInference,
        "runtime_observation" => EvidenceMethod::RuntimeObservation,
        "manual_assertion" => EvidenceMethod::ManualAssertion,
        other => EvidenceMethod::Extension(other.to_owned()),
    }
}

async fn ensure_scope(tx: &mut PgConnection, scope: &TenantScope) -> Result<()> {
    sqlx::query(
        "INSERT INTO tenant (tenant_id, name) VALUES ($1, $1) \
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO project (tenant_id, project_id, name) VALUES ($1, $2, $2) \
         ON CONFLICT (tenant_id, project_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn load_known_entities(
    tx: &mut PgConnection,
    scope: &TenantScope,
) -> Result<std::collections::BTreeMap<EntityKey, EntityKind>> {
    let rows =
        sqlx::query("SELECT entity_key, kind FROM entity WHERE tenant_id = $1 AND project_id = $2")
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .fetch_all(&mut *tx)
            .await?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let key: String = row.try_get(0)?;
        let kind: String = row.try_get(1)?;
        out.insert(EntityKey::from_raw(key), parse_entity_kind(&kind));
    }
    Ok(out)
}

fn parse_entity_kind(value: &str) -> EntityKind {
    match value {
        "repository" => EntityKind::Repository,
        "package" => EntityKind::Package,
        "module" => EntityKind::Module,
        "type" => EntityKind::Type,
        "function" => EntityKind::Function,
        "test" => EntityKind::Test,
        "config_key" => EntityKind::ConfigKey,
        "service" => EntityKind::Service,
        "doc_section" => EntityKind::DocSection,
        "external_dependency" => EntityKind::ExternalDependency,
        "package_version" => EntityKind::PackageVersion,
        other => EntityKind::Extension(other.to_owned()),
    }
}

pub(crate) fn parse_relationship_kind(value: &str) -> RelationshipKind {
    match value {
        "CONTAINS" => RelationshipKind::Contains,
        "DEFINES" => RelationshipKind::Defines,
        "REFERENCES" => RelationshipKind::References,
        "CALLS" => RelationshipKind::Calls,
        "IMPLEMENTS" => RelationshipKind::Implements,
        "EXTENDS" => RelationshipKind::Extends,
        "IMPORTS" => RelationshipKind::Imports,
        "DEPENDS_ON" => RelationshipKind::DependsOn,
        "TESTS" => RelationshipKind::Tests,
        "DOCUMENTS" => RelationshipKind::Documents,
        "CONFIGURES" => RelationshipKind::Configures,
        "SUPERSEDES" => RelationshipKind::Supersedes,
        "OVERRIDES" => RelationshipKind::Overrides,
        "OBSERVED_IN" => RelationshipKind::ObservedIn,
        "EXECUTED_AS" => RelationshipKind::ExecutedAs,
        "DEPLOYED_IN" => RelationshipKind::DeployedIn,
        other => RelationshipKind::Extension(other.to_owned()),
    }
}

#[async_trait]
impl GraphStore for PostgresGraphStore {
    async fn commit_extraction(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        batch: &ExtractionBatch,
    ) -> Result<GraphCommitStats> {
        let mut tx = self.pool.begin().await?;
        ensure_scope(&mut tx, scope).await?;
        state::ensure_current_for_change(&mut tx, scope, revision).await?;

        let (normalized, _) = normalize_batch(scope, batch)?;
        let known = load_known_entities(&mut tx, scope).await?;
        let opts = ValidationOptions::new(revision, &known, &self.producers);
        let (validated, _) = validate_batch(&normalized, &opts)?;

        let mut stats = GraphCommitStats::default();
        let tenant = scope.tenant_id.as_str();
        let project = scope.project_id.as_str();
        let rev = revision.as_str();

        // One statement for many rows: a round trip for each row was the slowest step.
        for rows in validated.evidence.chunks(ROWS_PER_STATEMENT) {
            let references = rows
                .iter()
                .map(|e| to_json(&e.reference))
                .collect::<Result<Vec<_>>>()?;
            stats.new_evidence += sqlx::query(
                "INSERT INTO evidence \
                 (tenant_id, project_id, evidence_id, method, static_grade, confidence, \
                  producer_name, producer_version, revision_id, reference_locator, reference_json) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[], $5::text[], $6::real[], \
                  $7::text[], $8::text[], $9::text[], $10::text[], $11::jsonb[]) \
                 ON CONFLICT (tenant_id, project_id, evidence_id) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(column(rows, |e| e.id.as_str()))
            .bind(column(rows, |e| method_str(&e.method)))
            .bind(column(rows, |e| e.static_grade.map(grade_str)))
            .bind(column(rows, |e| e.confidence))
            .bind(column(rows, |e| e.producer.name.as_str()))
            .bind(column(rows, |e| e.producer.version.as_str()))
            .bind(column(rows, |e| e.revision.as_str()))
            .bind(column(rows, |e| canonical_evidence_ref(&e.reference)))
            .bind(references)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }

        analyze_if_new(&mut tx, "evidence", "ANALYZE evidence").await?;
        analyze_if_new(&mut tx, "artifact", "ANALYZE artifact").await?;

        for rows in validated.entities.chunks(ROWS_PER_STATEMENT) {
            let keys = column(rows, |e| e.key.as_str());
            stats.new_entities += sqlx::query(
                "INSERT INTO entity \
                 (tenant_id, project_id, entity_key, kind, name, qualified_name) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[], $5::text[], $6::text[]) \
                 ON CONFLICT (tenant_id, project_id, entity_key) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(&keys)
            .bind(column(rows, |e| e.kind.as_str()))
            .bind(column(rows, |e| e.name.as_str()))
            .bind(column(rows, |e| e.qualified_name.as_str()))
            .execute(&mut *tx)
            .await?
            .rows_affected();

            let span = |value: fn(&SourceSpan) -> u32| {
                column(rows, |e| e.location.as_ref().map(|s| i64::from(value(s))))
            };
            let symbols = column(rows, |e| e.symbol.as_ref().map(|s| s.0.as_str()));
            let signatures = column(rows, |e| e.signature.as_deref());
            let hashes = column(rows, |e| e.content_hash.as_deref());
            let inserted = sqlx::query(
                "INSERT INTO entity_version \
                 (tenant_id, project_id, revision_id, entity_key, artifact_id, \
                  start_byte, end_byte, start_line, start_col, end_line, end_col, \
                  valid_from, valid_to, symbol, signature, content_hash) \
                 SELECT $1, $2, $3, * FROM unnest($4::text[], $5::text[], $6::bigint[], \
                  $7::bigint[], $8::bigint[], $9::bigint[], $10::bigint[], $11::bigint[], \
                  $12::bigint[], $13::bigint[], $14::text[], $15::text[], $16::text[]) \
                 ON CONFLICT (tenant_id, project_id, entity_key, revision_id) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(rev)
            .bind(&keys)
            .bind(column(rows, |e| {
                e.location.as_ref().map(|s| s.artifact_id.as_str())
            }))
            .bind(span(|s| s.start_byte))
            .bind(span(|s| s.end_byte))
            .bind(span(|s| s.start_line))
            .bind(span(|s| s.start_col))
            .bind(span(|s| s.end_line))
            .bind(span(|s| s.end_col))
            .bind(column(rows, |e| e.valid.start as i64))
            .bind(column(rows, |e| e.valid.end.map(|v| v as i64)))
            .bind(&symbols)
            .bind(&signatures)
            .bind(&hashes)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            stats.new_entity_versions += inserted;
            if inserted < rows.len() as u64 {
                // A later stage of the same revision may add what an earlier one
                // could not know (e.g. the SCIP symbol). Known values are kept.
                sqlx::query(
                    "UPDATE entity_version v \
                     SET symbol = COALESCE(v.symbol, n.symbol), \
                         signature = COALESCE(v.signature, n.signature), \
                         content_hash = COALESCE(v.content_hash, n.content_hash) \
                     FROM unnest($4::text[], $5::text[], $6::text[], $7::text[]) \
                       AS n(entity_key, symbol, signature, content_hash) \
                     WHERE v.tenant_id = $1 AND v.project_id = $2 AND v.revision_id = $3 \
                       AND v.entity_key = n.entity_key \
                       AND ((v.symbol IS NULL AND n.symbol IS NOT NULL) \
                         OR (v.signature IS NULL AND n.signature IS NOT NULL) \
                         OR (v.content_hash IS NULL AND n.content_hash IS NOT NULL))",
                )
                .bind(tenant)
                .bind(project)
                .bind(rev)
                .bind(&keys)
                .bind(&symbols)
                .bind(&signatures)
                .bind(&hashes)
                .execute(&mut *tx)
                .await?;
            }
        }
        analyze_if_new(&mut tx, "entity", "ANALYZE entity").await?;

        for rows in validated.relationships.chunks(ROWS_PER_STATEMENT) {
            stats.new_relationships += sqlx::query(
                "INSERT INTO relationship \
                 (tenant_id, project_id, relationship_id, kind, source_entity_key, \
                  target_entity_key, valid_from, valid_to) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], \
                  $7::bigint[], $8::bigint[]) \
                 ON CONFLICT (tenant_id, project_id, relationship_id) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(column(rows, |r| r.id.as_str()))
            .bind(column(rows, |r| r.kind.as_str()))
            .bind(column(rows, |r| r.source.as_str()))
            .bind(column(rows, |r| r.target.as_str()))
            .bind(column(rows, |r| r.valid.start as i64))
            .bind(column(rows, |r| r.valid.end.map(|v| v as i64)))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        analyze_if_new(&mut tx, "relationship", "ANALYZE relationship").await?;
        for rows in validated.relationships.chunks(ROWS_PER_STATEMENT) {
            let attrs = rows
                .iter()
                .map(|r| to_json(&r.attrs))
                .collect::<Result<Vec<_>>>()?;
            stats.new_relationship_versions += sqlx::query(
                "INSERT INTO relationship_version \
                 (tenant_id, project_id, revision_id, relationship_id, valid_from, valid_to, attrs) \
                 SELECT $1, $2, $3, * FROM unnest($4::text[], $5::bigint[], $6::bigint[], $7::jsonb[]) \
                 ON CONFLICT (tenant_id, project_id, relationship_id, revision_id) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(rev)
            .bind(column(rows, |r| r.id.as_str()))
            .bind(column(rows, |r| r.valid.start as i64))
            .bind(column(rows, |r| r.valid.end.map(|v| v as i64)))
            .bind(attrs)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }

        let links: Vec<(&str, &str)> = (validated.relationships.iter())
            .flat_map(|r| r.evidence.iter().map(|e| (r.id.as_str(), e.as_str())))
            .collect();
        for rows in links.chunks(ROWS_PER_STATEMENT) {
            stats.new_relationship_evidence += sqlx::query(
                "INSERT INTO relationship_evidence \
                 (tenant_id, project_id, relationship_id, evidence_id) \
                 SELECT $1, $2, * FROM unnest($3::text[], $4::text[]) \
                 ON CONFLICT (tenant_id, project_id, relationship_id, evidence_id) DO NOTHING",
            )
            .bind(tenant)
            .bind(project)
            .bind(column(rows, |l| l.0))
            .bind(column(rows, |l| l.1))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }

        // Syntax extraction advances pending -> syntax_ready; never downgrades.
        sqlx::query(
            "UPDATE revision SET readiness = 'syntax_ready', graph_model = $4 \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
               AND readiness = 'pending'",
        )
        .bind(tenant)
        .bind(project)
        .bind(rev)
        .bind(GRAPH_MODEL_VERSION)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        if stats.total_new_rows() >= ANALYZE_AFTER_ROWS {
            self.refresh_statistics().await;
        }
        Ok(stats)
    }

    async fn load_entities(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Entity>> {
        self.ensure_current(scope, revision).await?;
        let rows = sqlx::query(
            "SELECT e.entity_key, e.kind, e.name, e.qualified_name, v.symbol, v.signature, \
                    v.artifact_id, v.start_byte, v.end_byte, v.start_line, v.start_col, \
                    v.end_line, v.end_col, v.valid_from, v.valid_to, v.content_hash \
             FROM entity e \
             JOIN entity_version v \
               ON e.tenant_id = v.tenant_id AND e.project_id = v.project_id \
                  AND e.entity_key = v.entity_key \
             WHERE e.tenant_id = $1 AND e.project_id = $2 AND v.revision_id = $3 \
             ORDER BY e.entity_key",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let artifact_id: Option<String> = row.try_get(6)?;
            let start_byte: Option<i64> = row.try_get(7)?;
            let end_byte: Option<i64> = row.try_get(8)?;
            let start_line: Option<i64> = row.try_get(9)?;
            let start_col: Option<i64> = row.try_get(10)?;
            let end_line: Option<i64> = row.try_get(11)?;
            let end_col: Option<i64> = row.try_get(12)?;
            let location = match (
                artifact_id,
                start_byte,
                end_byte,
                start_line,
                start_col,
                end_line,
                end_col,
            ) {
                (Some(artifact_id), Some(sb), Some(eb), Some(sl), Some(sc), Some(el), Some(ec)) => {
                    Some(SourceSpan {
                        artifact_id: ArtifactId::from_raw(artifact_id),
                        start_byte: sb as u32,
                        end_byte: eb as u32,
                        start_line: sl as u32,
                        start_col: sc as u32,
                        end_line: el as u32,
                        end_col: ec as u32,
                    })
                }
                _ => None,
            };
            let valid_from: i64 = row.try_get(13)?;
            let valid_to: Option<i64> = row.try_get(14)?;
            out.push(Entity {
                key: EntityKey::from_raw(row.try_get::<String, _>(0)?),
                kind: parse_entity_kind(&row.try_get::<String, _>(1)?),
                name: row.try_get(2)?,
                qualified_name: row.try_get(3)?,
                symbol: row.try_get::<Option<String>, _>(4)?.map(SymbolId),
                signature: row.try_get(5)?,
                content_hash: row.try_get(15)?,
                location,
                valid: RevisionRange::new(valid_from as u64, valid_to.map(|v| v as u64))?,
            });
        }
        Ok(out)
    }

    async fn load_relationships(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Relationship>> {
        self.ensure_current(scope, revision).await?;
        let rows = sqlx::query(
            "SELECT r.relationship_id, r.kind, r.source_entity_key, r.target_entity_key, \
                    v.attrs, v.valid_from, v.valid_to \
             FROM relationship r \
             JOIN relationship_version v \
               ON r.tenant_id = v.tenant_id AND r.project_id = v.project_id \
                  AND r.relationship_id = v.relationship_id \
             WHERE r.tenant_id = $1 AND r.project_id = $2 AND v.revision_id = $3 \
             ORDER BY r.relationship_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&self.pool)
        .await?;

        let evidence_rows = sqlx::query(
            "SELECT re.relationship_id, re.evidence_id \
             FROM relationship_evidence re \
             JOIN relationship_version v \
               ON re.tenant_id = v.tenant_id AND re.project_id = v.project_id \
                  AND re.relationship_id = v.relationship_id \
             JOIN evidence e \
               ON re.tenant_id = e.tenant_id AND re.project_id = e.project_id \
                  AND re.evidence_id = e.evidence_id AND e.revision_id = v.revision_id \
             WHERE re.tenant_id = $1 AND re.project_id = $2 AND v.revision_id = $3 \
             ORDER BY re.relationship_id, re.evidence_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&self.pool)
        .await?;

        let mut by_rel: std::collections::BTreeMap<String, Vec<EvidenceId>> =
            std::collections::BTreeMap::new();
        for row in evidence_rows {
            let rel_id: String = row.try_get(0)?;
            let ev_id: String = row.try_get(1)?;
            by_rel
                .entry(rel_id)
                .or_default()
                .push(EvidenceId::from_raw(ev_id));
        }

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get(0)?;
            let attrs: JsonValue = row.try_get(4)?;
            let attrs: cie_core::Attributes = serde_json::from_value(attrs)
                .map_err(|err| GraphError::Storage(err.to_string()))?;
            let valid_from: i64 = row.try_get(5)?;
            let valid_to: Option<i64> = row.try_get(6)?;
            out.push(Relationship {
                id: RelationshipId::from_raw(id.clone()),
                kind: parse_relationship_kind(&row.try_get::<String, _>(1)?),
                source: EntityKey::from_raw(row.try_get::<String, _>(2)?),
                target: EntityKey::from_raw(row.try_get::<String, _>(3)?),
                attrs,
                valid: RevisionRange::new(valid_from as u64, valid_to.map(|v| v as u64))?,
                evidence: by_rel.remove(&id).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    async fn load_evidence(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Vec<Evidence>> {
        self.ensure_current(scope, revision).await?;
        let rows = sqlx::query(
            "SELECT evidence_id, method, static_grade, confidence, producer_name, \
                    producer_version, revision_id, reference_json \
             FROM evidence \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
             ORDER BY evidence_id",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let reference: EvidenceRef = serde_json::from_value(row.try_get(7)?)
                .map_err(|err| GraphError::Storage(err.to_string()))?;
            out.push(Evidence {
                id: EvidenceId::from_raw(row.try_get::<String, _>(0)?),
                method: parse_method(&row.try_get::<String, _>(1)?),
                static_grade: parse_grade(row.try_get::<Option<String>, _>(2)?.as_deref()),
                confidence: row.try_get(3)?,
                producer: cie_core::ProducerRef::new(
                    row.try_get::<String, _>(4)?,
                    row.try_get::<String, _>(5)?,
                ),
                revision: RevisionId::from_raw(row.try_get::<String, _>(6)?),
                reference,
            });
        }
        Ok(out)
    }

    async fn traverse(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        request: &TraversalRequest,
    ) -> Result<Traversal> {
        crate::traversal::traverse(&self.pool, scope, revision, request).await
    }

    async fn commit_coverage(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        coverage: &IndexCoverage,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        state::ensure_current_for_change(&mut tx, scope, revision).await?;
        state::store_coverage(&mut tx, scope, revision, coverage).await?;
        Ok(tx.commit().await?)
    }

    async fn load_coverage(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<IndexCoverage>> {
        let mut tx = self.pool.begin().await?;
        state::ensure_current(&mut tx, scope, revision).await?;
        state::load_coverage(&mut tx, scope, revision).await
    }

    async fn discard_index(&self, scope: &TenantScope, revision: &RevisionId) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let discarded = state::discard(&mut tx, scope, revision).await?;
        tx.commit().await?;
        Ok(discarded)
    }
}

/// Convenience query over loaded rows applying `min_grade` (static only) and
/// `runtime` selection (RFC 0001 §6).
pub fn filter_relationships(
    relationships: &[Relationship],
    evidence: &[Evidence],
    min_grade: EvidenceGrade,
    runtime: RuntimeMode,
) -> Vec<Relationship> {
    let map: std::collections::BTreeMap<EvidenceId, Evidence> =
        evidence.iter().map(|e| (e.id.clone(), e.clone())).collect();
    cie_relationships::select_by_grade(relationships, &map, min_grade, runtime)
}
