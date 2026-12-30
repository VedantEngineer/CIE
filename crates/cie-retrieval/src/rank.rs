//! Merges ranked lists and spreads scores through the graph.

use cie_core::{CandidateSource, EntityKey, InclusionReason};
use cie_graph::Traversal;
use std::collections::{BTreeMap, BTreeSet};

/// Usual constant of reciprocal rank fusion (ADR 0020).
const RRF_K: f64 = 60.0;

/// What is left of a score after one relationship.
const DECAY: f64 = 0.5;

#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub score: f64,
    pub reasons: Vec<InclusionReason>,
}

pub type Candidates = BTreeMap<EntityKey, Candidate>;

fn gain(rank: usize) -> f64 {
    1.0 / (RRF_K + rank as f64)
}

/// Adds one ranked list, best first. Only the first place of an entity counts.
pub fn add_list(into: &mut Candidates, source: CandidateSource, list: &[EntityKey]) {
    let mut seen = BTreeSet::new();
    for key in list {
        if !seen.insert(key) {
            continue;
        }
        let rank = seen.len();
        let candidate = into.entry(key.clone()).or_default();
        candidate.score += gain(rank);
        candidate.reasons.push(InclusionReason::Match {
            source,
            rank: rank as u32,
        });
    }
}

/// Best first; equal scores are ordered by key.
pub fn best(candidates: &Candidates) -> Vec<(&EntityKey, f64)> {
    let mut out: Vec<_> = candidates.iter().map(|(k, c)| (k, c.score)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    out
}

/// For each entity the relationship that first reached it from `start`.
fn reached(start: &EntityKey, graph: &Traversal) -> BTreeMap<EntityKey, InclusionReason> {
    let mut neighbours: BTreeMap<&EntityKey, Vec<(&EntityKey, usize, bool)>> = BTreeMap::new();
    for (at, edge) in graph.edges.iter().enumerate() {
        let (source, target) = (&edge.source, &edge.target);
        neighbours
            .entry(source)
            .or_default()
            .push((target, at, true));
        neighbours
            .entry(target)
            .or_default()
            .push((source, at, false));
    }
    let mut out = BTreeMap::new();
    let (mut frontier, mut depth) = (vec![start], 0);
    while !frontier.is_empty() {
        depth += 1;
        let mut next = Vec::new();
        for from in frontier {
            for (to, at, outgoing) in neighbours.get(from).into_iter().flatten() {
                if *to == start || out.contains_key(*to) {
                    continue;
                }
                let edge = &graph.edges[*at];
                let reason = InclusionReason::Path {
                    from: from.clone(),
                    kind: edge.kind.clone(),
                    outgoing: *outgoing,
                    grade: edge.grade,
                    depth,
                };
                out.insert((*to).clone(), reason);
                next.push(*to);
            }
        }
        frontier = next;
    }
    out
}

fn depth(reason: &InclusionReason) -> u32 {
    match reason {
        InclusionReason::Path { depth, .. } => *depth,
        _ => 0,
    }
}

/// Adds the entities around `seeds` as one more ranked list. An entity close to several
/// good seeds comes before one close to a single seed.
pub fn add_graph(into: &mut Candidates, seeds: &[(EntityKey, f64)], graph: &Traversal, hops: u32) {
    let mut found: BTreeMap<EntityKey, (f64, f64, InclusionReason)> = BTreeMap::new();
    for (seed, score) in seeds {
        for (key, reason) in reached(seed, graph) {
            // The traversal starts at all seeds, so a chain between them can be longer.
            if depth(&reason) > hops {
                continue;
            }
            let gain = score * DECAY.powi(depth(&reason) as i32);
            let entry = found.entry(key).or_insert((0.0, 0.0, reason.clone()));
            entry.0 += gain;
            if gain > entry.1 {
                (entry.1, entry.2) = (gain, reason);
            }
        }
    }
    let mut list: Vec<_> = found.into_iter().collect();
    list.sort_by(|(key_a, a), (key_b, b)| b.0.total_cmp(&a.0).then_with(|| key_a.cmp(key_b)));
    let keys: Vec<EntityKey> = list.iter().map(|(key, _)| key.clone()).collect();
    add_list(into, CandidateSource::Graph, &keys);
    for (key, (_, _, reason)) in list {
        if let Some(candidate) = into.get_mut(&key) {
            candidate.reasons.push(reason);
        }
    }
}

/// Entities of a traversal from one subject, nearest first, each with its path.
pub fn around(start: &EntityKey, graph: &Traversal) -> Vec<(EntityKey, Candidate)> {
    let mut found: Vec<_> = reached(start, graph).into_iter().collect();
    let grade = |reason: &InclusionReason| match reason {
        InclusionReason::Path { grade, .. } => *grade,
        _ => None,
    };
    found.sort_by(|(key_a, a), (key_b, b)| {
        let nearer = depth(a).cmp(&depth(b));
        let surer = grade(b).cmp(&grade(a));
        nearer.then(surer).then_with(|| key_a.cmp(key_b))
    });
    let subject = Candidate {
        score: 1.0,
        reasons: vec![InclusionReason::Subject],
    };
    let mut out = vec![(start.clone(), subject)];
    out.extend(found.into_iter().map(|(key, reason)| {
        let score = DECAY.powi(depth(&reason) as i32);
        let reasons = vec![reason];
        (key, Candidate { score, reasons })
    }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{EvidenceGrade, RelationshipId, RelationshipKind};
    use cie_graph::{TraversedEdge, TraversedNode};

    fn key(name: &str) -> EntityKey {
        EntityKey::from_raw(name)
    }

    fn graph(edges: &[(&str, &str)]) -> Traversal {
        let edge = |(source, target): &(&str, &str)| TraversedEdge {
            id: RelationshipId::from_raw(format!("{source}{target}")),
            kind: RelationshipKind::Calls,
            source: key(source),
            target: key(target),
            grade: Some(EvidenceGrade::Verified),
        };
        Traversal {
            nodes: vec![TraversedNode {
                key: key(edges[0].0),
                depth: 0,
            }],
            edges: edges.iter().map(edge).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_entity_in_two_lists_beats_the_first_of_one() {
        let mut found = Candidates::new();
        add_list(
            &mut found,
            CandidateSource::Dense,
            &[key("a"), key("b"), key("b")],
        );
        add_list(&mut found, CandidateSource::Sparse, &[key("c"), key("b")]);
        let order: Vec<_> = best(&found).into_iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(order, ["b", "a", "c"]);
        assert_eq!(found[&key("b")].reasons.len(), 2);
    }

    #[test]
    fn the_graph_prefers_what_several_seeds_share_and_respects_hops() {
        let graph = graph(&[("a", "x"), ("b", "x"), ("a", "y"), ("y", "z"), ("z", "w")]);
        let mut found = Candidates::new();
        let seeds = [(key("a"), 1.0), (key("b"), 0.9)];
        add_graph(&mut found, &seeds, &graph, 2);
        let order: Vec<_> = best(&found).into_iter().map(|(k, _)| k.as_str()).collect();
        // `b` and `a` are two hops apart, through `x`.
        assert_eq!(order, ["x", "y", "b", "z", "a"]);
    }

    #[test]
    fn neighbours_are_ordered_by_distance_and_say_how_they_were_reached() {
        let found = around(&key("a"), &graph(&[("a", "b"), ("c", "b")]));
        let order: Vec<_> = found.iter().map(|(k, c)| (k.as_str(), c.score)).collect();
        assert_eq!(order, [("a", 1.0), ("b", 0.5), ("c", 0.25)]);
        assert_eq!(found[0].1.reasons, [InclusionReason::Subject]);
        let InclusionReason::Path {
            from,
            outgoing,
            depth,
            ..
        } = &found[2].1.reasons[0]
        else {
            panic!("a path");
        };
        assert_eq!((from.as_str(), *outgoing, *depth), ("b", false, 2));
    }
}
