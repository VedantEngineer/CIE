use crate::Stage;
use crate::ids::{ArtifactId, EntityKey, EvidenceId, RelationshipId, RevisionId};
use crate::ids::{derive_evidence_id, derive_verified_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    SourceFile,
    Document,
    Configuration,
    ExternalRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Repository,
    Package,
    Module,
    Type,
    Function,
    Test,
    ConfigKey,
    Service,
    DocSection,
    /// One dependency declaration in one manifest (ADR 0018).
    ExternalDependency,
    /// A resolved package name, version and source.
    PackageVersion,
    /// Namespaced extension kind, e.g. "monitoring.Operation".
    Extension(String),
}

impl EntityKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Repository => "repository",
            Self::Package => "package",
            Self::Module => "module",
            Self::Type => "type",
            Self::Function => "function",
            Self::Test => "test",
            Self::ConfigKey => "config_key",
            Self::Service => "service",
            Self::DocSection => "doc_section",
            Self::ExternalDependency => "external_dependency",
            Self::PackageVersion => "package_version",
            Self::Extension(name) => name.as_str(),
        }
    }
}

impl fmt::Display for EntityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RelationshipKind {
    Contains,
    Defines,
    References,
    Calls,
    Implements,
    Extends,
    Imports,
    DependsOn,
    Tests,
    Documents,
    Configures,
    Supersedes,
    /// A method overrides or implements a trait/base-type method (RFC 0002).
    Overrides,
    ObservedIn,
    ExecutedAs,
    DeployedIn,
    /// Namespaced extension kind, e.g. "monitoring.OBSERVES".
    Extension(String),
}

impl RelationshipKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Contains => "CONTAINS",
            Self::Defines => "DEFINES",
            Self::References => "REFERENCES",
            Self::Calls => "CALLS",
            Self::Implements => "IMPLEMENTS",
            Self::Extends => "EXTENDS",
            Self::Imports => "IMPORTS",
            Self::DependsOn => "DEPENDS_ON",
            Self::Tests => "TESTS",
            Self::Documents => "DOCUMENTS",
            Self::Configures => "CONFIGURES",
            Self::Supersedes => "SUPERSEDES",
            Self::Overrides => "OVERRIDES",
            Self::ObservedIn => "OBSERVED_IN",
            Self::ExecutedAs => "EXECUTED_AS",
            Self::DeployedIn => "DEPLOYED_IN",
            Self::Extension(name) => name.as_str(),
        }
    }

    /// Runtime relationships are excluded by default and selected via explicit query runtime mode.
    pub fn is_runtime(&self) -> bool {
        matches!(self, Self::ObservedIn | Self::ExecutedAs | Self::DeployedIn)
    }
}

impl fmt::Display for RelationshipKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static evidence grade, ordered weakest to strongest for comparison.
/// Operational/runtime evidence is NOT part of this ordering; it is tracked separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceGrade {
    Inferred = 0,
    Structural = 1,
    Declared = 2,
    Verified = 3,
}

impl EvidenceGrade {
    /// Minimum grade of a query that states none. Guesses are too often wrong to be
    /// returned without being asked for (ADR 0018).
    pub const QUERY_DEFAULT: Self = Self::Structural;

    pub fn rank(self) -> u8 {
        self as u8
    }

    pub fn is_static(self) -> bool {
        true
    }
}

impl fmt::Display for EvidenceGrade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Inferred => "inferred",
            Self::Structural => "structural",
            Self::Declared => "declared",
            Self::Verified => "verified",
        };
        f.write_str(s)
    }
}

/// Query-time runtime relationship selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    #[default]
    Exclude,
    Include,
    Only,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceMethod {
    SyntaxTree,
    SemanticIndex,
    Manifest,
    DocumentReference,
    Heuristic,
    LlmInference,
    RuntimeObservation,
    ManualAssertion,
    /// Extension-defined method, namespaced.
    Extension(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProducerRef {
    pub name: String,
    pub version: String,
}

impl ProducerRef {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
        }
    }
}

impl fmt::Display for ProducerRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SymbolId(pub String);

impl SymbolId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceSpan {
    pub artifact_id: ArtifactId,
    /// Byte offset start (inclusive).
    pub start_byte: u32,
    /// Byte offset end (exclusive).
    pub end_byte: u32,
    /// 1-based start line.
    pub start_line: u32,
    /// 1-based start column (bytes on line).
    pub start_col: u32,
    /// 1-based end line.
    pub end_line: u32,
    /// 1-based end column (bytes on line).
    pub end_col: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Language {
    pub name: String,
}

impl Language {
    pub fn rust() -> Self {
        Self {
            name: "rust".to_owned(),
        }
    }
}

/// Opaque, validated-per-kind attributes. Stored as a deterministic map.
pub type Attributes = BTreeMap<String, serde_json::Value>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: ArtifactId,
    pub kind: ArtifactKind,
    pub uri: String,
    pub content_hash: String,
    pub language: Option<Language>,
    pub size_bytes: u64,
    pub generated: bool,
    pub vendored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entity {
    pub key: EntityKey,
    pub kind: EntityKind,
    pub name: String,
    pub qualified_name: String,
    pub symbol: Option<SymbolId>,
    pub location: Option<SourceSpan>,
    pub signature: Option<String>,
    /// Hash of the body, ignoring comments and whitespace (RFC 0002). Shows that
    /// an entity changed and supports rename detection; never part of identity.
    pub content_hash: Option<String>,
}

impl RelationshipKind {
    /// The one stage that finds a kind of relationship. `None` for kinds that are made when a
    /// question asks for them, and for those that nothing finds yet.
    pub fn stage(&self) -> Option<Stage> {
        use RelationshipKind as K;
        match self {
            K::Contains | K::Imports | K::DependsOn | K::Documents => Some(Stage::Syntax),
            K::Calls
            | K::References
            | K::Defines
            | K::Implements
            | K::Extends
            | K::Overrides
            | K::Tests => Some(Stage::Semantic),
            K::Configures
            | K::Supersedes
            | K::ObservedIn
            | K::ExecutedAs
            | K::DeployedIn
            | K::Extension(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relationship {
    pub id: RelationshipId,
    pub kind: RelationshipKind,
    pub source: EntityKey,
    pub target: EntityKey,
    pub attrs: Attributes,
    /// Must never be empty. Enforced by validation.
    pub evidence: Vec<EvidenceId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EvidenceRef {
    SourceSpan {
        span: SourceSpan,
    },
    IndexRecord {
        locator: String,
    },
    ModelRun {
        model: String,
        prompt_version: String,
        input_hash: String,
    },
    ExternalRecord {
        system: String,
        record_id: String,
    },
    Manifest {
        artifact_id: ArtifactId,
        locator: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub id: EvidenceId,
    pub method: EvidenceMethod,
    /// Static grade for static evidence. `None` for runtime/operational evidence,
    /// which is tracked separately and never raises effective static grade.
    pub static_grade: Option<EvidenceGrade>,
    pub confidence: Option<f32>,
    pub producer: ProducerRef,
    /// Who accepted what the producer says. There for `Verified`, and only for it (ADR 0024,
    /// section 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<ProducerRef>,
    pub revision: RevisionId,
    pub reference: EvidenceRef,
}

impl Evidence {
    /// The identifier that belongs to the other fields.
    pub fn derived_id(&self) -> EvidenceId {
        let place = crate::ids::canonical_evidence_ref(&self.reference);
        let (producer, revision) = (&self.producer, &self.revision);
        match &self.verifier {
            None => derive_evidence_id(&producer.name, &producer.version, revision, &place),
            Some(verifier) => derive_verified_id(producer, verifier, revision, &place),
        }
    }

    /// Whether it names a verifier exactly if it is `Verified`.
    pub fn has_fitting_verifier(&self) -> bool {
        self.verifier.is_some() == (self.static_grade == Some(EvidenceGrade::Verified))
    }

    pub fn is_runtime(&self) -> bool {
        self.static_grade.is_none()
    }
}

/// A batch produced by adapters. Core validates and persists it; adapters never write storage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtractionBatch {
    pub entities: Vec<Entity>,
    pub relationships: Vec<Relationship>,
    pub evidence: Vec<Evidence>,
}

impl ExtractionBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty() && self.relationships.is_empty() && self.evidence.is_empty()
    }
}
