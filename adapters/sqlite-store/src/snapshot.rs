//! Answers one question from one state of the file.

use crate::facts::load_result;
use crate::pack::{Place, unpack, unpack_span};
use crate::project::{Project, bytes, hex};
use crate::revisions::revision_no;
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::ids::{canonical_evidence_ref, derive_evidence_id, derive_relationship_id};
use cie_core::{
    ArtifactId, Attributes, Entity, EntityKey, Evidence, EvidenceGrade, EvidenceRef,
    ExtractionBatch, IndexCoverage, ProducerRef, Relationship, RevisionId, RevisionRange,
    RevisionRef, RuntimeMode, Stage, SymbolId, TenantScope,
};
use cie_graph::{
    Direction, EntityInfo, FoundEdge, GraphError, GraphLevels, GraphNames, PathInfo,
    TraversalRequest, TraversedEdge, parse_entity_kind, parse_relationship_kind,
};
use cie_sync::{FactSet, SetEvidence, SetRelationship, StageCoverage, numbers};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

const GRADES: [EvidenceGrade; 4] = [
    EvidenceGrade::Inferred,
    EvidenceGrade::Structural,
    EvidenceGrade::Declared,
    EvidenceGrade::Verified,
];

fn grade(rank: i64) -> Result<EvidenceGrade> {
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
    transaction: Transaction<'static, Sqlite>,
    revision: RevisionId,
    revision_no: i64,
    syntax: i64,
    /// Missing if that stage is not finished, or was built on another syntax result.
    semantic: Option<i64>,
    pub syntax_coverage: StageCoverage,
    pub semantic_coverage: Option<StageCoverage>,
    /// Keeps the project open.
    _project: Arc<Project>,
}

impl SqliteStore {
    /// The revision that answers for a reference: its newest one in which all `needed` stages
    /// are finished.
    pub async fn answering(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
        needed: &[Stage],
    ) -> Result<Option<Snapshot>> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        let sql = "SELECT r.revision_no, r.id FROM reference_move m \
                   JOIN revision r USING (revision_no) WHERE m.reference = ? \
                   ORDER BY m.number DESC";
        let moves = sqlx::query(sql)
            .bind(reference.to_string())
            .fetch_all(&mut *transaction)
            .await?;
        let needs_semantic = needed.contains(&Stage::Semantic);
        for row in moves {
            let id = RevisionId::from_raw(hex(row.try_get(1)?));
            let found = results(&mut transaction, row.try_get(0)?).await?;
            if let Some(found) = found
                && (found.semantic.is_some() || !needs_semantic)
            {
                return Ok(Some(found.snapshot(transaction, id, project)));
            }
        }
        Ok(None)
    }

    /// `None` if the revision is unknown or its syntax stage is not finished.
    pub async fn snapshot(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<Snapshot>> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        let Some(number) = revision_no(&mut transaction, revision).await? else {
            return Ok(None);
        };
        let found = results(&mut transaction, number).await?;
        Ok(found.map(|found| found.snapshot(transaction, revision.clone(), project)))
    }
}

struct Results {
    revision: i64,
    syntax: (i64, StageCoverage),
    semantic: Option<(i64, StageCoverage)>,
}

impl Results {
    fn snapshot(
        self,
        transaction: Transaction<'static, Sqlite>,
        revision: RevisionId,
        project: Arc<Project>,
    ) -> Snapshot {
        let semantic = self.semantic.as_ref().map(|(number, _)| *number);
        Snapshot {
            transaction,
            revision,
            revision_no: self.revision,
            syntax: self.syntax.0,
            semantic,
            syntax_coverage: self.syntax.1,
            semantic_coverage: self.semantic.map(|(_, coverage)| coverage),
            _project: project,
        }
    }
}

/// The results of a revision that may answer: made with the present numbers, and fitting
/// together.
async fn results(
    transaction: &mut Transaction<'static, Sqlite>,
    revision: i64,
) -> Result<Option<Results>> {
    let current = |stage: Stage, found: Option<(i64, cie_sync::StageResult)>| {
        found.filter(|(_, result)| result.input.numbers == numbers(stage))
    };
    let syntax = load_result(transaction, revision, Stage::Syntax).await?;
    let Some((syntax_no, syntax)) = current(Stage::Syntax, syntax) else {
        return Ok(None);
    };
    let semantic = load_result(transaction, revision, Stage::Semantic).await?;
    let semantic =
        current(Stage::Semantic, semantic).filter(|(_, result)| result.code == syntax.code);
    Ok(Some(Results {
        revision,
        syntax: (syntax_no, syntax.coverage),
        semantic: semantic.map(|(number, result)| (number, result.coverage)),
    }))
}

fn list(numbers: &[i64]) -> String {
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
        _ => None,
    };
    let file = |at: usize| location.is_some().then_some(at);
    Ok(EntityInfo {
        key: EntityKey::from_raw(hex(row.try_get(0)?)),
        kind: parse_entity_kind(row.try_get(1)?),
        name: row.try_get(2)?,
        qualified_name: row.try_get(3)?,
        path: file(4).map(|at| row.try_get(at)).transpose()?,
        content_hash: match file(5) {
            Some(at) => row.try_get::<Option<&[u8]>, _>(at)?.map(hex),
            None => None,
        },
        location,
    })
}

type Ends = (EntityKey, EntityKey);

impl Snapshot {
    pub fn revision(&self) -> &RevisionId {
        &self.revision
    }

    pub fn finished(&self) -> Vec<Stage> {
        let semantic = self.semantic.map(|_| Stage::Semantic);
        [Some(Stage::Syntax), semantic]
            .into_iter()
            .flatten()
            .collect()
    }

    async fn entity_numbers(&mut self, keys: &[EntityKey]) -> Result<HashMap<i64, EntityKey>> {
        let mut out = HashMap::new();
        for key in keys {
            let sql = "SELECT e.entity_no FROM entity e WHERE e.key = ? AND EXISTS ( \
                       SELECT 1 FROM set_entity s JOIN result_set l USING (set_no) \
                       WHERE s.entity_no = e.entity_no AND l.result_no = ?)";
            let Ok(hash) = bytes(key.as_str()) else {
                continue;
            };
            let number: Option<i64> = sqlx::query_scalar(sql)
                .bind(hash)
                .bind(self.syntax)
                .fetch_optional(&mut *self.transaction)
                .await?;
            if let Some(number) = number {
                out.insert(number, key.clone());
            }
        }
        Ok(out)
    }

    async fn edges(
        &mut self,
        request: &TraversalRequest,
        frontier: &[EntityKey],
        per_node: usize,
    ) -> Result<Vec<FoundEdge>> {
        // Runtime relationships are not stored in sets.
        if request.runtime == RuntimeMode::Only {
            return Ok(Vec::new());
        }
        let numbers = self.entity_numbers(frontier).await?;
        let at: HashMap<&EntityKey, usize> = frontier
            .iter()
            .enumerate()
            .map(|(at, key)| (key, at))
            .collect();
        let ids: Vec<i64> = numbers.keys().copied().collect();
        let kinds: Vec<&str> = request.kinds.iter().map(|kind| kind.as_str()).collect();
        let kinds =
            serde_json::to_string(&kinds).map_err(|e| StoreError::Refused(e.to_string()))?;
        let mut found: Vec<(usize, i64, FoundEdge)> = Vec::new();
        for incoming in [false, true] {
            let unwanted = match incoming {
                false => Direction::Incoming,
                true => Direction::Outgoing,
            };
            if request.direction == unwanted {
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
                valid: RevisionRange::open_from(0),
            });
        }
        let (relationships, evidence) = self.relationships().await?;
        Ok(ExtractionBatch {
            entities,
            relationships,
            evidence,
        })
    }

    async fn relationships(&mut self) -> Result<(Vec<Relationship>, Vec<Evidence>)> {
        let origins = origins(&mut self.transaction).await?;
        let sql = "SELECT s.key, t.key, k.name, r.qualifier, r.attributes, r.evidence, a.id, \
                   a.path FROM set_relationship r JOIN kind k USING (kind_no) \
                   JOIN entity s ON s.entity_no = r.source_no \
                   JOIN entity t ON t.entity_no = r.target_no \
                   JOIN fact_set f USING (set_no) JOIN artifact a USING (artifact_no) \
                   WHERE EXISTS (SELECT 1 FROM result_set l \
                                 WHERE l.result_no IN (?, ?) AND l.set_no = r.set_no)";
        let rows = sqlx::query(sql)
            .bind(self.syntax)
            .bind(self.semantic)
            .fetch_all(&mut *self.transaction)
            .await?;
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
                valid: RevisionRange::open_from(0),
                evidence: Vec::new(),
            });
            for one in unpack(row.try_get(5)?, &place)? {
                let origin = origins.get(&one.origin);
                let origin = origin
                    .ok_or_else(|| StoreError::Damaged(format!("no origin {}", one.origin)))?;
                let id = derive_evidence_id(
                    &origin.producer.name,
                    &origin.producer.version,
                    &self.revision,
                    &canonical_evidence_ref(&one.reference),
                );
                relationship.evidence.push(id.clone());
                evidence.entry(id.clone()).or_insert_with(|| Evidence {
                    id,
                    method: origin.method.clone(),
                    static_grade: Some(origin.grade),
                    confidence: one.confidence,
                    producer: origin.producer.clone(),
                    revision: self.revision.clone(),
                    reference: one.reference,
                });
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
            valid: RevisionRange::open_from(0),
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

fn attributes(text: Option<&str>) -> Result<Attributes> {
    let Some(text) = text else {
        return Ok(Attributes::new());
    };
    serde_json::from_str(text).map_err(|error| StoreError::Damaged(format!("attributes: {error}")))
}

async fn origins(connection: &mut SqliteConnection) -> Result<HashMap<i64, SetEvidence>> {
    let sql = "SELECT origin_no, method, grade, producer, producer_version FROM origin";
    let mut out = HashMap::new();
    for row in sqlx::query(sql).fetch_all(connection).await? {
        let method = serde_json::from_str(row.try_get(1)?)
            .map_err(|error| StoreError::Damaged(format!("a method: {error}")))?;
        let producer: (String, String) = (row.try_get(3)?, row.try_get(4)?);
        // Place and confidence are filled in for each piece of evidence.
        let evidence = SetEvidence {
            method,
            grade: grade(row.try_get(2)?)?,
            confidence: None,
            producer: ProducerRef::new(producer.0, producer.1),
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
        let coverage = self.semantic_coverage.as_ref();
        Ok(coverage.and_then(|coverage| coverage.index.clone()))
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
        // SQLite asks every so many steps whether it may go on.
        let mut handle = self.transaction.lock_handle().await?;
        handle.set_progress_handler(1_000, move || Instant::now() < deadline);
        drop(handle);
        let found = self.edges(request, frontier, per_node).await;
        self.transaction
            .lock_handle()
            .await?
            .remove_progress_handler();
        match found {
            Err(StoreError::Database(error)) if is_interrupted(&error) => Ok(None),
            found => Ok(Some(found?)),
        }
    }
}

fn is_interrupted(error: &sqlx::Error) -> bool {
    let code = error.as_database_error().and_then(|error| error.code());
    code.is_some_and(|code| code == "9")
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
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.syntax)
            .bind(name)
            .bind(qualified_name)
            .bind(limit as i64)
            .fetch_all(&mut *self.transaction)
            .await?;
        Ok(rows.iter().map(info).collect::<Result<_>>()?)
    }

    async fn qualified_names(&mut self) -> GraphResult<Vec<(EntityKey, String)>> {
        let sql = "SELECT e.key, e.qualified_name FROM entity e JOIN set_entity s \
                   USING (entity_no) JOIN result_set l USING (set_no) WHERE l.result_no = ?";
        let rows = sqlx::query(sql)
            .bind(self.syntax)
            .fetch_all(&mut *self.transaction)
            .await?;
        let read = |row: &SqliteRow| {
            let key = EntityKey::from_raw(hex(row.try_get(0)?));
            Ok::<_, sqlx::Error>((key, row.try_get(1)?))
        };
        Ok(rows
            .iter()
            .map(read)
            .collect::<std::result::Result<_, _>>()?)
    }

    async fn entity_infos(&mut self, keys: &[EntityKey]) -> GraphResult<Vec<EntityInfo>> {
        let numbers: Vec<i64> = self.entity_numbers(keys).await?.into_keys().collect();
        let sql = format!("{ENTITY} AND s.entity_no IN (SELECT value FROM json_each(?2))");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.syntax)
            .bind(list(&numbers))
            .fetch_all(&mut *self.transaction)
            .await?;
        Ok(rows.iter().map(info).collect::<Result<_>>()?)
    }

    async fn paths(&mut self) -> GraphResult<Vec<PathInfo>> {
        let sql = "SELECT a.path, a.id, c.hash FROM manifest m JOIN artifact a \
                   USING (artifact_no) JOIN content c USING (content_no) WHERE m.revision_no = ?";
        let rows = sqlx::query(sql)
            .bind(self.revision_no)
            .fetch_all(&mut *self.transaction)
            .await?;
        let read = |row: &SqliteRow| {
            Ok::<_, sqlx::Error>(PathInfo {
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
