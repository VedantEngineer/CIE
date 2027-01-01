//! Answers one question from one state of the file.

use crate::deployments::{of_commits, running};
use crate::facts::load_result;
use crate::pack::{Place, unpack, unpack_span};
use crate::project::{Project, bytes, hex, json};
use crate::revisions::{content, now, revision_no};
use crate::runs::attempt;
use crate::vectors::{active, space_no};
use crate::{Result, SqliteStore, StoreError, settings};
use async_trait::async_trait;
use cie_core::ids::{derive_entity_key, derive_relationship_id};
use cie_core::{
    ArtifactId, Attributes, ChunkId, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade,
    EvidenceId, EvidenceMethod, EvidenceRef, ExtractionBatch, IndexCoverage, Newer, ProducerRef,
    ReadinessLevel, Reading, Relationship, RelationshipKind, RevisionId, RevisionKind, RevisionRef,
    RuntimeMode, Stage, StageState, Standing, SymbolId, TenantScope,
};
use cie_graph::{
    Direction, EntityInfo, FoundEdge, GraphError, GraphLevels, GraphNames, PathInfo,
    TraversalRequest, TraversedEdge, parse_entity_kind, parse_relationship_kind,
};
use cie_indexing::SpaceId;
use cie_ingestion::BlobStore;
use cie_retrieval::{Needed, RetrievalError, Snapshots};
use cie_sync::{
    FactRecord, FactSet, Run, SetChunk, SetEvidence, SetRelationship, StageResult, numbers,
};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A question that takes longer fails, because half of what it found would look like all of it.
const PATIENCE: Duration = Duration::from_secs(30);

const GRADES: [EvidenceGrade; 4] = [
    EvidenceGrade::Inferred,
    EvidenceGrade::Structural,
    EvidenceGrade::Declared,
    EvidenceGrade::Verified,
];

pub(crate) fn grade(rank: i64) -> Result<EvidenceGrade> {
    let grade = GRADES.get(rank as usize).copied();
    grade.ok_or_else(|| StoreError::Damaged(format!("the grade {rank}")))
}

impl From<StoreError> for GraphError {
    fn from(error: StoreError) -> Self {
        GraphError::Storage(error.to_string())
    }
}

/// One revision, read in one transaction. Nothing that is written or deleted meanwhile shows.
pub struct Snapshot {
    pub(crate) transaction: Transaction<'static, Sqlite>,
    revision: RevisionId,
    pub(crate) revision_no: i64,
    pub(crate) syntax: i64,
    /// Missing if that stage is not finished, or was built on another syntax result.
    semantic: Option<i64>,
    /// Whether the active model has a vector for every text. True without an active model.
    vectors: bool,
    deadline: Instant,
    pub syntax_result: StageResult,
    pub semantic_result: Option<StageResult>,
    standing: Standing,
    /// The syntax result of the newest state of the reference, if another one answers.
    newer_syntax: Option<i64>,
    /// The commit or workspace that was asked about, if not the revision itself. Two commits can
    /// have the same files, and then they are one revision.
    asked: Option<RevisionRef>,
    /// Keeps the project open.
    project: Arc<Project>,
}

impl SqliteStore {
    /// The revision that answers for a reference: its newest one in which all `needed` stages
    /// are finished.
    pub async fn answering(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
        needed: &Needed,
    ) -> Result<Option<Snapshot>> {
        Ok(self.newest(scope, reference, needed).await?.ok())
    }

    async fn newest(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
        needed: &Needed,
    ) -> Result<std::result::Result<Snapshot, Missing>> {
        let deadline = Instant::now() + PATIENCE;
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        stop_at(&mut transaction, deadline).await?;
        Ok(match resolve(&mut transaction, reference, needed).await? {
            Err(missing) => Err(missing),
            Ok(found) => {
                let results = found.results;
                let mut snapshot = results.snapshot(transaction, found.id, project, deadline);
                snapshot.standing = found.standing;
                snapshot.newer_syntax = found.newer_syntax;
                snapshot.asked = Some(found.asked);
                Ok(snapshot)
            }
        })
    }

    /// `None` if the revision is unknown or its syntax stage is not finished.
    pub async fn snapshot(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<Snapshot>> {
        let deadline = Instant::now() + PATIENCE;
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        stop_at(&mut transaction, deadline).await?;
        let Some(number) = revision_no(&mut transaction, revision).await? else {
            return Ok(None);
        };
        let found = results(&mut transaction, number, &Needed::default()).await?;
        Ok(found
            .ok()
            .map(|found| found.snapshot(transaction, revision.clone(), project, deadline)))
    }
}

/// The revision that answers for a reference.
pub(crate) struct Resolved {
    pub id: RevisionId,
    pub results: Results,
    pub standing: Standing,
    newer_syntax: Option<i64>,
    /// The commit in place of a deployment, else the reference itself.
    asked: RevisionRef,
}

/// Why a reference has no answer.
pub(crate) enum Missing {
    /// Nothing is known of it.
    Everything,
    /// No deployment runs there.
    Deployment,
    /// This commit runs there, but was never read.
    Commit(String),
    /// Its newest revision lacks a stage.
    Stage(Newer),
}

/// Its newest revision in which all `needed` stages are finished. A deployment stands for the
/// commit that runs there.
pub(crate) async fn resolve(
    transaction: &mut Transaction<'static, Sqlite>,
    reference: &RevisionRef,
    needed: &Needed,
) -> Result<std::result::Result<Resolved, Missing>> {
    let RevisionRef::Deployment {
        environment,
        service,
    } = reference
    else {
        return resolve_read(transaction, reference, needed).await;
    };
    let Some((sha, since)) = running(transaction, environment, service).await? else {
        return Ok(Err(Missing::Deployment));
    };
    let commit = RevisionRef::Git { sha: sha.clone() };
    let mut found = resolve_read(transaction, &commit, needed).await?;
    match &mut found {
        Ok(found) => found.standing.age_ms = (now() - since).max(0) as u64,
        Err(Missing::Everything) => found = Err(Missing::Commit(sha)),
        Err(_) => {}
    }
    Ok(found)
}

/// The same for what CIE has read itself.
async fn resolve_read(
    transaction: &mut Transaction<'static, Sqlite>,
    reference: &RevisionRef,
    needed: &Needed,
) -> Result<std::result::Result<Resolved, Missing>> {
    let sql = "SELECT r.revision_no, r.id, m.saved, m.time, m.number FROM reference_move m \
               JOIN revision r USING (revision_no) WHERE m.reference = ? \
               ORDER BY m.number DESC";
    let moves = sqlx::query(sql)
        .bind(reference.to_string())
        .fetch_all(&mut **transaction)
        .await?;
    let mut newer = None;
    let mut newer_no = None;
    for (at, row) in moves.iter().enumerate() {
        let number: i64 = row.try_get(0)?;
        let id = RevisionId::from_raw(hex(row.try_get(1)?));
        let missing = match results(transaction, number, needed).await? {
            Err(stage) => stage,
            Ok(found) => {
                // Saving a state that was typed before moves nothing. Cleaning up can bring two
                // moves together between which there was another state.
                let newest: i64 = row.try_get(4)?;
                let same = moves[at..].iter().zip(0..).take_while(|(row, before)| {
                    row.try_get(0).ok() == Some(number)
                        && row.try_get(4).ok() == Some(newest - before)
                });
                let since: i64 = same.last().map_or(row, |(row, _)| row).try_get(3)?;
                let newer_syntax = match newer_no {
                    Some(newer) => results(transaction, newer, &Needed::default())
                        .await?
                        .ok()
                        .map(|newer| newer.syntax.0),
                    None => None,
                };
                let semantic = found.semantic.as_ref().filter(|_| needed.semantic);
                let outdated = semantic.filter(|(_, result)| result.outdated);
                let standing = Standing {
                    age_ms: (now() - since).max(0) as u64,
                    finished: found.finished(),
                    outdated: outdated.map(|_| Stage::Semantic).into_iter().collect(),
                    newer,
                };
                return Ok(Ok(Resolved {
                    id,
                    results: found,
                    standing,
                    newer_syntax,
                    asked: reference.clone(),
                }));
            }
        };
        if newer.is_none() {
            let state = match attempt(transaction, number, missing).await? {
                Some(attempt) => attempt.state,
                None => {
                    let is_workspace = reference.kind() == RevisionKind::Workspace;
                    let is_planned = row.try_get(2)? || missing == Stage::Syntax;
                    match is_workspace && is_planned {
                        true => StageState::Waiting,
                        false => StageState::NotPlanned,
                    }
                }
            };
            newer_no = Some(number);
            newer = Some(Newer {
                revision: id,
                missing,
                state,
            });
        }
    }
    Ok(Err(newer.map_or(Missing::Everything, Missing::Stage)))
}

#[async_trait]
impl Snapshots for SqliteStore {
    async fn active_model(&self, scope: &TenantScope) -> cie_retrieval::Result<Option<SpaceId>> {
        let found = async {
            let project = self.project(scope, false).await?;
            active(&mut *project.read().await?).await
        };
        match found.await {
            Err(StoreError::UnknownProject) => Ok(None),
            found => found.map_err(failed),
        }
    }

    async fn open(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
        needed: &Needed,
    ) -> cie_retrieval::Result<Box<dyn cie_retrieval::Snapshot>> {
        let found = self.newest(scope, reference, needed).await;
        let reference = reference.to_string();
        let found = match found {
            Err(StoreError::UnknownProject) => Err(Missing::Everything),
            found => found.map_err(failed)?,
        };
        match found {
            Ok(snapshot) => Ok(Box::new(snapshot)),
            Err(Missing::Deployment) => Err(RetrievalError::NotDeployed(reference)),
            Err(Missing::Commit(commit)) => Err(RetrievalError::NotIndexed { reference, commit }),
            Err(Missing::Stage(newest)) => Err(RetrievalError::NotReady {
                reference,
                stage: newest.missing,
                state: newest.state,
            }),
            Err(Missing::Everything) => Err(RetrievalError::UnknownRevision(reference)),
        }
    }
}

fn failed(error: StoreError) -> RetrievalError {
    RetrievalError::Storage(error.to_string())
}

/// SQLite asks every so many steps whether it may go on. The connection forgets this before
/// anybody else uses it (see `project.rs`).
pub(crate) async fn stop_at(
    transaction: &mut Transaction<'static, Sqlite>,
    end: Instant,
) -> Result<()> {
    let mut handle = transaction.lock_handle().await?;
    handle.set_progress_handler(1_000, move || Instant::now() < end);
    Ok(())
}

pub(crate) struct Results {
    pub revision: i64,
    pub syntax: (i64, StageResult),
    pub semantic: Option<(i64, StageResult)>,
    vectors: bool,
    has_model: bool,
}

/// Both stages name the gaps in the files that both read.
fn reading<'a>(results: impl Iterator<Item = &'a StageResult> + Clone) -> Reading {
    let gaps = results.clone().flat_map(|result| &result.coverage.gaps);
    let gaps: BTreeSet<_> = gaps.collect();
    Reading {
        gaps: gaps.into_iter().cloned().collect(),
        is_final: results.clone().all(|result| result.is_final),
    }
}

impl Results {
    pub fn reading(&self, semantic: bool) -> Reading {
        let semantic = self.semantic.iter().filter(|_| semantic);
        reading(
            [&self.syntax]
                .into_iter()
                .chain(semantic)
                .map(|(_, result)| result),
        )
    }

    pub fn finished(&self) -> Vec<Stage> {
        let mut out = vec![Stage::Syntax];
        out.extend(self.semantic.iter().map(|_| Stage::Semantic));
        out.extend((self.has_model && self.vectors).then_some(Stage::Vectors));
        out
    }

    fn snapshot(
        self,
        transaction: Transaction<'static, Sqlite>,
        revision: RevisionId,
        project: Arc<Project>,
        deadline: Instant,
    ) -> Snapshot {
        let semantic = self.semantic.as_ref().map(|(number, _)| *number);
        let standing = Standing {
            finished: self.finished(),
            ..Standing::default()
        };
        Snapshot {
            standing,
            newer_syntax: None,
            transaction,
            revision,
            revision_no: self.revision,
            syntax: self.syntax.0,
            semantic,
            vectors: self.vectors,
            deadline,
            syntax_result: self.syntax.1,
            semantic_result: self.semantic.map(|(_, result)| result),
            asked: None,
            project,
        }
    }
}

/// The results of a revision that may answer, or the first needed stage without one. They
/// were made with the present numbers and fit together.
pub(crate) async fn results(
    transaction: &mut Transaction<'static, Sqlite>,
    revision: i64,
    needed: &Needed,
) -> Result<std::result::Result<Results, Stage>> {
    results_with(transaction, revision, needed, numbers).await
}

/// The same for a CIE with other numbers in its code.
pub(crate) async fn results_with(
    transaction: &mut Transaction<'static, Sqlite>,
    revision: i64,
    needed: &Needed,
    numbers: impl Fn(Stage) -> String,
) -> Result<std::result::Result<Results, Stage>> {
    // Compared for each question, so that a withdrawn permission works at once.
    let permissions = settings::load(transaction).await?.permissions;
    let current = |stage: Stage, found: Option<(i64, StageResult)>| {
        found.filter(|(_, result)| {
            result.input.numbers == numbers(stage)
                && result.permissions == permissions.fingerprint(stage)
        })
    };
    let syntax = load_result(transaction, revision, Stage::Syntax, 0).await?;
    let Some((syntax_no, syntax)) = current(Stage::Syntax, syntax) else {
        return Ok(Err(Stage::Syntax));
    };
    let semantic = load_result(transaction, revision, Stage::Semantic, 0).await?;
    let semantic = current(Stage::Semantic, semantic).filter(|(_, result)| result.fits(&syntax));
    if needed.semantic && semantic.is_none() {
        return Ok(Err(Stage::Semantic));
    }
    let mut finished = [true, true];
    let active = active(transaction).await?;
    for (space, finished) in [&needed.vectors, &active].into_iter().zip(&mut finished) {
        let Some(space) = space else { continue };
        let number = space_no(transaction, space).await?.unwrap_or_default();
        let found = load_result(transaction, revision, Stage::Vectors, number).await?;
        let found = current(Stage::Vectors, found);
        *finished = found.is_some_and(|(_, result)| result.fits(&syntax));
    }
    if !finished[0] {
        return Ok(Err(Stage::Vectors));
    }
    Ok(Ok(Results {
        revision,
        syntax: (syntax_no, syntax),
        semantic,
        vectors: finished[1],
        has_model: active.is_some(),
    }))
}

pub(crate) fn list(numbers: &[i64]) -> String {
    let numbers: Vec<String> = numbers.iter().map(i64::to_string).collect();
    format!("[{}]", numbers.join(","))
}

const ENTITY: &str = "\
SELECT e.key, e.kind, s.name, e.qualified_name, a.path, c.hash, a.id, s.place \
FROM set_entity s JOIN entity e USING (entity_no) JOIN fact_set f USING (set_no) \
LEFT JOIN artifact a USING (artifact_no) LEFT JOIN content c USING (content_no) \
WHERE EXISTS (SELECT 1 FROM result_set l WHERE l.result_no = ?1 AND l.set_no = s.set_no)";

fn info(row: &SqliteRow) -> Result<EntityInfo> {
    let artifact = row.try_get::<Option<&[u8]>, _>(6)?.map(hex);
    let place: Option<&[u8]> = row.try_get(7)?;
    let location = match (artifact.map(ArtifactId::from_raw), place) {
        (Some(artifact), Some(place)) => Some(unpack_span(place, &artifact)?),
        (None, Some(_)) => return Err(StoreError::Damaged("an entity has lost its file".into())),
        (_, None) => None,
    };
    let content = row.try_get::<Option<&[u8]>, _>(5)?.map(hex);
    if location.is_some() && content.is_none() {
        return Err(StoreError::Damaged("a file has lost its content".into()));
    }
    let content = content.filter(|_| location.is_some());
    let path = location.is_some().then(|| row.try_get(4)).transpose()?;
    Ok(EntityInfo {
        key: EntityKey::from_raw(hex(row.try_get(0)?)),
        kind: parse_entity_kind(row.try_get(1)?),
        name: row.try_get(2)?,
        qualified_name: row.try_get(3)?,
        path,
        content_hash: content,
        location,
    })
}

type Ends = (EntityKey, EntityKey);

impl Snapshot {
    async fn entity_numbers(&mut self, keys: &[EntityKey]) -> Result<HashMap<i64, EntityKey>> {
        self.numbers_in(self.syntax, keys).await
    }

    async fn numbers_in(
        &mut self,
        syntax: i64,
        keys: &[EntityKey],
    ) -> Result<HashMap<i64, EntityKey>> {
        let sql = "SELECT e.entity_no, e.key FROM json_each(?) q \
                   CROSS JOIN entity e ON e.key = unhex(q.value) WHERE EXISTS ( \
                   SELECT 1 FROM set_entity s JOIN result_set l USING (set_no) \
                   WHERE s.entity_no = e.entity_no AND l.result_no = ?)";
        let keys: Vec<&str> = keys.iter().map(EntityKey::as_str).collect();
        let keys = json(&keys)?;
        let rows = sqlx::query(sql)
            .bind(keys)
            .bind(syntax)
            .fetch_all(&mut *self.transaction)
            .await?;
        let read = |row: &SqliteRow| {
            let key = EntityKey::from_raw(hex(row.try_get(1)?));
            Ok((row.try_get(0)?, key))
        };
        rows.iter().map(read).collect()
    }

    async fn edges(
        &mut self,
        request: &TraversalRequest,
        frontier: &[EntityKey],
        per_node: usize,
    ) -> Result<Vec<FoundEdge>> {
        let numbers = self.entity_numbers(frontier).await?;
        let at: HashMap<&EntityKey, usize> = frontier
            .iter()
            .enumerate()
            .map(|(at, key)| (key, at))
            .collect();
        let ids: Vec<i64> = numbers.keys().copied().collect();
        let kinds: Vec<&str> = request.kinds.iter().map(|kind| kind.as_str()).collect();
        let kinds = json(&kinds)?;
        let mut found: Vec<(usize, i64, FoundEdge)> = Vec::new();
        let unwanted = match request.direction {
            Direction::Outgoing => Some(true),
            Direction::Incoming => Some(false),
            Direction::Both => None,
        };
        for incoming in [false, true] {
            if request.runtime == RuntimeMode::Only || unwanted == Some(incoming) {
                continue;
            }
            let sql = match incoming {
                false => EXPAND_OUTGOING,
                true => EXPAND_INCOMING,
            };
            let rows = sqlx::query(sql)
                .bind(list(&ids))
                .bind(self.syntax)
                .bind(self.semantic)
                .bind(&kinds)
                .bind(i64::from(request.min_grade.rank()))
                .fetch_all(&mut *self.transaction)
                .await?;
            for row in rows {
                let from = numbers[&row.try_get::<i64, _>(0)?].clone();
                let other = EntityKey::from_raw(hex(row.try_get(1)?));
                // With both directions, a relationship to itself was already found.
                if incoming && request.direction == Direction::Both && from == other {
                    continue;
                }
                let kind = parse_relationship_kind(row.try_get(2)?);
                let qualifier: &str = row.try_get(3)?;
                let rank = row.try_get(4)?;
                let (source, target): Ends = match incoming {
                    false => (from.clone(), other.clone()),
                    true => (other.clone(), from.clone()),
                };
                let id = derive_relationship_id(kind.as_str(), &source, &target, Some(qualifier));
                let edge = TraversedEdge {
                    id,
                    kind,
                    source,
                    target,
                    grade: Some(grade(rank)?),
                };
                found.push((at[&from], rank, FoundEdge { from, other, edge }));
            }
        }
        let wanted = |kind| request.kinds.is_empty() || request.kinds.contains(kind);
        if request.runtime != RuntimeMode::Exclude && wanted(&RelationshipKind::DeployedIn) {
            for relationship in self.deployed().await?.relationships {
                let ends = [relationship.source, relationship.target];
                for incoming in [false, true] {
                    let (from, other) =
                        (&ends[usize::from(incoming)], &ends[usize::from(!incoming)]);
                    let Some(at) = at.get(from).filter(|_| unwanted != Some(incoming)) else {
                        continue;
                    };
                    let edge = TraversedEdge {
                        id: relationship.id.clone(),
                        kind: relationship.kind.clone(),
                        source: ends[0].clone(),
                        target: ends[1].clone(),
                        grade: None,
                    };
                    let (from, other) = (from.clone(), other.clone());
                    // After all that has a grade.
                    found.push((*at, -1, FoundEdge { from, other, edge }));
                }
            }
        }
        // Never by the numbers of this file: another file has others.
        found.sort_by(|a, b| {
            let grade = || b.1.cmp(&a.1);
            let id = || a.2.edge.id.cmp(&b.2.edge.id);
            a.0.cmp(&b.0).then_with(grade).then_with(id)
        });
        let mut used: HashMap<usize, usize> = HashMap::new();
        found.retain(|(at, ..)| {
            let used = used.entry(*at).or_default();
            *used += 1;
            *used <= per_node
        });
        Ok(found.into_iter().map(|(.., edge)| edge).collect())
    }

    /// All facts of the finished stages, as the producers gave them. Everything is sorted by
    /// identifier.
    pub async fn facts(&mut self) -> Result<ExtractionBatch> {
        let mut symbols: HashMap<Vec<u8>, String> = HashMap::new();
        let sql = "SELECT e.key, y.symbol FROM set_symbol y JOIN entity e USING (entity_no) \
                   JOIN result_set l USING (set_no) WHERE l.result_no = ?";
        let rows = sqlx::query(sql)
            .bind(self.semantic)
            .fetch_all(&mut *self.transaction)
            .await?;
        for row in rows {
            symbols.insert(row.try_get(0)?, row.try_get(1)?);
        }
        let sql = "SELECT e.key, e.kind, s.name, e.qualified_name, a.id, s.place, s.signature, \
                   s.body FROM set_entity s JOIN entity e USING (entity_no) \
                   JOIN result_set l USING (set_no) JOIN fact_set f USING (set_no) \
                   LEFT JOIN artifact a USING (artifact_no) WHERE l.result_no = ? ORDER BY e.key";
        let rows = sqlx::query(sql)
            .bind(self.syntax)
            .fetch_all(&mut *self.transaction)
            .await?;
        let mut entities = Vec::with_capacity(rows.len());
        for row in rows {
            let key: &[u8] = row.try_get(0)?;
            let place: Option<&[u8]> = row.try_get(5)?;
            let artifact = row.try_get::<Option<&[u8]>, _>(4)?.map(hex);
            let location = match (artifact.map(ArtifactId::from_raw), place) {
                (Some(artifact), Some(place)) => Some(unpack_span(place, &artifact)?),
                _ => None,
            };
            entities.push(Entity {
                symbol: symbols.remove(key).map(SymbolId::new),
                key: EntityKey::from_raw(hex(key)),
                kind: parse_entity_kind(row.try_get(1)?),
                name: row.try_get(2)?,
                qualified_name: row.try_get(3)?,
                location,
                signature: row.try_get(6)?,
                content_hash: row.try_get::<Option<&[u8]>, _>(7)?.map(hex),
            });
        }
        let (relationships, evidence) = self.relationships(None).await?;
        Ok(ExtractionBatch {
            entities,
            relationships,
            evidence,
        })
    }

    /// Where the commit ran, with a piece of evidence for each record. Made for this question from
    /// all that is known now, and never stored with the facts. Empty for a workspace, because
    /// only commits are deployed.
    pub async fn deployed(&mut self) -> Result<ExtractionBatch> {
        let commits = match &self.asked {
            Some(RevisionRef::Git { sha }) => vec![sha.clone()],
            Some(_) => Vec::new(),
            None => {
                let sql = "SELECT DISTINCT substr(reference, 5) FROM reference_move \
                           WHERE revision_no = ? AND reference LIKE 'git:%'";
                let query = sqlx::query_scalar(sql).bind(self.revision_no);
                query.fetch_all(&mut *self.transaction).await?
            }
        };
        let mut batch = ExtractionBatch::new();
        let mut relationships: BTreeMap<_, Relationship> = BTreeMap::new();
        for deployment in of_commits(&mut self.transaction, &commits).await? {
            let report = deployment.report;
            let (source, unknown) = self.what_ran(report.package.as_deref()).await?;
            let name = format!("{}/{}", report.environment, report.service);
            let target = self.environment(&name);
            let kind = RelationshipKind::DeployedIn;
            let id = derive_relationship_id(kind.as_str(), &source, &target.key, None);
            let relationship = relationships.entry(id.clone()).or_insert(Relationship {
                id,
                kind,
                source,
                target: target.key.clone(),
                attrs: Attributes::new(),
                evidence: Vec::new(),
            });
            let mut times = serde_json::json!({
                "started": report.started, "ended": deployment.ended,
            });
            if let Some(package) = unknown {
                times["package"] = package.into();
            }
            let all = relationship.attrs.entry("deployments".into());
            let all = all.or_insert_with(|| serde_json::json!([]));
            all.as_array_mut()
                .into_iter()
                .for_each(|all| all.push(times.clone()));
            let mut evidence = Evidence {
                id: EvidenceId::from_raw(""),
                method: EvidenceMethod::RuntimeObservation,
                static_grade: None,
                confidence: None,
                reference: EvidenceRef::ExternalRecord {
                    system: report.reporter.name.clone(),
                    record_id: report.record_id,
                },
                producer: report.reporter,
                verifier: None,
                revision: self.revision.clone(),
            };
            evidence.id = evidence.derived_id();
            relationship.evidence.push(evidence.id.clone());
            batch.evidence.push(evidence);
            batch.entities.push(target);
        }
        batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
        batch.entities.dedup();
        batch.evidence.sort_by(|a, b| a.id.cmp(&b.id));
        batch.evidence.dedup();
        batch.relationships = relationships.into_values().collect();
        for relationship in &mut batch.relationships {
            relationship.evidence.sort();
            relationship.evidence.dedup();
        }
        Ok(batch)
    }

    /// The package that was deployed, or the whole repository. If the commit does not have the
    /// package, its name is given back too.
    async fn what_ran<'a>(
        &mut self,
        package: Option<&'a str>,
    ) -> Result<(EntityKey, Option<&'a str>)> {
        let sql = "SELECT e.key FROM entity e JOIN set_entity s USING (entity_no) \
                   JOIN result_set l USING (set_no) WHERE l.result_no = ?1 AND e.kind = ?2 \
                   AND (?3 IS NULL OR e.qualified_name = ?3) ORDER BY e.key LIMIT 1";
        let wanted = [
            (EntityKind::Package, package),
            (EntityKind::Repository, None),
        ];
        for (kind, name) in wanted {
            if kind == EntityKind::Package && name.is_none() {
                continue;
            }
            let query = sqlx::query_scalar(sql)
                .bind(self.syntax)
                .bind(kind.as_str());
            let key: Option<Vec<u8>> = query
                .bind(name)
                .fetch_optional(&mut *self.transaction)
                .await?;
            if let Some(key) = key {
                let unknown = package.filter(|_| kind == EntityKind::Repository);
                return Ok((EntityKey::from_raw(hex(&key)), unknown));
            }
        }
        Err(StoreError::Damaged("the revision has no repository".into()))
    }

    /// Stands in no set, so nothing finds it by its name.
    fn environment(&self, name: &str) -> Entity {
        let kind = EntityKind::Extension("deployment.Environment".into());
        let project = &self.project.scope().project_id;
        Entity {
            key: derive_entity_key(project, kind.as_str(), name),
            kind,
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
        }
    }

    /// Where a relationship of an answer comes from. `None` if this revision does not have it, and
    /// for one that `deployed` explains.
    pub async fn record(&mut self, edge: &TraversedEdge) -> Result<Option<FactRecord>> {
        let between = Some((&edge.source, &edge.target));
        let (mut found, mut evidence) = self.relationships(between).await?;
        found.retain(|relationship| relationship.id == edge.id);
        let (Some(relationship), Some(stage)) = (found.pop(), edge.kind.stage()) else {
            return Ok(None);
        };
        evidence.retain(|evidence| relationship.evidence.contains(&evidence.id));
        let (number, result) = match stage {
            Stage::Syntax => (Some(self.syntax), Some(&self.syntax_result)),
            _ => (self.semantic, self.semantic_result.as_ref()),
        };
        let Some(result) = result else {
            return Ok(None);
        };
        let sql = "SELECT u.run_no, u.revision, u.time FROM run u JOIN result r USING (run_no) \
                   WHERE r.result_no = ?";
        let row = sqlx::query(sql)
            .bind(number)
            .fetch_one(&mut *self.transaction)
            .await?;
        Ok(Some(FactRecord {
            relationship,
            evidence,
            run: Run {
                number: row.try_get(0)?,
                revision: RevisionId::from_raw(hex(row.try_get(1)?)),
                time: row.try_get(2)?,
            },
            input: result.input.clone(),
            permissions: result.permissions.clone(),
            is_final: result.is_final,
        }))
    }

    /// All of them, or those between two entities.
    async fn relationships(
        &mut self,
        between: Option<(&EntityKey, &EntityKey)>,
    ) -> Result<(Vec<Relationship>, Vec<Evidence>)> {
        let origins = origins(&mut self.transaction).await?;
        let filter = match between {
            None => "",
            Some(_) => {
                " AND r.source_no = (SELECT entity_no FROM entity WHERE key = ?) \
                 AND r.target_no = (SELECT entity_no FROM entity WHERE key = ?)"
            }
        };
        let sql = "SELECT s.key, t.key, k.name, r.qualifier, r.attributes, r.evidence, a.id, \
                   a.path FROM set_relationship r JOIN kind k USING (kind_no) \
                   JOIN entity s ON s.entity_no = r.source_no \
                   JOIN entity t ON t.entity_no = r.target_no \
                   JOIN fact_set f USING (set_no) JOIN artifact a USING (artifact_no) \
                   WHERE EXISTS (SELECT 1 FROM result_set l \
                                 WHERE l.result_no IN (?, ?) AND l.set_no = r.set_no)";
        let sql = AssertSqlSafe(format!("{sql}{filter}"));
        let mut query = sqlx::query(sql).bind(self.syntax).bind(self.semantic);
        if let Some((source, target)) = between {
            query = query
                .bind(bytes(source.as_str())?)
                .bind(bytes(target.as_str())?);
        }
        let rows = query.fetch_all(&mut *self.transaction).await?;
        let mut relationships: BTreeMap<_, Relationship> = BTreeMap::new();
        let mut evidence = BTreeMap::new();
        for row in rows {
            let key =
                |at: usize| -> Result<EntityKey> { Ok(EntityKey::from_raw(hex(row.try_get(at)?))) };
            let (source, target) = (key(0)?, key(1)?);
            let kind = parse_relationship_kind(row.try_get(2)?);
            let qualifier: &str = row.try_get(3)?;
            let attrs = attributes(row.try_get(4)?)?;
            let place = Place {
                artifact: ArtifactId::from_raw(hex(row.try_get(6)?)),
                path: row.try_get(7)?,
            };
            let id = derive_relationship_id(kind.as_str(), &source, &target, Some(qualifier));
            let relationship = relationships.entry(id.clone()).or_insert(Relationship {
                id,
                kind,
                source,
                target,
                attrs,
                evidence: Vec::new(),
            });
            for one in unpack(row.try_get(5)?, &place)? {
                let origin = origins.get(&one.origin);
                let origin = origin
                    .ok_or_else(|| StoreError::Damaged(format!("no origin {}", one.origin)))?;
                let mut one = Evidence {
                    id: EvidenceId::from_raw(""),
                    method: origin.method.clone(),
                    static_grade: Some(origin.grade),
                    confidence: one.confidence,
                    producer: origin.producer.clone(),
                    verifier: origin.verifier.clone(),
                    revision: self.revision.clone(),
                    reference: one.reference,
                };
                one.id = one.derived_id();
                relationship.evidence.push(one.id.clone());
                evidence.entry(one.id.clone()).or_insert(one);
            }
        }
        let mut relationships: Vec<Relationship> = relationships.into_values().collect();
        for relationship in &mut relationships {
            relationship.evidence.sort();
            relationship.evidence.dedup();
        }
        Ok((relationships, evidence.into_values().collect()))
    }
}

/// A set as it was handed in.
pub(crate) async fn load_set(
    connection: &mut SqliteConnection,
    set_no: i64,
    place: Option<Place>,
) -> Result<FactSet> {
    let sql = "SELECT e.key, e.kind, s.name, e.qualified_name, s.place, s.signature, s.body \
               FROM set_entity s JOIN entity e USING (entity_no) WHERE s.set_no = ? ORDER BY e.key";
    let mut set = FactSet {
        file: place.as_ref().map(|place| place.artifact.clone()),
        ..FactSet::default()
    };
    for row in sqlx::query(sql)
        .bind(set_no)
        .fetch_all(&mut *connection)
        .await?
    {
        let location = match (&set.file, row.try_get::<Option<&[u8]>, _>(4)?) {
            (Some(file), Some(place)) => Some(unpack_span(place, file)?),
            _ => None,
        };
        set.entities.push(Entity {
            key: EntityKey::from_raw(hex(row.try_get(0)?)),
            kind: parse_entity_kind(row.try_get(1)?),
            name: row.try_get(2)?,
            qualified_name: row.try_get(3)?,
            symbol: None,
            location,
            signature: row.try_get(5)?,
            content_hash: row.try_get::<Option<&[u8]>, _>(6)?.map(hex),
        });
    }
    let sql = "SELECT e.key, s.symbol FROM set_symbol s JOIN entity e USING (entity_no) \
               WHERE s.set_no = ? ORDER BY e.key";
    for row in sqlx::query(sql)
        .bind(set_no)
        .fetch_all(&mut *connection)
        .await?
    {
        let key = EntityKey::from_raw(hex(row.try_get(0)?));
        set.symbols.push((key, SymbolId(row.try_get(1)?)));
    }
    let sql = "SELECT c.chunk_id, e.key, t.hash, t.splitter, c.start_byte, c.end_byte \
               FROM set_chunk c JOIN entity e USING (entity_no) JOIN text t USING (text_no) \
               WHERE c.set_no = ? ORDER BY c.chunk_id";
    for row in sqlx::query(sql)
        .bind(set_no)
        .fetch_all(&mut *connection)
        .await?
    {
        set.chunks.push(SetChunk {
            id: ChunkId::from_raw(hex(row.try_get(0)?)),
            entity: EntityKey::from_raw(hex(row.try_get(1)?)),
            text: hex(row.try_get(2)?),
            splitter: row.try_get(3)?,
            start_byte: row.try_get(4)?,
            end_byte: row.try_get(5)?,
        });
    }
    let origins = origins(connection).await?;
    let sql = "SELECT s.key, t.key, k.name, r.attributes, r.evidence, r.qualifier \
               FROM set_relationship r JOIN kind k USING (kind_no) \
               JOIN entity s ON s.entity_no = r.source_no \
               JOIN entity t ON t.entity_no = r.target_no WHERE r.set_no = ?";
    let mut relationships = BTreeMap::new();
    for row in sqlx::query(sql)
        .bind(set_no)
        .fetch_all(&mut *connection)
        .await?
    {
        let Some(place) = &place else {
            return Err(StoreError::Damaged("evidence in no file".into()));
        };
        let mut evidence = Vec::new();
        for one in unpack(row.try_get(4)?, place)? {
            let origin = origins.get(&one.origin).cloned();
            evidence.push(SetEvidence {
                confidence: one.confidence,
                reference: one.reference,
                ..origin.ok_or_else(|| StoreError::Damaged("no origin".into()))?
            });
        }
        let relationship = SetRelationship {
            kind: parse_relationship_kind(row.try_get(2)?),
            source: EntityKey::from_raw(hex(row.try_get(0)?)),
            target: EntityKey::from_raw(hex(row.try_get(1)?)),
            attrs: attributes(row.try_get(3)?)?,
            evidence,
        };
        let id = derive_relationship_id(
            relationship.kind.as_str(),
            &relationship.source,
            &relationship.target,
            Some(row.try_get(5)?),
        );
        relationships.insert(id, relationship);
    }
    set.relationships = relationships.into_values().collect();
    Ok(set)
}

pub(crate) fn attributes(text: Option<&str>) -> Result<Attributes> {
    let Some(text) = text else {
        return Ok(Attributes::new());
    };
    serde_json::from_str(text).map_err(|error| StoreError::Damaged(format!("attributes: {error}")))
}

async fn origins(connection: &mut SqliteConnection) -> Result<HashMap<i64, SetEvidence>> {
    let sql = "SELECT origin_no, method, grade, producer, producer_version, verifier, \
               verifier_version FROM origin";
    let mut out = HashMap::new();
    for row in sqlx::query(sql).fetch_all(connection).await? {
        let method = serde_json::from_str(row.try_get(1)?)
            .map_err(|error| StoreError::Damaged(format!("a method: {error}")))?;
        let producer: (String, String) = (row.try_get(3)?, row.try_get(4)?);
        let verifier: (String, String) = (row.try_get(5)?, row.try_get(6)?);
        // Place and confidence are filled in for each piece of evidence.
        let evidence = SetEvidence {
            method,
            grade: grade(row.try_get(2)?)?,
            confidence: None,
            producer: ProducerRef::new(producer.0, producer.1),
            verifier: (!verifier.0.is_empty()).then(|| ProducerRef::new(verifier.0, verifier.1)),
            reference: EvidenceRef::IndexRecord {
                locator: String::new(),
            },
        };
        out.insert(row.try_get(0)?, evidence);
    }
    Ok(out)
}

/// One level. The order of the joins is fixed: from each entity through the index to its
/// relationships.
const EXPAND_OUTGOING: &str = "\
SELECT r.source_no, o.key, k.name, r.qualifier, max(r.grade) \
FROM json_each(?1) f CROSS JOIN set_relationship r ON r.source_no = f.value \
CROSS JOIN kind k USING (kind_no) CROSS JOIN entity o ON o.entity_no = r.target_no \
WHERE EXISTS (SELECT 1 FROM result_set l WHERE l.result_no IN (?2, ?3) AND l.set_no = r.set_no) \
AND (?4 = '[]' OR k.name IN (SELECT value FROM json_each(?4))) \
GROUP BY r.source_no, r.target_no, r.kind_no, r.qualifier HAVING max(r.grade) >= ?5";
const EXPAND_INCOMING: &str = "\
SELECT r.target_no, o.key, k.name, r.qualifier, max(r.grade) \
FROM json_each(?1) f CROSS JOIN set_relationship r ON r.target_no = f.value \
CROSS JOIN kind k USING (kind_no) CROSS JOIN entity o ON o.entity_no = r.source_no \
WHERE EXISTS (SELECT 1 FROM result_set l WHERE l.result_no IN (?2, ?3) AND l.set_no = r.set_no) \
AND (?4 = '[]' OR k.name IN (SELECT value FROM json_each(?4))) \
GROUP BY r.source_no, r.target_no, r.kind_no, r.qualifier HAVING max(r.grade) >= ?5";

type GraphResult<T> = std::result::Result<T, GraphError>;

#[async_trait]
impl GraphLevels for Snapshot {
    async fn coverage(&mut self) -> GraphResult<Option<IndexCoverage>> {
        let result = self.semantic_result.as_ref();
        Ok(result.and_then(|result| result.coverage.index.clone()))
    }

    async fn reading(&mut self, semantic: bool) -> GraphResult<Reading> {
        let semantic = self.semantic_result.as_ref().filter(|_| semantic);
        Ok(reading([&self.syntax_result].into_iter().chain(semantic)))
    }

    async fn present(&mut self, keys: &[EntityKey]) -> GraphResult<Vec<EntityKey>> {
        let mut found: Vec<_> = self.entity_numbers(keys).await?.into_values().collect();
        found.sort();
        Ok(found)
    }

    async fn expand(
        &mut self,
        request: &TraversalRequest,
        frontier: &[EntityKey],
        per_node: usize,
        deadline: Instant,
    ) -> GraphResult<Option<Vec<FoundEdge>>> {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        stop_at(&mut self.transaction, deadline).await?;
        let found = self.edges(request, frontier, per_node).await;
        stop_at(&mut self.transaction, self.deadline).await?;
        match found {
            Err(StoreError::Late) => Ok(None),
            found => Ok(Some(found?)),
        }
    }
}

pub(crate) fn is_interrupted(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|error| error.code());
    code.is_some_and(|code| code == "9")
}

#[async_trait]
impl BlobStore for Snapshot {
    async fn content(&mut self, hash: &str) -> cie_ingestion::Result<Vec<u8>> {
        Ok(content(&mut self.transaction, hash).await?)
    }
}

#[async_trait]
impl cie_retrieval::Snapshot for Snapshot {
    fn standing(&self) -> Standing {
        self.standing.clone()
    }

    async fn may_come(&mut self, entity: &EntityKey) -> cie_retrieval::Result<bool> {
        let Some(newer) = &self.standing.newer else {
            return Ok(false);
        };
        let Some(syntax) = self.newer_syntax else {
            return Ok(newer.missing == Stage::Syntax);
        };
        let keys = [entity.clone()];
        let found = self.numbers_in(syntax, &keys).await.map_err(failed)?;
        Ok(!found.is_empty())
    }

    fn revision(&self) -> &RevisionId {
        &self.revision
    }

    fn readiness(&self) -> ReadinessLevel {
        match (self.semantic, self.vectors) {
            (None, _) => ReadinessLevel::SyntaxReady,
            (Some(_), false) => ReadinessLevel::SemanticReady,
            (Some(_), true) => ReadinessLevel::IndexReady,
        }
    }
}

#[async_trait]
impl GraphNames for Snapshot {
    async fn named(
        &mut self,
        name: &str,
        qualified_name: &str,
        limit: usize,
    ) -> GraphResult<Vec<EntityInfo>> {
        let sql = format!(
            "{ENTITY} AND (s.name = ?2 OR s.entity_no IN \
             (SELECT entity_no FROM entity WHERE qualified_name = ?3)) ORDER BY e.key LIMIT ?4"
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(self.syntax)
            .bind(name)
            .bind(qualified_name)
            .bind(limit as i64)
            .fetch_all(&mut *self.transaction)
            .await
            .map_err(StoreError::from)?;
        Ok(rows.iter().map(info).collect::<Result<_>>()?)
    }

    async fn qualified_names(&mut self) -> GraphResult<Vec<(EntityKey, String)>> {
        let sql = "SELECT e.key, e.qualified_name FROM entity e JOIN set_entity s \
                   USING (entity_no) JOIN result_set l USING (set_no) WHERE l.result_no = ?";
        let rows = sqlx::query(sql)
            .bind(self.syntax)
            .fetch_all(&mut *self.transaction)
            .await
            .map_err(StoreError::from)?;
        let read = |row: &SqliteRow| {
            let key = EntityKey::from_raw(hex(row.try_get(0)?));
            Ok::<_, StoreError>((key, row.try_get(1)?))
        };
        Ok(rows
            .iter()
            .map(read)
            .collect::<std::result::Result<_, _>>()?)
    }

    async fn entity_infos(&mut self, keys: &[EntityKey]) -> GraphResult<Vec<EntityInfo>> {
        let numbers: Vec<i64> = self.entity_numbers(keys).await?.into_keys().collect();
        let sql = format!("{ENTITY} AND s.entity_no IN (SELECT value FROM json_each(?2))");
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(self.syntax)
            .bind(list(&numbers))
            .fetch_all(&mut *self.transaction)
            .await
            .map_err(StoreError::from)?;
        let mut infos = rows.iter().map(info).collect::<Result<Vec<_>>>()?;
        if infos.len() < keys.len() {
            let environments = self.deployed().await?.entities.into_iter();
            let asked = environments.filter(|entity| keys.contains(&entity.key));
            infos.extend(asked.map(|entity| EntityInfo {
                key: entity.key,
                kind: entity.kind,
                name: entity.name,
                qualified_name: entity.qualified_name,
                path: None,
                content_hash: None,
                location: None,
            }));
        }
        Ok(infos)
    }

    async fn paths(&mut self) -> GraphResult<Vec<PathInfo>> {
        let sql = "SELECT a.path, a.id, c.hash FROM manifest m JOIN artifact a \
                   USING (artifact_no) JOIN content c USING (content_no) WHERE m.revision_no = ?";
        let rows = sqlx::query(sql)
            .bind(self.revision_no)
            .fetch_all(&mut *self.transaction)
            .await
            .map_err(StoreError::from)?;
        let read = |row: &SqliteRow| {
            Ok::<_, StoreError>(PathInfo {
                path: row.try_get(0)?,
                artifact_id: ArtifactId::from_raw(hex(row.try_get(1)?)),
                content_hash: hex(row.try_get(2)?),
            })
        };
        Ok(rows
            .iter()
            .map(read)
            .collect::<std::result::Result<_, _>>()?)
    }
}
