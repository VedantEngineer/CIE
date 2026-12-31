//! Bounded breadth-first traversal of one revision's graph (ADR 0017).

use crate::graph::Result;
use async_trait::async_trait;
use cie_core::{
    EntityKey, EvidenceGrade, Gap, IndexCoverage, Reading, RelationshipId, RelationshipKind,
    RuntimeMode, SemanticCoverage,
};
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
    pub reading: Reading,
    /// Whether something that was asked for may stand in one of the gaps.
    pub gaps_matter: bool,
}

impl Traversal {
    /// Whether the stored graph holds more than was returned.
    pub fn truncated(&self) -> bool {
        !self.limits_hit.is_empty()
    }

    /// Whether nothing is known to be missing: no limit was reached, every start entity
    /// exists, the files that matter were read to their end, and the index covered all of them.
    pub fn is_complete(&self) -> bool {
        let covered = matches!(
            self.coverage,
            SemanticCoverage::Complete | SemanticCoverage::NotNeeded
        );
        !self.truncated() && self.missing_start.is_empty() && covered && !self.gaps_matter
    }
}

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

    /// How the files were read by the syntax stage and, if it is used, by the semantic one.
    async fn reading(&mut self, semantic: bool) -> Result<Reading>;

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
    let reading = levels.reading(needs_index(request)).await?;
    // Documents say nothing about code.
    let documents =
        request.kinds.is_empty() || request.kinds.contains(&RelationshipKind::Documents);
    let matters = |gap: &Gap| documents || gap.is_in_code();
    let mut out = Traversal {
        coverage,
        gaps_matter: reading.gaps.iter().any(matters),
        reading,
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
