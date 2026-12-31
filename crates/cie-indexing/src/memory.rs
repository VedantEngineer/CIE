//! A vector store in memory, for tests.

use crate::embedding::{Embedding, SpaceId};
use crate::rank::{best_first, similarity};
use crate::store::{RevisionChunk, VectorSearch, VectorStore, vectors_missing};
use crate::{IndexingError, Result};
use async_trait::async_trait;
use cie_core::{ChunkId, TenantScope};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockWriteGuard};

/// Tenant, project, model and hash of the text.
type Key = (String, String, SpaceId, String);

#[derive(Clone, Default)]
pub struct MemoryVectorStore {
    vectors: Arc<RwLock<BTreeMap<Key, Vec<f32>>>>,
}

fn key(scope: &TenantScope, space: &SpaceId, text: &str) -> Key {
    let (tenant, project) = (scope.tenant_id.to_string(), scope.project_id.to_string());
    (tenant, project, space.clone(), text.to_owned())
}

impl MemoryVectorStore {
    fn lock(&self) -> Result<RwLockWriteGuard<'_, BTreeMap<Key, Vec<f32>>>> {
        let lock = self.vectors.write();
        lock.map_err(|_| IndexingError::Vectors("a writer failed".into()))
    }

    /// Searches the revision that has these chunks.
    pub fn at(&self, scope: &TenantScope, chunks: Vec<RevisionChunk>) -> MemorySearch {
        MemorySearch {
            store: self.clone(),
            scope: scope.clone(),
            chunks,
        }
    }
}

#[async_trait]
impl VectorStore for MemoryVectorStore {
    async fn missing(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        texts: &[&str],
    ) -> Result<Vec<String>> {
        let vectors = self.lock()?;
        let is_missing = |text: &&&str| !vectors.contains_key(&key(scope, space, text));
        let missing = texts.iter().filter(is_missing);
        Ok(missing.map(|text| (*text).to_owned()).collect())
    }

    async fn store(
        &self,
        scope: &TenantScope,
        space: &SpaceId,
        new: &[(&str, Embedding)],
    ) -> Result<()> {
        let mut vectors = self.lock()?;
        for (text, embedding) in new {
            vectors.insert(key(scope, space, text), embedding.vector.clone());
        }
        Ok(())
    }
}

pub struct MemorySearch {
    store: MemoryVectorStore,
    scope: TenantScope,
    chunks: Vec<RevisionChunk>,
}

#[async_trait]
impl VectorSearch for MemorySearch {
    async fn nearest(
        &mut self,
        space: &SpaceId,
        question: &[f32],
        limit: usize,
    ) -> Result<Vec<RevisionChunk>> {
        let vectors = self.store.lock()?;
        let mut missing = 0;
        let mut scores: BTreeMap<&ChunkId, f32> = BTreeMap::new();
        for chunk in &self.chunks {
            match vectors.get(&key(&self.scope, space, &chunk.text)) {
                Some(vector) => {
                    let score = similarity(question, vector.iter().copied());
                    scores.insert(&chunk.id, score);
                }
                None => missing += 1,
            }
        }
        if missing > 0 {
            return Err(vectors_missing(space, missing));
        }
        let mut out = Vec::new();
        for id in best_first(scores) {
            let mut same: Vec<_> = self.chunks.iter().filter(|c| c.id == *id).collect();
            same.sort_by(|a, b| a.artifact_id.cmp(&b.artifact_id));
            out.extend(same.into_iter().cloned());
            if out.len() >= limit {
                break;
            }
        }
        out.truncate(limit);
        Ok(out)
    }
}
