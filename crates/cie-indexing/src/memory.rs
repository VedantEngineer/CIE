//! A vector store in memory, for tests and measurements. It compares every point.

use crate::embedding::SpaceId;
use crate::sparse::SparseVector;
use crate::vector::{ChunkPoint, QueryVector, ScoredChunk, VectorQuery, VectorStore};
use crate::{IndexingError, Result};
use async_trait::async_trait;
use cie_core::{ChunkId, TenantScope};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;

struct Point {
    dense: Vec<f32>,
    sparse: SparseVector,
    heads: BTreeSet<String>,
}

type Points = BTreeMap<ChunkId, Point>;

#[derive(Default)]
pub struct MemoryVectorStore {
    points: RwLock<BTreeMap<(String, String, SpaceId), Points>>,
}

impl MemoryVectorStore {
    fn with<T>(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        f: impl FnOnce(&mut Points) -> T,
    ) -> Result<T> {
        let key = (
            scope.tenant_id.to_string(),
            scope.project_id.to_string(),
            space.clone(),
        );
        let mut points = self
            .points
            .write()
            .map_err(|_| IndexingError::Vectors("a writer failed".into()))?;
        Ok(f(points.entry(key).or_default()))
    }
}

/// Weight of `term` in a sorted vector.
fn weight(vector: &SparseVector, term: u32) -> Option<f32> {
    let at = vector.0.binary_search_by_key(&term, |(id, _)| *id).ok()?;
    Some(vector.0[at].1)
}

fn score(points: &Points, query: &VectorQuery) -> Vec<ScoredChunk> {
    let wanted = points.iter().filter(|(_, point)| {
        let head = query.head.as_ref();
        head.is_none_or(|head| point.heads.contains(head))
    });
    let mut out: Vec<ScoredChunk> = match &query.vector {
        QueryVector::Dense(vector) => wanted
            .map(|(id, point)| ScoredChunk {
                id: id.clone(),
                score: point.dense.iter().zip(vector).map(|(a, b)| a * b).sum(),
            })
            .collect(),
        QueryVector::Sparse(vector) => {
            let total = points.len() as f32;
            let terms: Vec<(u32, f32)> = vector
                .0
                .iter()
                .map(|(term, count)| {
                    let with = points
                        .values()
                        .filter(|p| weight(&p.sparse, *term).is_some());
                    let with = with.count() as f32;
                    (
                        *term,
                        count * (1.0 + (total - with + 0.5) / (with + 0.5)).ln(),
                    )
                })
                .collect();
            wanted
                .map(|(id, point)| ScoredChunk {
                    id: id.clone(),
                    score: terms
                        .iter()
                        .filter_map(|(term, rarity)| Some(weight(&point.sparse, *term)? * rarity))
                        .sum(),
                })
                .collect()
        }
    };
    out.retain(|chunk| chunk.score > 0.0);
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    out.truncate(query.limit);
    out
}

#[async_trait]
impl VectorStore for MemoryVectorStore {
    async fn missing(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        ids: &[ChunkId],
    ) -> Result<Vec<ChunkId>> {
        self.with(scope, space, |points| {
            let missing = ids.iter().filter(|id| !points.contains_key(id));
            missing.cloned().collect()
        })
    }

    async fn upsert(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        new: Vec<ChunkPoint>,
    ) -> Result<()> {
        self.with(scope, space, |points| {
            for point in new {
                let heads = points.remove(&point.id).map(|old| old.heads);
                let stored = Point {
                    dense: point.dense,
                    sparse: point.sparse,
                    heads: heads.unwrap_or_default(),
                };
                points.insert(point.id, stored);
            }
        })
    }

    async fn set_head(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        head: &str,
        ids: &[ChunkId],
    ) -> Result<()> {
        let ids: BTreeSet<&ChunkId> = ids.iter().collect();
        self.with(scope, space, |points| {
            for (id, point) in points {
                if ids.contains(id) {
                    point.heads.insert(head.to_owned());
                } else {
                    point.heads.remove(head);
                }
            }
        })
    }

    async fn delete(&self, scope: &TenantScope, space: &SpaceId, ids: &[ChunkId]) -> Result<()> {
        self.with(scope, space, |points| {
            for id in ids {
                points.remove(id);
            }
        })
    }

    async fn search(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        query: &VectorQuery,
    ) -> Result<Vec<ScoredChunk>> {
        self.with(scope, space, |points| score(points, query))
    }
}
