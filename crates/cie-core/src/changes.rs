//! What differs between two revisions, and the events that tell about it (ADR 0023).

use crate::coverage::{Reading, SemanticCoverage};
use crate::deployment::Deployment;
use crate::ids::{EntityKey, RelationshipId, RevisionId};
use crate::model::{
    ArtifactKind, Attributes, EntityKind, Evidence, EvidenceGrade, Relationship, RelationshipKind,
    SourceSpan,
};
use crate::revision::{RevisionRef, Stage};
use crate::standing::{StageState, Standing};
use serde::{Deserialize, Serialize};

/// Enough to speak of an entity after its revision is gone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntityName {
    pub qualified_name: String,
    pub kind: EntityKind,
    pub key: EntityKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub path: String,
    pub span: SourceSpan,
}

/// How an entity differs. Lines that only shifted are no difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Added,
    Removed,
    /// It stands in another file.
    Moved,
    /// Something before its body differs, apart from spaces and comments.
    Signature,
    Body,
    /// In events only: a relationship that begins or ends here differs.
    Relationships,
}

impl Mark {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Moved => "moved",
            Self::Signature => "signature",
            Self::Body => "body",
            Self::Relationships => "relationships",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub content_hash: String,
    pub kind: ArtifactKind,
    pub generated: bool,
    pub vendored: bool,
}

/// A side is empty if its revision does not have the file, or left it out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub older: Option<FileState>,
    pub newer: Option<FileState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityChange {
    pub entity: EntityName,
    /// Sorted, never empty.
    pub marks: Vec<Mark>,
    pub older: Option<Place>,
    pub newer: Option<Place>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationshipState {
    /// The best one of all evidence.
    pub grade: EvidenceGrade,
    pub attrs: Attributes,
}

/// Other evidence alone is no change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationshipChange {
    pub id: RelationshipId,
    pub kind: RelationshipKind,
    pub source: EntityName,
    pub target: EntityName,
    pub qualifier: String,
    pub older: Option<RelationshipState>,
    pub newer: Option<RelationshipState>,
}

/// A guess that one entity replaced another one. Says nothing about what they contain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rename {
    pub newer: EntityName,
    pub older: EntityName,
    /// `SUPERSEDES`, from the newer to the older one. Its attributes name the rule.
    pub relationship: Relationship,
    pub evidence: Evidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeList {
    Files,
    Entities,
    Relationships,
    Renames,
}

/// Where a list goes on. Valid as long as nobody replaced a result that was compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeCursor {
    pub list: ChangeList,
    /// Names the compared results and the question.
    pub compared: String,
    pub after: u64,
}

/// A part of a sorted list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed<T> {
    pub items: Vec<T>,
    /// Of the whole list.
    pub total: u64,
    /// Set if the list was cut.
    pub next: Option<ChangeCursor>,
}

/// One of the two revisions of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparedSide {
    pub revision: RevisionId,
    /// The reference that led to it, if it was not named itself.
    pub reference: Option<RevisionRef>,
    /// Without a reference it has no age.
    pub standing: Standing,
    /// Why the semantic stage is not finished; `None` if it is.
    pub missing_semantic: Option<StageState>,
    pub coverage: SemanticCoverage,
    pub reading: Reading,
}

/// The answer to `ChangesBetween`. A list is missing if it was not asked for, or if the time ran
/// out, and then `late` names it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    pub older: ComparedSide,
    pub newer: ComparedSide,
    /// Both sides are one revision, so there is nothing to compare.
    pub same_revision: bool,
    /// If not, calls and the other relationships of the semantic stage are left out, because a
    /// side lacks them. See `ComparedSide::missing_semantic`.
    pub semantic_compared: bool,
    pub files: Option<Listed<FileChange>>,
    /// Without those that `renames` explains.
    pub entities: Option<Listed<EntityChange>>,
    pub relationships: Option<Listed<RelationshipChange>>,
    /// Only if guesses were asked for.
    pub renames: Option<Listed<Rename>>,
    /// Sorted.
    pub late: Vec<ChangeList>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedEntity {
    pub entity: EntityName,
    /// Sorted, never empty.
    pub marks: Vec<Mark>,
}

/// Something is different now for whoever keeps answers of CIE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Stage(StageEvent),
    Deployment(DeploymentEvent),
}

impl Event {
    /// Counts up from 1 within a generation, whatever the event tells of.
    pub fn number(&self) -> u64 {
        match self {
            Self::Stage(event) => event.number,
            Self::Deployment(event) => event.number,
        }
    }

    pub fn reference(&self) -> &RevisionRef {
        match self {
            Self::Stage(event) => &event.reference,
            Self::Deployment(event) => &event.reference,
        }
    }
}

/// A deployment was reported, or what is known of one was corrected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentEvent {
    pub number: u64,
    /// Milliseconds since 1970.
    pub time: i64,
    pub reference: RevisionRef,
    /// With its end as it was worked out then.
    pub deployment: Deployment,
    /// The commit for which the reference stood until then; `None` if for none.
    pub before: Option<String>,
    /// The one for which it stands now. The same as before if only an older record is new.
    pub after: Option<String>,
}

/// Another result answers for one stage of a reference than before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageEvent {
    pub number: u64,
    /// Milliseconds since 1970.
    pub time: i64,
    pub reference: RevisionRef,
    pub stage: Stage,
    /// The revision that answered until then; `None` if none did.
    pub before: Option<RevisionId>,
    /// The one that answers now. The same as before if only its facts are others.
    pub after: Option<RevisionId>,
    /// How many files differ, for the syntax stage. A changed constant belongs to no entity and
    /// shows only here.
    pub files: Option<u64>,
    /// How many entities differ.
    pub count: u64,
    /// Sorted. `None` if there are too many to list. Always empty for vectors.
    pub entities: Option<Vec<ChangedEntity>>,
}

/// A stage of a reference that has an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answering {
    pub reference: RevisionRef,
    pub stage: Stage,
    pub revision: RevisionId,
}

/// What a deployment reference stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub reference: RevisionRef,
    pub commit: String,
}

/// Where a reader of events begins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPosition {
    /// Another one after the events began anew.
    pub generation: String,
    /// Of the newest event, 0 if there is none.
    pub number: u64,
    /// What answers at this position, sorted by reference and stage.
    pub answers: Vec<Answering>,
    /// Sorted by reference.
    pub running: Vec<Running>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventHistory {
    /// The next ones in order. Empty means that nothing has changed.
    Events(Vec<Event>),
    /// Events are missing after the given position. The reader has to begin anew.
    NotAvailable,
}
