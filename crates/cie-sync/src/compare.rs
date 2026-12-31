//! `ChangesBetween`, and the comparison that events are made of (ADR 0023).

use crate::renames::{Container, Side, is_short, producer, renames};
use crate::store::{StoreError, StoreResult};
use async_trait::async_trait;
use cie_core::ids::{derive_id, derive_relationship_id};
use cie_core::{
    ArtifactId, ChangeCursor, ChangeList, ChangedEntity, Changes, ComparedSide, Entity,
    EntityChange, EntityKey, EntityKind, EntityName, Evidence, EvidenceGrade, EvidenceId,
    EvidenceMethod, EvidenceRef, FileChange, Listed, Mark, Place, Relationship, RelationshipChange,
    RelationshipKind, Rename, RevisionId, RevisionRef, RuntimeMode, Stage, StageState, TenantScope,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    /// Its newest revision with a finished syntax stage.
    Reference(RevisionRef),
    /// One that an answer or an event has named.
    Revision(RevisionId),
}

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reference(reference) => reference.fmt(f),
            Self::Revision(revision) => write!(f, "revision {revision}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesRequest {
    pub older: Named,
    pub newer: Named,
    /// Applies to relationships. Renames are guesses, so they come only at `Inferred`.
    pub min_grade: EvidenceGrade,
    pub runtime: RuntimeMode,
    /// Of each list, lowered to `MAX_ENTRIES`.
    pub max_entries: u32,
    /// Lowered to `MAX_TIMEOUT`.
    pub timeout: Duration,
    /// Asks for the rest of one list only. All else must be the same as in the first question.
    pub resume: Option<ChangeCursor>,
}

impl ChangesRequest {
    pub const MAX_ENTRIES: u32 = 10_000;
    pub const MAX_TIMEOUT: Duration = Duration::from_secs(30);

    pub fn new(older: Named, newer: Named) -> Self {
        Self {
            older,
            newer,
            min_grade: EvidenceGrade::QUERY_DEFAULT,
            runtime: RuntimeMode::Exclude,
            max_entries: 500,
            timeout: Duration::from_secs(2),
            resume: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum ChangesError {
    #[error("{0} is unknown or no longer kept")]
    Unknown(Named),
    #[error("{side} cannot be compared yet: its syntax stage {state}")]
    NotReady { side: Named, state: StageState },
    #[error("nothing is known to run at {0}")]
    NotDeployed(Named),
    #[error("commit {commit}, which runs at {side}, is not indexed")]
    NotIndexed { side: Named, commit: String },
    #[error("the list cannot go on, because the question or a compared result is another one now")]
    Replaced,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// An entity as one side describes it, with the path of its file.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundEntity {
    pub entity: Entity,
    pub path: Option<String>,
}

impl FoundEntity {
    fn name(&self) -> EntityName {
        EntityName {
            qualified_name: self.entity.qualified_name.clone(),
            kind: self.entity.kind.clone(),
            key: self.entity.key.clone(),
        }
    }

    fn place(&self) -> Option<Place> {
        Some(Place {
            path: self.path.clone()?,
            span: self.entity.location.clone()?,
        })
    }
}

/// Two revisions, read in one state of the storage. `None` in place of a list means that the
/// time was up.
#[async_trait]
pub trait Comparison: Send {
    fn older(&self) -> &ComparedSide;
    fn newer(&self) -> &ComparedSide;

    /// Names the results of both sides. Others give another name.
    fn results(&self) -> &str;

    /// Those that differ.
    async fn files(&mut self, end: Instant) -> StoreResult<Option<Vec<FileChange>>>;

    /// Those in fact sets that only one side has: all entities that differ, and some that do not.
    async fn entities(&mut self, end: Instant) -> StoreResult<Option<[Vec<FoundEntity>; 2]>>;

    /// Those whose grade or attributes differ, or that only one side has, guesses included.
    async fn relationships(
        &mut self,
        semantic: bool,
        end: Instant,
    ) -> StoreResult<Option<Vec<RelationshipChange>>>;

    async fn containers(&mut self, end: Instant) -> StoreResult<Option<[Vec<Container>; 2]>>;

    /// The texts of these files.
    async fn texts(
        &mut self,
        files: &BTreeSet<ArtifactId>,
        end: Instant,
    ) -> StoreResult<Option<BTreeMap<ArtifactId, String>>>;
}

/// Why a side cannot be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfit {
    Unknown,
    /// A deployment reference without a deployment that runs.
    NotDeployed,
    /// The commit that runs there was never read.
    NotIndexed(String),
    NotReady(StageState),
}

#[async_trait]
pub trait Comparisons: Send + Sync {
    /// The inner error names the side: false is the older one.
    async fn compare(
        &self,
        scope: &TenantScope,
        older: &Named,
        newer: &Named,
    ) -> StoreResult<Result<Box<dyn Comparison>, (bool, Unfit)>>;
}

/// The place of these is no property of theirs, and they have neither header nor body.
fn is_only_there_or_not(kind: &EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::Module
            | EntityKind::Package
            | EntityKind::PackageVersion
            | EntityKind::Repository
    )
}

fn marks(older: Option<&FoundEntity>, newer: Option<&FoundEntity>) -> Vec<Mark> {
    let (older, newer) = match (older, newer) {
        (None, None) => return Vec::new(),
        (None, Some(_)) => return vec![Mark::Added],
        (Some(_), None) => return vec![Mark::Removed],
        (Some(older), Some(newer)) => (older, newer),
    };
    if is_only_there_or_not(&newer.entity.kind) {
        return Vec::new();
    }
    let differs = [
        (Mark::Moved, older.path != newer.path),
        (
            Mark::Signature,
            older.entity.signature != newer.entity.signature,
        ),
        (
            Mark::Body,
            older.entity.content_hash != newer.entity.content_hash,
        ),
    ];
    let differs = differs.into_iter().filter(|(_, differs)| *differs);
    differs.map(|(mark, _)| mark).collect()
}

/// Sorted by full name and kind.
pub fn entity_changes(older: &[FoundEntity], newer: &[FoundEntity]) -> Vec<EntityChange> {
    let mut both: BTreeMap<&EntityKey, [Option<&FoundEntity>; 2]> = BTreeMap::new();
    for (at, side) in [older, newer].into_iter().enumerate() {
        for one in side {
            both.entry(&one.entity.key).or_default()[at] = Some(one);
        }
    }
    let change = |[older, newer]: [Option<&FoundEntity>; 2]| {
        let marks = marks(older, newer);
        let entity = newer.or(older)?.name();
        (!marks.is_empty()).then(|| EntityChange {
            entity,
            marks,
            older: older.and_then(FoundEntity::place),
            newer: newer.and_then(FoundEntity::place),
        })
    };
    let mut out: Vec<EntityChange> = both.into_values().filter_map(change).collect();
    out.sort_by(|a, b| a.entity.cmp(&b.entity));
    out
}

/// What an event lists: entities that differ themselves, and those at whose ends a relationship
/// differs. Sorted.
pub fn changed_entities(
    entities: &[EntityChange],
    relationships: &[RelationshipChange],
) -> Vec<ChangedEntity> {
    let mut out: BTreeMap<&EntityName, Vec<Mark>> = BTreeMap::new();
    for change in entities {
        out.insert(&change.entity, change.marks.clone());
    }
    let ends = relationships.iter().flat_map(|r| [&r.source, &r.target]);
    for end in ends.collect::<BTreeSet<_>>() {
        out.entry(end).or_default().push(Mark::Relationships);
    }
    let changed = |(entity, marks): (&EntityName, _)| ChangedEntity {
        entity: entity.clone(),
        marks,
    };
    out.into_iter().map(changed).collect()
}

/// Each side as somebody sees it who asks for this grade.
fn at_grade(
    mut changes: Vec<RelationshipChange>,
    min_grade: EvidenceGrade,
    runtime: RuntimeMode,
) -> Vec<RelationshipChange> {
    if runtime == RuntimeMode::Only {
        // All that is stored for a revision is static.
        return Vec::new();
    }
    for change in &mut changes {
        for side in [&mut change.older, &mut change.newer] {
            side.take_if(|state| state.grade < min_grade);
        }
    }
    changes.retain(|change| change.older != change.newer);
    changes.sort_by(|a, b| {
        let key = |c: &RelationshipChange| (c.kind.as_str().to_owned(), c.source.clone());
        let rest = |c: &RelationshipChange| (c.target.clone(), c.qualifier.clone());
        (key(a), rest(a)).cmp(&(key(b), rest(b)))
    });
    changes
}

fn rename(
    older: &FoundEntity,
    newer: &FoundEntity,
    attrs: cie_core::Attributes,
    revision: &RevisionId,
) -> Rename {
    let (source, target) = (newer.name(), older.name());
    let reference = match &newer.entity.location {
        Some(span) => EvidenceRef::SourceSpan { span: span.clone() },
        None => EvidenceRef::IndexRecord {
            locator: source.qualified_name.clone(),
        },
    };
    let mut evidence = Evidence {
        id: EvidenceId::from_raw(""),
        method: EvidenceMethod::Heuristic,
        static_grade: Some(EvidenceGrade::Inferred),
        confidence: None,
        producer: producer(),
        verifier: None,
        revision: revision.clone(),
        reference,
    };
    evidence.id = evidence.derived_id();
    let kind = RelationshipKind::Supersedes;
    Rename {
        relationship: Relationship {
            id: derive_relationship_id(kind.as_str(), &source.key, &target.key, None),
            kind,
            source: source.key.clone(),
            target: target.key.clone(),
            attrs,
            evidence: vec![evidence.id.clone()],
        },
        newer: source,
        older: target,
        evidence,
    }
}

/// Those that only the older side has and whose body is short. `None` if the time is up.
async fn short_bodies(
    comparison: &mut dyn Comparison,
    older: &[FoundEntity],
    changes: &[EntityChange],
    end: Instant,
) -> StoreResult<Option<BTreeSet<EntityKey>>> {
    let gone = changes.iter().filter(|c| c.marks == [Mark::Removed]);
    let gone: BTreeSet<&EntityKey> = gone.map(|change| &change.entity.key).collect();
    let is_item = |kind: &EntityKind| {
        matches!(
            kind,
            EntityKind::Function | EntityKind::Test | EntityKind::Type
        )
    };
    let items = older.iter().map(|one| &one.entity);
    let items = items.filter(|e| gone.contains(&e.key) && is_item(&e.kind));
    let items: Vec<_> = items
        .filter_map(|e| Some((e, e.location.as_ref()?)))
        .collect();
    let files = items.iter().map(|(_, place)| place.artifact_id.clone());
    let Some(texts) = comparison.texts(&files.collect(), end).await? else {
        return Ok(None);
    };
    let short = items.into_iter().filter(|(entity, place)| {
        let text = texts.get(&place.artifact_id);
        let range = place.start_byte as usize..place.end_byte as usize;
        let code = text.and_then(|text| text.get(range));
        code.is_none_or(|code| is_short(code, entity.signature.as_deref()))
    });
    Ok(Some(short.map(|(entity, _)| entity.key.clone()).collect()))
}

/// Sorted by the newer name.
fn find_renames(
    found: &[Vec<FoundEntity>; 2],
    changes: &[EntityChange],
    containers: &[Vec<Container>; 2],
    short: &BTreeSet<EntityKey>,
    revision: &RevisionId,
) -> Vec<Rename> {
    let with = |mark: Mark, side: &'_ [FoundEntity]| -> BTreeSet<EntityKey> {
        let marked = changes.iter().filter(|change| change.marks == [mark]);
        let marked: BTreeSet<_> = marked.map(|change| &change.entity.key).collect();
        let keys = side.iter().map(|one| &one.entity.key);
        keys.filter(|key| marked.contains(key)).cloned().collect()
    };
    let only = [with(Mark::Removed, &found[0]), with(Mark::Added, &found[1])];
    let only = [0, 1].map(|at| -> Vec<&Entity> {
        let all = found[at].iter().map(|one| &one.entity);
        all.filter(|entity| only[at].contains(&entity.key))
            .collect()
    });
    let side = |at: usize| Side {
        only: &only[at],
        containers: &containers[at],
    };
    let known = found.each_ref().map(|side| {
        let all = side.iter().map(|one| (&one.entity.key, one));
        all.collect::<BTreeMap<_, _>>()
    });
    let mut out = Vec::new();
    for pair in renames(&side(0), &side(1), short) {
        // An older module that still exists can stand in a set that both sides have.
        let older = known[0].get(&pair.older).map(|one| (*one).clone());
        let older = older.or_else(|| {
            let container = containers[0].iter().find(|c| c.key == pair.older)?;
            Some(FoundEntity {
                entity: Entity {
                    key: container.key.clone(),
                    kind: container.kind.clone(),
                    name: String::new(),
                    qualified_name: container.qualified_name.clone(),
                    symbol: None,
                    location: None,
                    signature: None,
                    content_hash: None,
                },
                path: None,
            })
        });
        if let (Some(older), Some(newer)) = (older, known[1].get(&pair.newer)) {
            out.push(rename(&older, newer, pair.step.attributes(), revision));
        }
    }
    out.sort_by(|a, b| (&a.newer, &a.older).cmp(&(&b.newer, &b.older)));
    out
}

/// What the request compares, apart from how much of it is wanted.
fn compared(request: &ChangesRequest, results: &str) -> String {
    let runtime = format!("{:?}", request.runtime);
    let parts = [results, request.min_grade_name(), &runtime];
    derive_id("cie:changes", &parts).to_hex().to_string()
}

impl ChangesRequest {
    fn min_grade_name(&self) -> &'static str {
        match self.min_grade {
            EvidenceGrade::Inferred => "inferred",
            EvidenceGrade::Structural => "structural",
            EvidenceGrade::Declared => "declared",
            EvidenceGrade::Verified => "verified",
        }
    }

    fn wants(&self, list: ChangeList) -> bool {
        match &self.resume {
            Some(cursor) => cursor.list == list,
            None => list != ChangeList::Renames || self.wants_guesses(),
        }
    }

    fn wants_guesses(&self) -> bool {
        self.min_grade == EvidenceGrade::Inferred && self.runtime != RuntimeMode::Only
    }

    fn cut<T>(&self, list: ChangeList, all: Vec<T>, compared: &str) -> Listed<T> {
        let total = all.len() as u64;
        let from = self.resume.as_ref().map_or(0, |cursor| cursor.after);
        let most = self.max_entries.clamp(1, Self::MAX_ENTRIES) as usize;
        let from = usize::try_from(from).unwrap_or(usize::MAX);
        let items: Vec<T> = all.into_iter().skip(from).take(most).collect();
        let after = from.saturating_add(items.len()) as u64;
        Listed {
            items,
            total,
            next: (after < total).then(|| ChangeCursor {
                list,
                compared: compared.to_owned(),
                after,
            }),
        }
    }
}

/// What differs between two revisions of a project (ADR 0023, section 1). Nobody checks which one
/// is older.
pub async fn changes_between(
    store: &dyn Comparisons,
    scope: &TenantScope,
    request: &ChangesRequest,
) -> Result<Changes, ChangesError> {
    use ChangeList as L;
    let end = Instant::now() + request.timeout.min(ChangesRequest::MAX_TIMEOUT);
    let (older, newer) = (&request.older, &request.newer);
    let opened = store.compare(scope, older, newer).await?;
    let mut comparison = opened.map_err(|(is_newer, unfit)| {
        let side = if is_newer { newer } else { older };
        match unfit {
            Unfit::Unknown => ChangesError::Unknown(side.clone()),
            Unfit::NotDeployed => ChangesError::NotDeployed(side.clone()),
            Unfit::NotIndexed(commit) => ChangesError::NotIndexed {
                side: side.clone(),
                commit,
            },
            Unfit::NotReady(state) => ChangesError::NotReady {
                side: side.clone(),
                state,
            },
        }
    })?;
    let comparison = comparison.as_mut();
    let compared = compared(request, comparison.results());
    if request
        .resume
        .as_ref()
        .is_some_and(|r| r.compared != compared)
    {
        return Err(ChangesError::Replaced);
    }
    let (older, newer) = (comparison.older().clone(), comparison.newer().clone());
    let missing = [&older, &newer].map(|side| side.missing_semantic.is_some());
    let mut out = Changes {
        same_revision: older.revision == newer.revision,
        semantic_compared: missing == [false, false],
        older,
        newer,
        files: None,
        entities: None,
        relationships: None,
        renames: None,
        late: Vec::new(),
    };
    if out.same_revision {
        out.files = Some(request.cut(L::Files, Vec::new(), &compared));
        out.entities = Some(request.cut(L::Entities, Vec::new(), &compared));
        out.relationships = Some(request.cut(L::Relationships, Vec::new(), &compared));
        let renames = || request.cut(L::Renames, Vec::new(), &compared);
        out.renames = request.wants(L::Renames).then(renames);
        return Ok(out);
    }
    if request.wants(L::Files) {
        let found = comparison.files(end).await?;
        out.files = found.map(|all| request.cut(L::Files, all, &compared));
    }
    if request.wants(L::Entities) || request.wants(L::Renames) {
        // Without the renames nobody could say which entities they explain.
        let found = match comparison.entities(end).await? {
            Some(found) if request.wants_guesses() => {
                let mut entities = entity_changes(&found[0], &found[1]);
                let containers = comparison.containers(end).await?;
                let short = short_bodies(comparison, &found[0], &entities, end).await?;
                containers.zip(short).map(|(containers, short)| {
                    let revision = &out.newer.revision;
                    let renames = find_renames(&found, &entities, &containers, &short, revision);
                    let pairs = renames.iter().flat_map(|r| [&r.newer.key, &r.older.key]);
                    let paired: BTreeSet<&EntityKey> = pairs.collect();
                    // An older one whose name is in use again can have changed besides.
                    let is_one_sided =
                        |c: &EntityChange| c.marks == [Mark::Added] || c.marks == [Mark::Removed];
                    entities.retain(|c| !(is_one_sided(c) && paired.contains(&c.entity.key)));
                    (entities, Some(renames))
                })
            }
            Some(found) => Some((entity_changes(&found[0], &found[1]), None)),
            None => None,
        };
        // Computing takes time too.
        if let Some((entities, renames)) = found.filter(|_| Instant::now() < end) {
            if request.wants(L::Entities) {
                out.entities = Some(request.cut(L::Entities, entities, &compared));
            }
            if request.wants(L::Renames) {
                out.renames = renames.map(|all| request.cut(L::Renames, all, &compared));
            }
        }
    }
    if request.wants(L::Relationships) {
        let found = comparison.relationships(out.semantic_compared, end).await?;
        let found = found.map(|all| at_grade(all, request.min_grade, request.runtime));
        out.relationships = found.map(|all| request.cut(L::Relationships, all, &compared));
    }
    for (list, is_there) in [
        (L::Files, out.files.is_some()),
        (L::Entities, out.entities.is_some()),
        (L::Relationships, out.relationships.is_some()),
        (L::Renames, out.renames.is_some()),
    ] {
        if request.wants(list) && !is_there {
            out.late.push(list);
        }
    }
    if out.semantic_compared && request.wants(L::Relationships) {
        return Ok(out);
    }
    // What was not compared cannot be outdated for this answer.
    for side in [&mut out.older, &mut out.newer] {
        side.standing
            .outdated
            .retain(|stage| *stage != Stage::Semantic);
    }
    Ok(out)
}
