//! The query types of the architecture.

use crate::rank::{Candidate, Candidates, add_graph, add_list, around, best};
use crate::{Result, RetrievalError};
use cie_core::{
    CandidateSource, ChunkId, ContextBundle, ContextItem, EmbeddingUse, EntityKey, EvidenceGrade,
    ReadinessLevel, RelationshipKind, RevisionId, RevisionRef, RuntimeMode, SemanticCoverage,
    TenantScope,
};
use cie_graph::{
    Direction, EntityInfo, GraphStore, NameMatch, PathInfo, PostgresGraphStore, TraversalLimits,
    TraversalRequest,
};
use cie_indexing::{
    EmbeddingProvider, MAX_CHUNK_BYTES, PostgresChunkStore, QueryVector, RevisionChunk,
    RevisionSpace, SpaceId, VectorQuery, VectorStore, checked, sparse_query,
};
use cie_ingestion::BlobStore;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Candidates taken from each text search.
const CANDIDATES: usize = 50;
/// Best candidates whose surroundings are added.
const SEEDS: usize = 10;
const HOPS: u32 = 2;

/// Which candidate sources take part. By default only the embedding model does, because
/// adding any other source made the measured results worse (ADR 0020). Words and names
/// take its place when it cannot answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchSources {
    pub dense: bool,
    pub sparse: bool,
    pub name: bool,
    pub graph: bool,
}

impl Default for SearchSources {
    fn default() -> Self {
        Self {
            dense: true,
            sparse: false,
            name: false,
            graph: false,
        }
    }
}

/// How vector search is limited to one revision. Both give only chunks of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RevisionFilter {
    /// Ask for more than needed and drop what is not in the revision. Works for all.
    #[default]
    OverFetch,
    /// Ask the vector store for the chunks of this head, which must point to the
    /// revision.
    Head(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextRequest {
    pub text: String,
    /// Applies to relationships. Guesses are followed only at `Inferred` (ADR 0018).
    pub min_grade: EvidenceGrade,
    pub max_items: usize,
    /// Of all item texts together.
    pub max_bytes: usize,
    pub sources: SearchSources,
    pub filter: RevisionFilter,
}

impl ContextRequest {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            max_items: 20,
            max_bytes: 32_000,
            sources: SearchSources::default(),
            filter: RevisionFilter::default(),
        }
    }
}

/// A question about what is connected to one entity.
#[derive(Debug, Clone, PartialEq)]
pub struct SubjectRequest {
    pub subject: EntityKey,
    pub min_grade: EvidenceGrade,
    pub limits: TraversalLimits,
}

impl SubjectRequest {
    pub fn new(subject: EntityKey) -> Self {
        Self {
            subject,
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            limits: TraversalLimits::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NeighborhoodRequest {
    pub subject: SubjectRequest,
    pub direction: Direction,
    /// Empty means every kind.
    pub kinds: Vec<RelationshipKind>,
    pub runtime: RuntimeMode,
}

pub struct Retriever {
    pub graph: Arc<PostgresGraphStore>,
    pub chunks: Arc<PostgresChunkStore>,
    pub vectors: Arc<dyn VectorStore>,
    /// Search works on words and names alone when there is none.
    pub embedder: Option<Arc<dyn EmbeddingProvider>>,
    pub content: Arc<dyn BlobStore>,
}

/// Words of a question that look like code: `max_open`, `WalkDir`, `Error::path`,
/// `next()`. A question of one word is a name too.
fn names_in(text: &str) -> Vec<&str> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == ':';
    let mut out = Vec::new();
    for word in &words {
        let word = word.trim_start_matches(|c: char| !is_name(c));
        let name = &word[..word.find(|c| !is_name(c)).unwrap_or(word.len())];
        let called = word[name.len()..].starts_with('(');
        let name = name.trim_matches(':');
        let inner_capital =
            name.chars().skip(1).any(char::is_uppercase) && name.chars().any(char::is_lowercase);
        let is_code = name.contains("::") || name.contains('_') || inner_capital || called;
        if !name.is_empty() && (is_code || words.len() == 1) && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

impl Retriever {
    async fn resolve(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> Result<(RevisionId, ReadinessLevel)> {
        let found = self.graph.resolve_revision(scope, reference).await?;
        found.ok_or_else(|| RetrievalError::UnknownRevision(reference.to_string()))
    }

    /// What a task described in words needs to know.
    pub async fn context_for_task(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &ContextRequest,
    ) -> Result<ContextBundle> {
        let (id, readiness) = self.resolve(scope, revision).await?;
        if readiness != ReadinessLevel::IndexReady {
            return Err(RetrievalError::NotIndexed(id.to_string()));
        }
        let mut candidates = Candidates::new();
        let mut matched: BTreeMap<EntityKey, RevisionChunk> = BTreeMap::new();
        let mut sources = request.sources;
        let mut embedding = EmbeddingUse::NotRequested;
        let mut lists = Vec::new();
        if sources.dense {
            match self.dense(scope, &id, request).await {
                Ok((found, question_truncated)) => {
                    embedding = EmbeddingUse::Used { question_truncated };
                    lists.push((CandidateSource::Dense, found));
                }
                Err(reason) => {
                    embedding = EmbeddingUse::Unavailable { reason };
                    (sources.sparse, sources.name) = (true, true);
                }
            }
        }
        if sources.sparse {
            let vector = QueryVector::Sparse(sparse_query(&request.text));
            let found = self
                .search(scope, &id, &SpaceId::words(), vector, &request.filter)
                .await?;
            if found.is_empty() && self.lost(scope, &id, &SpaceId::words()).await? {
                return Err(RetrievalError::NotIndexed(id.to_string()));
            }
            lists.push((CandidateSource::Sparse, found));
        }
        for (source, found) in lists {
            let keys: Vec<EntityKey> = found.iter().map(|c| c.entity.clone()).collect();
            add_list(&mut candidates, source, &keys);
            for chunk in found {
                matched.entry(chunk.entity.clone()).or_insert(chunk);
            }
        }
        if sources.name {
            let mut named = Vec::new();
            for name in names_in(&request.text) {
                let found = self.graph.find_entities(scope, &id, name, SEEDS).await?;
                let sure = found.into_iter().filter(|(m, _)| *m != NameMatch::Similar);
                named.extend(sure.map(|(_, info)| info.key));
            }
            add_list(&mut candidates, CandidateSource::Name, &named);
        }

        let mut truncated = false;
        let mut coverage = SemanticCoverage::NotNeeded;
        if sources.graph && !candidates.is_empty() {
            let seeds: Vec<(EntityKey, f64)> = best(&candidates)
                .into_iter()
                .take(SEEDS)
                .map(|(key, score)| (key.clone(), score))
                .collect();
            let graph = self
                .graph
                .traverse(
                    scope,
                    &id,
                    &TraversalRequest {
                        start: seeds.iter().map(|(key, _)| key.clone()).collect(),
                        direction: Direction::Both,
                        kinds: vec![
                            RelationshipKind::Calls,
                            RelationshipKind::Imports,
                            RelationshipKind::Tests,
                            RelationshipKind::Documents,
                        ],
                        min_grade: request.min_grade,
                        limits: TraversalLimits {
                            max_depth: HOPS,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .await?;
            truncated = graph.truncated();
            coverage = graph.coverage;
            add_graph(&mut candidates, &seeds, &graph, HOPS);
        }

        let order: Vec<(EntityKey, Candidate)> = best(&candidates)
            .into_iter()
            .map(|(key, _)| (key.clone(), candidates[key].clone()))
            .collect();
        let mut bundle = ContextBundle {
            revision: id,
            readiness,
            items: Vec::new(),
            truncated,
            coverage,
            embedding,
        };
        let budget = (request.max_items, request.max_bytes);
        self.fill(scope, &mut bundle, order, &matched, budget)
            .await?;
        Ok(bundle)
    }

    /// Whether the vector store lacks chunks that the database says it has, as after the
    /// loss of its data. Only asked when nothing was found.
    async fn lost(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> Result<bool> {
        let ids = self.chunks.chunk_ids(scope, revision).await?;
        let missing = self.vectors.missing(scope, space, &ids).await?;
        Ok(!missing.is_empty())
    }

    /// Best chunks of the revision by meaning and whether the question was cut off, or
    /// why the model cannot tell. No failure here may stop the other ways to search.
    async fn dense(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        request: &ContextRequest,
    ) -> std::result::Result<(Vec<RevisionChunk>, bool), String> {
        let Some(embedder) = &self.embedder else {
            return Err("no embedding model is set up".into());
        };
        let space = embedder.space();
        let state = self.chunks.space_of_revision(scope, revision, &space);
        match state.await.map_err(|error| error.to_string())? {
            RevisionSpace::Ready => {}
            RevisionSpace::NotEmbedded => {
                return Err(format!("the revision has no vectors of model {}", space.0));
            }
            RevisionSpace::NotActive => {
                return Err(format!("model {} is not active for this project", space.0));
            }
        }
        let text = |error: cie_indexing::IndexingError| error.to_string();
        let question = embedder.embed_query(&request.text).await.map_err(text)?;
        let question = checked(vec![question], 1, embedder.dimension()).map_err(text)?;
        let truncated = question.iter().any(|embedding| embedding.truncated);
        let vector = question.into_iter().flat_map(|e| e.vector).collect();
        let vector = QueryVector::Dense(vector);
        let found = self
            .search(scope, revision, &space, vector, &request.filter)
            .await
            .map_err(|error| error.to_string())?;
        let lost = found.is_empty() && {
            let lost = self.lost(scope, revision, &space).await;
            lost.map_err(|error| error.to_string())?
        };
        if lost {
            return Err(format!("the vectors of model {} were lost", space.0));
        }
        Ok((found, truncated))
    }

    /// Best chunks of the revision for one vector.
    async fn search(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
        vector: QueryVector,
        filter: &RevisionFilter,
    ) -> Result<Vec<RevisionChunk>> {
        let head = match filter {
            RevisionFilter::Head(head) => Some(head.clone()),
            RevisionFilter::OverFetch => None,
        };
        let mut query = VectorQuery {
            vector,
            limit: if head.is_some() {
                CANDIDATES
            } else {
                CANDIDATES * 4
            },
            head,
        };
        loop {
            let scored = self.vectors.search(scope, space, &query).await?;
            let ids: Vec<ChunkId> = scored.iter().map(|chunk| chunk.id.clone()).collect();
            // A head can be behind, so its chunks are checked as well.
            let mut of_revision: BTreeMap<ChunkId, Vec<RevisionChunk>> = BTreeMap::new();
            for chunk in self.chunks.at_revision(scope, revision, &ids).await? {
                of_revision.entry(chunk.id.clone()).or_default().push(chunk);
            }
            let mut found: Vec<RevisionChunk> = ids
                .iter()
                .filter_map(|id| of_revision.remove(id))
                .flatten()
                .collect();
            if found.len() >= CANDIDATES || scored.len() < query.limit {
                found.truncate(CANDIDATES);
                return Ok(found);
            }
            query.limit *= 4;
        }
    }

    /// Adds items in `order` until the budget is used up.
    async fn fill(
        &self,
        scope: &TenantScope,
        bundle: &mut ContextBundle,
        order: Vec<(EntityKey, Candidate)>,
        matched: &BTreeMap<EntityKey, RevisionChunk>,
        (max_items, max_bytes): (usize, usize),
    ) -> Result<()> {
        bundle.truncated |= order.len() > max_items;
        let order: Vec<_> = order.into_iter().take(max_items).collect();
        let keys: Vec<EntityKey> = order.iter().map(|(key, _)| key.clone()).collect();
        let infos = self.graph.entity_infos(scope, &bundle.revision, &keys);
        let mut infos: BTreeMap<EntityKey, EntityInfo> = infos
            .await?
            .into_iter()
            .map(|info| (info.key.clone(), info))
            .collect();
        let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut left = max_bytes;
        for (key, candidate) in order {
            let Some(info) = infos.remove(&key) else {
                continue;
            };
            let mut span = info.location.clone();
            let mut text = String::new();
            if let (Some(hash), Some(span)) = (&info.content_hash, &mut span) {
                if !files.contains_key(hash) {
                    let bytes = self.content.get(scope, hash).await?;
                    let content = bytes.and_then(|bytes| String::from_utf8(bytes).ok());
                    files.insert(hash.clone(), content);
                }
                if let Some(file) = files.get(hash).and_then(Option::as_ref) {
                    let chunk = matched
                        .get(&key)
                        .filter(|chunk| chunk.artifact_id == span.artifact_id);
                    let (start, end) = match chunk {
                        Some(chunk) => (chunk.start_byte, chunk.end_byte),
                        None => (span.start_byte, span.end_byte),
                    };
                    let start = start as usize;
                    let mut end = (end as usize).min(start + MAX_CHUNK_BYTES).min(file.len());
                    while !file.is_char_boundary(end) {
                        end -= 1;
                    }
                    text = file.get(start..end).unwrap_or_default().to_owned();
                    narrow(span, file, start, end);
                }
            }
            if text.len() > left {
                bundle.truncated = true;
                break;
            }
            left -= text.len();
            bundle.items.push(ContextItem {
                entity: key,
                kind: info.kind,
                qualified_name: info.qualified_name,
                path: info.path,
                span,
                text,
                score: candidate.score,
                reasons: candidate.reasons,
            });
        }
        Ok(())
    }

    /// Entities with this name, best match first.
    pub async fn symbol_lookup(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        name: &str,
        limit: usize,
    ) -> Result<Vec<(NameMatch, EntityInfo)>> {
        let (id, _) = self.resolve(scope, revision).await?;
        Ok(self.graph.find_entities(scope, &id, name, limit).await?)
    }

    /// Files whose path contains `path`, best match first.
    pub async fn path_lookup(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        path: &str,
        limit: usize,
    ) -> Result<Vec<PathInfo>> {
        let (id, _) = self.resolve(scope, revision).await?;
        Ok(self.graph.find_paths(scope, &id, path, limit).await?)
    }

    /// Everything within a bounded distance of the subject.
    pub async fn neighborhood(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &NeighborhoodRequest,
    ) -> Result<ContextBundle> {
        let (id, readiness) = self.resolve(scope, revision).await?;
        let subject = &request.subject;
        let traversal = TraversalRequest {
            start: vec![subject.subject.clone()],
            direction: request.direction,
            kinds: request.kinds.clone(),
            min_grade: subject.min_grade,
            runtime: request.runtime,
            limits: subject.limits.clone(),
        };
        let graph = self.graph.traverse(scope, &id, &traversal).await?;
        let mut bundle = ContextBundle {
            revision: id,
            readiness,
            items: Vec::new(),
            truncated: graph.truncated(),
            coverage: graph.coverage,
            embedding: EmbeddingUse::NotRequested,
        };
        // An unknown subject gives an empty answer.
        if graph.nodes.is_empty() {
            return Ok(bundle);
        }
        let order = around(&subject.subject, &graph);
        let all = (order.len(), usize::MAX);
        self.fill(scope, &mut bundle, order, &BTreeMap::new(), all)
            .await?;
        Ok(bundle)
    }

    /// What may break when the subject changes.
    pub async fn impact_of(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &SubjectRequest,
    ) -> Result<ContextBundle> {
        let kinds = [
            RelationshipKind::Calls,
            RelationshipKind::References,
            RelationshipKind::DependsOn,
        ];
        self.incoming(scope, revision, request, &kinds).await
    }

    /// What depends on a package or on one version of it.
    pub async fn dependents_of(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &SubjectRequest,
    ) -> Result<ContextBundle> {
        let kinds = [RelationshipKind::DependsOn];
        self.incoming(scope, revision, request, &kinds).await
    }

    async fn incoming(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &SubjectRequest,
        kinds: &[RelationshipKind],
    ) -> Result<ContextBundle> {
        let request = NeighborhoodRequest {
            subject: request.clone(),
            direction: Direction::Incoming,
            kinds: kinds.to_vec(),
            runtime: RuntimeMode::Exclude,
        };
        self.neighborhood(scope, revision, &request).await
    }
}

/// Moves `span` to `start..end` of `file`.
fn narrow(span: &mut cie_core::SourceSpan, file: &str, start: usize, end: usize) {
    let position = |at: usize| {
        let before = &file.as_bytes()[..at];
        let line = before.iter().filter(|byte| **byte == b'\n').count();
        let column = before
            .iter()
            .rev()
            .take_while(|byte| **byte != b'\n')
            .count();
        (line as u32 + 1, column as u32 + 1)
    };
    (span.start_byte, span.end_byte) = (start as u32, end as u32);
    (span.start_line, span.start_col) = position(start.min(file.len()));
    (span.end_line, span.end_col) = position(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_that_look_like_code_are_names() {
        for (text, expected) in [
            (
                "What calls DirEntry::path and `max_open`?",
                "DirEntry::path max_open",
            ),
            (
                "Which WalkDir builder and into_iter? next()",
                "WalkDir into_iter next",
            ),
            ("Limit the API of the walk", ""),
            ("new", "new"),
            ("std:: é_é, (", "é_é"),
        ] {
            assert_eq!(names_in(text).join(" "), expected, "{text}");
        }
    }
}
