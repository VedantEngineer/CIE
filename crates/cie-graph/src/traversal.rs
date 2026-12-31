//! Bounded breadth-first traversal of one revision's graph (ADR 0017).

use crate::graph::{GraphError, Result, parse_relationship_kind};
use async_trait::async_trait;
use cie_core::{
    EntityKey, EvidenceGrade, IndexCoverage, RelationshipId, RelationshipKind, RevisionId,
    RuntimeMode, SemanticCoverage, TenantScope,
};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Direction {
    /// From source to target: what an entity uses.
    #[default]
    Outgoing,
    /// From target to source: what uses an entity.
    Incoming,
    Both,
}

/// Every limit is lowered to its maximum when it is above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversalLimits {
    pub max_depth: u32,
    /// Relationships followed from one entity; the best graded come first.
    pub max_fan_out: u32,
    pub max_nodes: u32,
    pub timeout: Duration,
}

impl TraversalLimits {
    pub const MAX: Self = Self {
        max_depth: 16,
        max_fan_out: 1_000,
        max_nodes: 10_000,
        timeout: Duration::from_secs(30),
    };

    fn clamped(&self) -> Self {
        Self {
            max_depth: self.max_depth.min(Self::MAX.max_depth),
            max_fan_out: self.max_fan_out.min(Self::MAX.max_fan_out),
            max_nodes: self.max_nodes.min(Self::MAX.max_nodes),
            timeout: self.timeout.min(Self::MAX.timeout),
        }
    }
}

impl Default for TraversalLimits {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_fan_out: 50,
            max_nodes: 500,
            timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversalRequest {
    pub start: Vec<EntityKey>,
    pub direction: Direction,
    /// Empty means every kind.
    pub kinds: Vec<RelationshipKind>,
    /// Applies to static relationships only, as everywhere (RFC 0001 §6).
    /// Guesses are returned only when this is set to `Inferred` (ADR 0018).
    pub min_grade: EvidenceGrade,
    pub runtime: RuntimeMode,
    pub limits: TraversalLimits,
}

impl Default for TraversalRequest {
    fn default() -> Self {
        Self {
            start: Vec::new(),
            direction: Direction::default(),
            kinds: Vec::new(),
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            runtime: RuntimeMode::default(),
            limits: TraversalLimits::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversedNode {
    pub key: EntityKey,
    /// Shortest distance from a start entity.
    pub depth: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversedEdge {
    pub id: RelationshipId,
    pub kind: RelationshipKind,
    pub source: EntityKey,
    pub target: EntityKey,
    /// `None` for runtime relationships.
    pub grade: Option<EvidenceGrade>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TraversalLimit {
    Depth,
    FanOut,
    Nodes,
    Timeout,
}

/// Relationships that a semantic index finds, or that follow from calls it resolves.
pub fn needs_index(request: &TraversalRequest) -> bool {
    use RelationshipKind as K;
    let semantic = |kind: &K| {
        matches!(
            kind,
            K::Calls
                | K::References
                | K::Defines
                | K::Implements
                | K::Extends
                | K::Overrides
                | K::Tests
        )
    };
    request.runtime != RuntimeMode::Only
        && (request.kinds.is_empty() || request.kinds.iter().any(semantic))
}

/// Check `is_complete` before treating this as everything there is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct Traversal {
    /// Nearest first.
    pub nodes: Vec<TraversedNode>,
    /// Followed relationships; both ends are in `nodes`.
    pub edges: Vec<TraversedEdge>,
    /// Limits that left something out.
    pub limits_hit: BTreeSet<TraversalLimit>,
    /// Start entities that do not exist at the revision. An empty result for them
    /// does not mean that nothing is connected.
    pub missing_start: Vec<EntityKey>,
    pub coverage: SemanticCoverage,
}

impl Traversal {
    /// Whether the stored graph holds more than was returned.
    pub fn truncated(&self) -> bool {
        !self.limits_hit.is_empty()
    }

    /// Whether nothing is known to be missing: no limit was reached, every start entity
    /// exists, and the index covered the whole revision.
    pub fn is_complete(&self) -> bool {
        let covered = matches!(
            self.coverage,
            SemanticCoverage::Complete | SemanticCoverage::NotNeeded
        );
        !self.truncated() && self.missing_start.is_empty() && covered
    }
}

/// One level: relationships at the frontier, at most `$9` per entity, best graded
/// first. Both ends must exist at the revision.
const EXPAND: &str = "\
WITH frontier AS (SELECT key, ord FROM unnest($4::text[]) WITH ORDINALITY AS f(key, ord))
SELECT f.key, e.relationship_id, e.kind, e.source_entity_key, e.target_entity_key, e.rank, e.other
FROM frontier f
CROSS JOIN LATERAL (
    SELECT c.*, g.rank
    FROM (
        SELECT r.relationship_id, r.kind, r.source_entity_key, r.target_entity_key,
               r.target_entity_key AS other
        FROM relationship r
        WHERE $5 AND r.tenant_id = $1 AND r.project_id = $2 AND r.source_entity_key = f.key
        UNION ALL
        SELECT r.relationship_id, r.kind, r.source_entity_key, r.target_entity_key,
               r.source_entity_key AS other
        FROM relationship r
        WHERE $6 AND r.tenant_id = $1 AND r.project_id = $2 AND r.target_entity_key = f.key
          AND NOT ($5 AND r.source_entity_key = f.key)
    ) c
    JOIN relationship_version v
      ON v.tenant_id = $1 AND v.project_id = $2
     AND v.relationship_id = c.relationship_id AND v.revision_id = $3
    JOIN entity_version n
      ON n.tenant_id = $1 AND n.project_id = $2
     AND n.entity_key = c.other AND n.revision_id = $3
    CROSS JOIN LATERAL (
        SELECT max(CASE ev.static_grade WHEN 'inferred' THEN 0 WHEN 'structural' THEN 1
                                        WHEN 'declared' THEN 2 WHEN 'verified' THEN 3 END) AS rank
        FROM relationship_evidence re
        JOIN evidence ev
          ON ev.tenant_id = $1 AND ev.project_id = $2
         AND ev.evidence_id = re.evidence_id AND ev.revision_id = $3
        WHERE re.tenant_id = $1 AND re.project_id = $2
          AND re.relationship_id = c.relationship_id
    ) g
    WHERE (cardinality($7::text[]) = 0 OR c.kind = ANY($7))
      AND CASE WHEN c.kind IN ('OBSERVED_IN', 'EXECUTED_AS', 'DEPLOYED_IN')
               THEN $10 ELSE $11 AND g.rank >= $8 END
    ORDER BY g.rank DESC NULLS LAST, c.relationship_id
    LIMIT $9
) e
ORDER BY f.ord, e.rank DESC NULLS LAST, e.relationship_id";

const GRADES: [EvidenceGrade; 4] = [
    EvidenceGrade::Inferred,
    EvidenceGrade::Structural,
    EvidenceGrade::Declared,
    EvidenceGrade::Verified,
];

/// A relationship seen from one of its ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundEdge {
    pub from: EntityKey,
    pub other: EntityKey,
    pub edge: TraversedEdge,
}

/// One revision's graph, read in one state of the database.
#[async_trait]
pub trait GraphLevels: Send {
    /// `None` when none was recorded.
    async fn coverage(&mut self) -> Result<Option<IndexCoverage>>;

    /// Those of `keys` that the revision has, sorted.
    async fn present(&mut self, keys: &[EntityKey]) -> Result<Vec<EntityKey>>;

    /// Relationships at the entities of `frontier`, in the order of `frontier`, for each
    /// entity the best graded first and then by identifier, and at most `per_node` of them.
    /// `None` when the time ran out.
    async fn expand(
        &mut self,
        request: &TraversalRequest,
        frontier: &[EntityKey],
        per_node: usize,
        deadline: Instant,
    ) -> Result<Option<Vec<FoundEdge>>>;
}

fn is_timeout(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|e| e.code());
    code.is_some_and(|code| code == "57014") // query_canceled
}

/// Lets the database stop a statement at the deadline. `false` when it has passed.
async fn set_deadline(tx: &mut PgConnection, deadline: Instant) -> Result<bool> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Ok(false);
    }
    // Zero would mean no limit.
    let millis = left.as_millis().max(1);
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(millis.to_string())
        .execute(tx)
        .await?;
    Ok(true)
}

/// Relationships at `frontier`, or `None` when time ran out.
async fn expand(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
    request: &TraversalRequest,
    frontier: &[EntityKey],
    per_node: usize,
    deadline: Instant,
) -> Result<Option<Vec<FoundEdge>>> {
    if !set_deadline(tx, deadline).await? {
        return Ok(None);
    }
    let frontier: Vec<&str> = frontier.iter().map(EntityKey::as_str).collect();
    let kinds: Vec<&str> = request.kinds.iter().map(|k| k.as_str()).collect();
    let min_rank = i32::from(request.min_grade.rank());
    let rows = sqlx::query(EXPAND)
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .bind(frontier)
        .bind(request.direction != Direction::Incoming)
        .bind(request.direction != Direction::Outgoing)
        .bind(kinds)
        .bind(min_rank)
        .bind(per_node as i64)
        .bind(request.runtime != RuntimeMode::Exclude)
        .bind(request.runtime != RuntimeMode::Only)
        .fetch_all(tx)
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) if is_timeout(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let rank: Option<i32> = row.try_get(5)?;
        let kind = parse_relationship_kind(&row.try_get::<String, _>(2)?);
        let grade = rank.and_then(|rank| GRADES.get(rank as usize).copied());
        out.push(FoundEdge {
            from: EntityKey::from_raw(row.try_get::<String, _>(0)?),
            other: EntityKey::from_raw(row.try_get::<String, _>(6)?),
            edge: TraversedEdge {
                id: RelationshipId::from_raw(row.try_get::<String, _>(1)?),
                grade: grade.filter(|_| !kind.is_runtime()),
                kind,
                source: EntityKey::from_raw(row.try_get::<String, _>(3)?),
                target: EntityKey::from_raw(row.try_get::<String, _>(4)?),
            },
        });
    }
    Ok(Some(out))
}

struct PostgresLevels<'a> {
    tx: Transaction<'a, Postgres>,
    scope: &'a TenantScope,
    revision: &'a RevisionId,
}

#[async_trait]
impl GraphLevels for PostgresLevels<'_> {
    async fn coverage(&mut self) -> Result<Option<IndexCoverage>> {
        crate::state::load_coverage(&mut self.tx, self.scope, self.revision).await
    }

    async fn present(&mut self, keys: &[EntityKey]) -> Result<Vec<EntityKey>> {
        let keys: Vec<&str> = keys.iter().map(EntityKey::as_str).collect();
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT entity_key FROM entity_version \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 \
             AND entity_key = ANY($4) ORDER BY entity_key",
        )
        .bind(self.scope.tenant_id.as_str())
        .bind(self.scope.project_id.as_str())
        .bind(self.revision.as_str())
        .bind(keys)
        .fetch_all(&mut *self.tx)
        .await?;
        Ok(found.into_iter().map(EntityKey::from_raw).collect())
    }

    async fn expand(
        &mut self,
        request: &TraversalRequest,
        frontier: &[EntityKey],
        per_node: usize,
        deadline: Instant,
    ) -> Result<Option<Vec<FoundEdge>>> {
        let (scope, revision) = (self.scope, self.revision);
        expand(
            &mut self.tx,
            scope,
            revision,
            request,
            frontier,
            per_node,
            deadline,
        )
        .await
    }
}

pub(crate) async fn traverse(
    pool: &PgPool,
    scope: &TenantScope,
    revision: &RevisionId,
    request: &TraversalRequest,
) -> Result<Traversal> {
    let limits = request.limits.clamped();
    let deadline = Instant::now() + limits.timeout;
    let mut out = Traversal::default();
    let Ok(connection) = tokio::time::timeout(limits.timeout, pool.acquire()).await else {
        out.limits_hit.insert(TraversalLimit::Timeout);
        return Ok(out);
    };
    let mut connection = connection?;
    // One snapshot, so that all levels see the same graph.
    let mut tx = connection
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    crate::state::ensure_current(&mut tx, scope, revision).await?;
    let mut levels = PostgresLevels {
        tx,
        scope,
        revision,
    };
    let out = walk(&mut levels, request, deadline).await?;
    // Read only; nothing to commit.
    match levels.tx.rollback().await {
        Err(error) if !is_timeout(&error) => Err(GraphError::from(error)),
        _ => Ok(out),
    }
}

/// Walks the graph breadth first until nothing is left or a limit is reached. Running out of
/// time is not an error: what was found so far is returned and `Timeout` is reported.
pub async fn traverse_levels(
    levels: &mut dyn GraphLevels,
    request: &TraversalRequest,
) -> Result<Traversal> {
    let deadline = Instant::now() + request.limits.clamped().timeout;
    walk(levels, request, deadline).await
}

async fn walk(
    levels: &mut dyn GraphLevels,
    request: &TraversalRequest,
    deadline: Instant,
) -> Result<Traversal> {
    let limits = request.limits.clamped();
    let coverage = if !needs_index(request) {
        SemanticCoverage::NotNeeded
    } else {
        match levels.coverage().await? {
            None => SemanticCoverage::Unknown,
            Some(found) if found.is_complete() => SemanticCoverage::Complete,
            Some(found) => SemanticCoverage::Partial {
                unindexed_files: found.unindexed_files.len(),
                unresolved_calls: found.unresolved_calls,
            },
        }
    };
    let mut out = Traversal {
        coverage,
        ..Default::default()
    };

    let present = levels.present(&request.start).await?;
    let found: BTreeSet<&EntityKey> = present.iter().collect();
    let is_missing = |key: &&EntityKey| !found.contains(key);
    out.missing_start = request.start.iter().filter(is_missing).cloned().collect();

    let max_nodes = limits.max_nodes as usize;
    if present.len() > max_nodes {
        out.limits_hit.insert(TraversalLimit::Nodes);
    }
    let mut frontier: Vec<EntityKey> = present.into_iter().take(max_nodes).collect();
    let mut seen: BTreeSet<EntityKey> = frontier.iter().cloned().collect();
    let mut edges: BTreeSet<RelationshipId> = BTreeSet::new();
    let node = |key: &EntityKey, depth| TraversedNode {
        key: key.clone(),
        depth,
    };
    out.nodes.extend(frontier.iter().map(|key| node(key, 0)));

    let mut depth = 0;
    while !frontier.is_empty() {
        // One more than allowed tells whether something was left out.
        let per_node = limits.max_fan_out as usize + 1;
        let found = levels
            .expand(request, &frontier, per_node, deadline)
            .await?;
        let Some(found) = found else {
            out.limits_hit.insert(TraversalLimit::Timeout);
            break;
        };
        // The level after the last is read only to see whether anything is there.
        let last = depth == limits.max_depth;
        depth += 1;
        let mut used: BTreeMap<EntityKey, u32> = BTreeMap::new();
        let mut next = Vec::new();
        for FoundEdge { from, other, edge } in found {
            if last {
                if edges.contains(&edge.id) {
                    continue;
                }
                out.limits_hit.insert(TraversalLimit::Depth);
                break;
            }
            let used = used.entry(from).or_default();
            *used += 1;
            if *used > limits.max_fan_out {
                out.limits_hit.insert(TraversalLimit::FanOut);
                continue;
            }
            if !seen.contains(&other) {
                if seen.len() >= max_nodes {
                    out.limits_hit.insert(TraversalLimit::Nodes);
                    continue;
                }
                seen.insert(other.clone());
                out.nodes.push(node(&other, depth));
                next.push(other);
            }
            if edges.insert(edge.id.clone()) {
                out.edges.push(edge);
            }
        }
        if last {
            break;
        }
        frontier = next;
    }
    Ok(out)
}
