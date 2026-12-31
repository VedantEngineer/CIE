//! Reads what differs between two revisions, or between two lists of sets.

use crate::pack::unpack_span;
use crate::project::{bytes, hex};
use crate::revisions::{entry, revision_no};
use crate::runs::missing_state;
use crate::snapshot::{Missing, Results, attributes, grade, list, resolve, results, stop_at};
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::ids::derive_relationship_id;
use cie_core::{
    ArtifactId, ComparedSide, Entity, EntityKey, EntityName, FileChange, FileState,
    RelationshipChange, RelationshipState, SemanticCoverage, Stage, Standing, TenantScope,
};
use cie_graph::{parse_entity_kind, parse_relationship_kind};
use cie_retrieval::Needed;
use cie_sync::{Comparison, Comparisons, Container, FoundEntity, Named, StoreResult, Unfit};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

/// The numbers of some sets, sorted.
pub type Sets = Vec<i64>;

pub async fn sets_of(connection: &mut SqliteConnection, result: i64) -> Result<Sets> {
    let sql = "SELECT set_no FROM result_set WHERE result_no = ? ORDER BY set_no";
    let query = sqlx::query_scalar(sql).bind(result);
    Ok(query.fetch_all(connection).await?)
}

/// Those that only the first one has.
fn only(sets: &[i64], other: &[i64]) -> Sets {
    let is_new = |set: &&i64| other.binary_search(set).is_err();
    sets.iter().filter(is_new).copied().collect()
}

/// Files that differ, sorted by path. A side can be nothing.
pub async fn files(
    connection: &mut SqliteConnection,
    sides: [Option<i64>; 2],
) -> Result<Vec<FileChange>> {
    let mut out: BTreeMap<String, FileChange> = BTreeMap::new();
    let sql = "SELECT a.path, c.hash, m.label FROM manifest m \
               JOIN artifact a USING (artifact_no) JOIN content c USING (content_no) \
               WHERE m.revision_no = ?1 AND NOT EXISTS (SELECT 1 FROM manifest n \
               WHERE n.revision_no = ?2 AND n.artifact_no = m.artifact_no AND n.label = m.label)";
    for at in [0, 1] {
        let rows = sqlx::query(sql).bind(sides[at]).bind(sides[1 - at]);
        for row in rows.fetch_all(&mut *connection).await? {
            let file = entry(row.try_get(0)?, hex(row.try_get(1)?), row.try_get(2)?);
            let state = FileState {
                content_hash: file.content_hash,
                kind: file.kind,
                generated: file.generated,
                vendored: file.vendored,
            };
            let change = out.entry(file.path.clone()).or_insert(FileChange {
                path: file.path,
                older: None,
                newer: None,
            });
            match at {
                0 => change.older = Some(state),
                _ => change.newer = Some(state),
            }
        }
    }
    Ok(out.into_values().collect())
}

/// Entities in the sets that only one side has.
pub async fn entities(
    connection: &mut SqliteConnection,
    sides: [&Sets; 2],
) -> Result<[Vec<FoundEntity>; 2]> {
    let mut out = [Vec::new(), Vec::new()];
    let sql = "SELECT e.key, e.kind, s.name, e.qualified_name, a.id, a.path, s.place, \
               s.signature, s.body FROM json_each(?) q \
               CROSS JOIN set_entity s ON s.set_no = q.value \
               CROSS JOIN entity e USING (entity_no) CROSS JOIN fact_set f ON f.set_no = q.value \
               LEFT JOIN artifact a USING (artifact_no)";
    for at in [0, 1] {
        let sets = only(sides[at], sides[1 - at]);
        let rows = sqlx::query(sql).bind(list(&sets));
        for row in rows.fetch_all(&mut *connection).await? {
            let artifact = row.try_get::<Option<&[u8]>, _>(4)?.map(hex);
            let place: Option<&[u8]> = row.try_get(6)?;
            let location = match (artifact.map(ArtifactId::from_raw), place) {
                (Some(artifact), Some(place)) => Some(unpack_span(place, &artifact)?),
                _ => None,
            };
            let entity = Entity {
                key: EntityKey::from_raw(hex(row.try_get(0)?)),
                kind: parse_entity_kind(row.try_get(1)?),
                name: row.try_get(2)?,
                qualified_name: row.try_get(3)?,
                symbol: None,
                location,
                signature: row.try_get(7)?,
                content_hash: row.try_get::<Option<&[u8]>, _>(8)?.map(hex),
            };
            let path = row.try_get(5)?;
            out[at].push(FoundEntity { entity, path });
        }
    }
    Ok(out)
}

/// What the sets of both sides say about one relationship.
#[derive(Default)]
struct Seen {
    differs: bool,
    /// The best grade and the attributes, which are the same in each set.
    sides: [Option<(i64, Option<String>)>; 2],
}

/// Relationships whose grade or attributes differ, in no order. A relationship with evidence in
/// two files stands in two sets, and one of them can be the same on both sides. So all sets are
/// read for each one that stands in a set of one side only.
pub async fn relationships(
    connection: &mut SqliteConnection,
    sides: [&Sets; 2],
) -> Result<Vec<RelationshipChange>> {
    let mut differing = only(sides[0], sides[1]);
    differing.extend(only(sides[1], sides[0]));
    if differing.is_empty() {
        return Ok(Vec::new());
    }
    let every: HashSet<i64> = sides.into_iter().flatten().copied().collect();
    let every: Vec<i64> = every.into_iter().collect();
    // The order of the joins is fixed: from the entities through the index to their
    // relationships.
    let sql = "WITH own AS MATERIALIZED (SELECT DISTINCT r.source_no FROM json_each(?1) q \
               CROSS JOIN set_relationship r ON r.set_no = q.value) \
               SELECT r.set_no, r.source_no, r.target_no, r.kind_no, r.qualifier, r.grade, \
               r.attributes FROM own CROSS JOIN set_relationship r ON r.source_no = own.source_no \
               WHERE r.set_no IN (SELECT value FROM json_each(?2))";
    let rows = sqlx::query(sql).bind(list(&differing)).bind(list(&every));
    let differing: HashSet<i64> = differing.into_iter().collect();
    let mut found: HashMap<(i64, i64, i64, String), Seen> = HashMap::new();
    for row in rows.fetch_all(&mut *connection).await? {
        let set: i64 = row.try_get(0)?;
        let key = (
            row.try_get(1)?,
            row.try_get(2)?,
            row.try_get(3)?,
            row.try_get(4)?,
        );
        let rank: i64 = row.try_get(5)?;
        let seen = found.entry(key).or_default();
        seen.differs |= differing.contains(&set);
        for at in [0, 1] {
            if sides[at].binary_search(&set).is_err() {
                continue;
            }
            match &mut seen.sides[at] {
                Some((best, _)) => *best = rank.max(*best),
                side => *side = Some((rank, row.try_get(6)?)),
            }
        }
    }
    found.retain(|_, seen| seen.differs && seen.sides[0] != seen.sides[1]);

    let ends: HashSet<i64> = found.keys().flat_map(|key| [key.0, key.1]).collect();
    let ends: Vec<i64> = ends.into_iter().collect();
    let sql = "SELECT e.entity_no, e.key, e.kind, e.qualified_name FROM json_each(?) q \
               CROSS JOIN entity e ON e.entity_no = q.value";
    let mut names: HashMap<i64, EntityName> = HashMap::new();
    let rows = sqlx::query(sql).bind(list(&ends));
    for row in rows.fetch_all(&mut *connection).await? {
        let name = EntityName {
            key: EntityKey::from_raw(hex(row.try_get(1)?)),
            kind: parse_entity_kind(row.try_get(2)?),
            qualified_name: row.try_get(3)?,
        };
        names.insert(row.try_get(0)?, name);
    }
    let rows: Vec<(i64, String)> = sqlx::query_as("SELECT kind_no, name FROM kind")
        .fetch_all(connection)
        .await?;
    let kinds: HashMap<i64, String> = rows.into_iter().collect();
    let state = |side: Option<(i64, Option<String>)>| {
        let state = side.map(|(rank, attrs)| {
            Ok::<_, StoreError>(RelationshipState {
                grade: grade(rank)?,
                attrs: attributes(attrs.as_deref())?,
            })
        });
        state.transpose()
    };
    let mut out = Vec::with_capacity(found.len());
    for ((source, target, kind, qualifier), seen) in found {
        let lost = || StoreError::Damaged("a relationship has lost an end or its kind".into());
        let source = names.get(&source).ok_or_else(lost)?.clone();
        let target = names.get(&target).ok_or_else(lost)?.clone();
        let kind = parse_relationship_kind(kinds.get(&kind).ok_or_else(lost)?);
        let id = derive_relationship_id(kind.as_str(), &source.key, &target.key, Some(&qualifier));
        let [older, newer] = seen.sides;
        out.push(RelationshipChange {
            id,
            kind,
            source,
            target,
            qualifier,
            older: state(older)?,
            newer: state(newer)?,
        });
    }
    Ok(out)
}

async fn containers(connection: &mut SqliteConnection, sets: &Sets) -> Result<Vec<Container>> {
    let sql = "SELECT DISTINCT p.key, p.kind, p.qualified_name, c.key FROM json_each(?) q \
               CROSS JOIN set_relationship r ON r.set_no = q.value \
               CROSS JOIN entity p ON p.entity_no = r.source_no \
               CROSS JOIN entity c ON c.entity_no = r.target_no \
               WHERE r.kind_no = (SELECT kind_no FROM kind WHERE name = 'CONTAINS') \
               AND p.kind IN ('module', 'type') \
               AND c.kind IN ('function', 'test', 'type', 'module') ORDER BY p.key, c.key";
    let mut out: Vec<Container> = Vec::new();
    let rows = sqlx::query(sql).bind(list(sets));
    for row in rows.fetch_all(connection).await? {
        let key = EntityKey::from_raw(hex(row.try_get(0)?));
        if out.last().is_none_or(|last| last.key != key) {
            out.push(Container {
                key,
                kind: parse_entity_kind(row.try_get(1)?),
                qualified_name: row.try_get(2)?,
                items: Vec::new(),
            });
        }
        let item = EntityKey::from_raw(hex(row.try_get(3)?));
        out.last_mut().expect("just added").items.push(item);
    }
    Ok(out)
}

/// One revision of a comparison.
struct OneSide {
    revision: i64,
    syntax: Sets,
    semantic: Option<Sets>,
    about: ComparedSide,
}

/// Both sides in one transaction.
struct Both {
    transaction: Transaction<'static, Sqlite>,
    sides: [OneSide; 2],
    results: String,
    /// Keeps the project open.
    _project: std::sync::Arc<crate::project::Project>,
}

/// Until `end`, then `None`.
macro_rules! in_time {
    ($self:ident, $end:ident, $read:expr) => {{
        if Instant::now() >= $end {
            return Ok(None);
        }
        stop_at(&mut $self.transaction, $end).await?;
        match $read.await {
            Err(StoreError::Late) => Ok(None),
            found => Ok(Some(found?)),
        }
    }};
}

#[async_trait]
impl Comparison for Both {
    fn older(&self) -> &ComparedSide {
        &self.sides[0].about
    }

    fn newer(&self) -> &ComparedSide {
        &self.sides[1].about
    }

    fn results(&self) -> &str {
        &self.results
    }

    async fn files(&mut self, end: Instant) -> StoreResult<Option<Vec<FileChange>>> {
        let sides = self.sides.each_ref().map(|side| Some(side.revision));
        in_time!(self, end, files(&mut self.transaction, sides))
    }

    async fn entities(&mut self, end: Instant) -> StoreResult<Option<[Vec<FoundEntity>; 2]>> {
        let sides = self.sides.each_ref().map(|side| &side.syntax);
        in_time!(self, end, entities(&mut self.transaction, sides))
    }

    async fn relationships(
        &mut self,
        semantic: bool,
        end: Instant,
    ) -> StoreResult<Option<Vec<RelationshipChange>>> {
        let sides = self.sides.each_ref().map(|side| {
            let more = side.semantic.iter().filter(|_| semantic).flatten();
            let mut sets: Sets = side.syntax.iter().chain(more).copied().collect();
            sets.sort_unstable();
            sets
        });
        let sides = sides.each_ref();
        in_time!(self, end, relationships(&mut self.transaction, sides))
    }

    async fn texts(
        &mut self,
        files: &BTreeSet<ArtifactId>,
        end: Instant,
    ) -> StoreResult<Option<BTreeMap<ArtifactId, String>>> {
        in_time!(self, end, texts(&mut self.transaction, files))
    }

    async fn containers(&mut self, end: Instant) -> StoreResult<Option<[Vec<Container>; 2]>> {
        if Instant::now() >= end {
            return Ok(None);
        }
        stop_at(&mut self.transaction, end).await?;
        let [older, newer] = &self.sides;
        let transaction = &mut self.transaction;
        let both = async {
            Ok([
                containers(transaction, &older.syntax).await?,
                containers(transaction, &newer.syntax).await?,
            ])
        };
        match both.await {
            Err(StoreError::Late) => Ok(None),
            found => Ok(Some(found?)),
        }
    }
}

/// Files that are no text are left out.
async fn texts(
    connection: &mut SqliteConnection,
    files: &BTreeSet<ArtifactId>,
) -> Result<BTreeMap<ArtifactId, String>> {
    let sql = "SELECT c.bytes FROM artifact a JOIN content c USING (content_no) WHERE a.id = ?";
    let mut out = BTreeMap::new();
    for file in files {
        let query = sqlx::query_scalar(sql).bind(bytes(file.as_str())?);
        let content: Option<Vec<u8>> = query.fetch_optional(&mut *connection).await?;
        if let Some(Ok(text)) = content.map(String::from_utf8) {
            out.insert(file.clone(), text);
        }
    }
    Ok(out)
}

async fn run_of(connection: &mut SqliteConnection, result: i64) -> Result<i64> {
    let query = sqlx::query_scalar("SELECT run_no FROM result WHERE result_no = ?");
    Ok(query.bind(result).fetch_one(connection).await?)
}

async fn one_side(
    transaction: &mut Transaction<'static, Sqlite>,
    named: &Named,
    names: &mut String,
) -> Result<std::result::Result<OneSide, Unfit>> {
    let needed = Needed::default();
    let (found, revision, standing, reference): (Results, _, _, _) = match named {
        Named::Reference(reference) => match resolve(transaction, reference, &needed).await? {
            Ok(found) => {
                let reference = Some(reference.clone());
                (found.results, found.id, found.standing, reference)
            }
            Err(Missing::Everything) => return Ok(Err(Unfit::Unknown)),
            Err(Missing::Deployment) => return Ok(Err(Unfit::NotDeployed)),
            Err(Missing::Commit(commit)) => return Ok(Err(Unfit::NotIndexed(commit))),
            Err(Missing::Stage(newest)) => return Ok(Err(Unfit::NotReady(newest.state))),
        },
        Named::Revision(id) => {
            let Some(number) = revision_no(transaction, id).await? else {
                return Ok(Err(Unfit::Unknown));
            };
            let Ok(found) = results(transaction, number, &needed).await? else {
                let state = missing_state(transaction, number, Stage::Syntax).await?;
                return Ok(Err(Unfit::NotReady(state)));
            };
            let standing = Standing {
                finished: found.finished(),
                ..Standing::default()
            };
            (found, id.clone(), standing, None)
        }
    };
    let mut about = ComparedSide {
        revision,
        reference,
        standing,
        missing_semantic: None,
        coverage: SemanticCoverage::NotNeeded,
        reading: found.reading(true),
    };
    let run = run_of(transaction, found.syntax.0).await?;
    names.push_str(&format!("{} {run} ", about.revision));
    let mut semantic = None;
    match &found.semantic {
        Some((number, result)) => {
            if result.outdated {
                about.standing.outdated.push(Stage::Semantic);
            }
            about.coverage = SemanticCoverage::of(result.coverage.index.as_ref());
            semantic = Some(sets_of(transaction, *number).await?);
            let run = run_of(transaction, *number).await?;
            names.push_str(&format!("{run} "));
        }
        None => {
            let state = missing_state(transaction, found.revision, Stage::Semantic).await?;
            about.missing_semantic = Some(state);
            names.push_str("- ");
        }
    }
    Ok(Ok(OneSide {
        revision: found.revision,
        syntax: sets_of(transaction, found.syntax.0).await?,
        semantic,
        about,
    }))
}

#[async_trait]
impl Comparisons for SqliteStore {
    async fn compare(
        &self,
        scope: &TenantScope,
        older: &Named,
        newer: &Named,
    ) -> StoreResult<std::result::Result<Box<dyn Comparison>, (bool, Unfit)>> {
        let project = match self.project(scope, false).await {
            Err(StoreError::UnknownProject) => return Ok(Err((false, Unfit::Unknown))),
            project => project?,
        };
        let mut transaction = project.read().await?;
        let mut results = String::new();
        let older = match one_side(&mut transaction, older, &mut results).await? {
            Ok(side) => side,
            Err(unfit) => return Ok(Err((false, unfit))),
        };
        let newer = match one_side(&mut transaction, newer, &mut results).await? {
            Ok(side) => side,
            Err(unfit) => return Ok(Err((true, unfit))),
        };
        Ok(Ok(Box::new(Both {
            transaction,
            sides: [older, newer],
            results,
            _project: project,
        })))
    }
}
