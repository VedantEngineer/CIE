//! The query types of the architecture.

use crate::rank::{Candidate, Candidates, add_graph, add_list, around, best};
use crate::snapshot::{Needed, Snapshot, Snapshots};
use crate::{Result, RetrievalError};
use cie_core::{
    CandidateSource, ContextBundle, ContextItem, EmbeddingUse, EntityKey, EvidenceGrade, Reading,
    RelationshipKind, RevisionId, RevisionRef, RuntimeMode, SemanticCoverage, Standing,
    TenantScope,
};
use cie_graph::{
    Direction, EntityInfo, NameMatch, PathInfo, TraversalLimits, TraversalRequest, find_entities,
    find_paths, needs_index, traverse_levels,
};
use cie_indexing::{
    EmbeddingProvider, MAX_CHUNK_BYTES, RevisionChunk, SpaceId, checked, words_of_question,
};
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

#[derive(Debug, Clone, PartialEq)]
pub struct ContextRequest {
    pub text: String,
    /// Applies to relationships. Guesses are followed only at `Inferred` (ADR 0018).
    pub min_grade: EvidenceGrade,
    pub max_items: usize,
    /// Of all item texts together.
    pub max_bytes: usize,
    pub sources: SearchSources,
}

impl ContextRequest {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            max_items: 20,
            max_bytes: 32_000,
            sources: SearchSources::default(),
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

/// What was found under a name or path, best match first, and what may be missing.
#[derive(Debug, Clone, PartialEq)]
pub struct Lookup<T> {
    pub revision: RevisionId,
    pub standing: Standing,
    pub found: Vec<T>,
    pub reading: Reading,
}

pub struct Retriever {
    pub snapshots: Arc<dyn Snapshots>,
    /// Search works on words and names alone when there is none.
    pub embedder: Option<Arc<dyn EmbeddingProvider>>,
}

/// A question as the model sees it.
struct Question {
    space: SpaceId,
    vector: Vec<f32>,
    truncated: bool,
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
    /// What a task described in words needs to know.
    pub async fn context_for_task(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &ContextRequest,
    ) -> Result<ContextBundle> {
        let mut sources = request.sources;
        let semantic = sources.graph;
        let words_only = Needed {
            semantic,
            vectors: None,
        };
        // The model may take its time, so it is asked before the snapshot is opened.
        let mut asked = None;
        let mut embedding = EmbeddingUse::NotRequested;
        if sources.dense {
            match self.question(scope, &request.text).await {
                Ok(question) => asked = Some(question),
                Err(reason) => embedding = EmbeddingUse::Unavailable { reason },
            }
        }
        let mut lists = Vec::new();
        let mut with_vectors = None;
        if let Some(question) = asked {
            let needed = Needed {
                semantic,
                vectors: Some(question.space.clone()),
            };
            match self.by_meaning(scope, revision, &needed, &question).await {
                Ok((snapshot, found)) => {
                    let question_truncated = question.truncated;
                    embedding = EmbeddingUse::Used { question_truncated };
                    lists.push((CandidateSource::Dense, found));
                    with_vectors = Some(snapshot);
                }
                Err(error) => {
                    let reason = error.to_string();
                    embedding = EmbeddingUse::Unavailable { reason };
                }
            }
        }
        if matches!(embedding, EmbeddingUse::Unavailable { .. }) {
            (sources.sparse, sources.name) = (true, true);
        }
        let mut snapshot = match with_vectors {
            Some(snapshot) => snapshot,
            None => self.snapshots.open(scope, revision, &words_only).await?,
        };
        let snapshot = snapshot.as_mut();
        if sources.sparse {
            let words = words_of_question(&request.text);
            let found = snapshot.with_words(&words, CANDIDATES).await?;
            lists.push((CandidateSource::Sparse, found));
        }
        let mut candidates = Candidates::new();
        let mut matched: BTreeMap<EntityKey, RevisionChunk> = BTreeMap::new();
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
                let found = find_entities(snapshot, name, SEEDS).await?;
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
            let request = TraversalRequest {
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
            };
            let graph = traverse_levels(snapshot, &request).await?;
            truncated = graph.truncated();
            coverage = graph.coverage;
            add_graph(&mut candidates, &seeds, &graph, HOPS);
        }

        let order: Vec<(EntityKey, Candidate)> = best(&candidates)
            .into_iter()
            .map(|(key, _)| (key.clone(), candidates[key].clone()))
            .collect();
        let mut bundle = ContextBundle {
            revision: snapshot.revision().clone(),
            readiness: snapshot.readiness(),
            standing: snapshot.standing(),
            items: Vec::new(),
            truncated,
            coverage,
            reading: snapshot.reading(semantic).await?,
            embedding,
        };
        let budget = (request.max_items, request.max_bytes);
        fill(snapshot, &mut bundle, order, &matched, budget).await?;
        Ok(bundle)
    }

    /// The vector of a question, or why the model cannot tell.
    async fn question(
        &self,
        scope: &TenantScope,
        text: &str,
    ) -> std::result::Result<Question, String> {
        let Some(embedder) = &self.embedder else {
            return Err("no embedding model is set up".into());
        };
        let space = embedder.space();
        let active = self.snapshots.active_model(scope).await;
        if active.map_err(|error| error.to_string())?.as_ref() != Some(&space) {
            return Err(format!("model {} is not active for this project", space.0));
        }
        let failed = |error: cie_indexing::IndexingError| error.to_string();
        let found = embedder.embed_query(text).await.map_err(failed)?;
        let found = checked(vec![found], 1, embedder.dimension()).map_err(failed)?;
        let truncated = found.iter().any(|embedding| embedding.truncated);
        Ok(Question {
            space,
            vector: found.into_iter().flat_map(|e| e.vector).collect(),
            truncated,
        })
    }

    /// The best chunks by meaning, and the revision they come from. No failure here may stop
    /// the other ways to search.
    async fn by_meaning(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        needed: &Needed,
        question: &Question,
    ) -> Result<(Box<dyn Snapshot>, Vec<RevisionChunk>)> {
        let mut snapshot = self.snapshots.open(scope, revision, needed).await?;
        let found = snapshot
            .nearest(&question.space, &question.vector, CANDIDATES)
            .await?;
        Ok((snapshot, found))
    }

    /// Entities with this name, best match first.
    pub async fn symbol_lookup(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        name: &str,
        limit: usize,
    ) -> Result<Lookup<(NameMatch, EntityInfo)>> {
        let needed = Needed::default();
        let mut snapshot = self.snapshots.open(scope, revision, &needed).await?;
        let found = find_entities(snapshot.as_mut(), name, limit).await?;
        lookup(snapshot.as_mut(), found).await
    }

    /// Files whose path contains `path`, best match first.
    pub async fn path_lookup(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        path: &str,
        limit: usize,
    ) -> Result<Lookup<PathInfo>> {
        let needed = Needed::default();
        let mut snapshot = self.snapshots.open(scope, revision, &needed).await?;
        let found = find_paths(snapshot.as_mut(), path, limit).await?;
        lookup(snapshot.as_mut(), found).await
    }

    /// Everything within a bounded distance of the subject.
    pub async fn neighborhood(
        &self,
        scope: &TenantScope,
        revision: &RevisionRef,
        request: &NeighborhoodRequest,
    ) -> Result<ContextBundle> {
        let subject = &request.subject;
        let traversal = TraversalRequest {
            start: vec![subject.subject.clone()],
            direction: request.direction,
            kinds: request.kinds.clone(),
            min_grade: subject.min_grade,
            runtime: request.runtime,
            limits: subject.limits.clone(),
        };
        let needed = Needed {
            semantic: needs_index(&traversal),
            vectors: None,
        };
        let mut snapshot = self.snapshots.open(scope, revision, &needed).await?;
        let snapshot = snapshot.as_mut();
        let graph = traverse_levels(snapshot, &traversal).await?;
        // An empty answer would look as if nothing were connected to it.
        if graph.nodes.is_empty() {
            let key = subject.subject.clone();
            let newer = snapshot.standing().newer;
            return Err(match newer {
                Some(newer) if snapshot.may_come(&key).await? => RetrievalError::NotReady {
                    reference: revision.to_string(),
                    stage: newer.missing,
                    state: newer.state,
                },
                _ => RetrievalError::UnknownEntity(key),
            });
        }
        let mut bundle = ContextBundle {
            revision: snapshot.revision().clone(),
            readiness: snapshot.readiness(),
            standing: snapshot.standing(),
            items: Vec::new(),
            truncated: graph.truncated(),
            coverage: graph.coverage,
            reading: graph.reading.clone(),
            embedding: EmbeddingUse::NotRequested,
        };
        let order = around(&subject.subject, &graph);
        let all = (order.len(), usize::MAX);
        fill(snapshot, &mut bundle, order, &BTreeMap::new(), all).await?;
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

async fn lookup<T>(snapshot: &mut dyn Snapshot, found: Vec<T>) -> Result<Lookup<T>> {
    Ok(Lookup {
        revision: snapshot.revision().clone(),
        standing: snapshot.standing(),
        found,
        reading: snapshot.reading(false).await?,
    })
}

/// Adds items in `order` until the budget is used up.
async fn fill(
    snapshot: &mut dyn Snapshot,
    bundle: &mut ContextBundle,
    order: Vec<(EntityKey, Candidate)>,
    matched: &BTreeMap<EntityKey, RevisionChunk>,
    (max_items, max_bytes): (usize, usize),
) -> Result<()> {
    bundle.truncated |= order.len() > max_items;
    let order: Vec<_> = order.into_iter().take(max_items).collect();
    let keys: Vec<EntityKey> = order.iter().map(|(key, _)| key.clone()).collect();
    let infos = snapshot.entity_infos(&keys).await?;
    let mut infos: BTreeMap<EntityKey, EntityInfo> = infos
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
                let content = String::from_utf8(snapshot.content(hash).await?);
                files.insert(hash.clone(), content.ok());
            }
            // The rest of an entity stays known if its file is no valid text.
            if let Some(file) = &files[hash] {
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
