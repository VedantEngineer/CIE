//! The errors of the graph, and the names of its kinds.

use cie_core::{
    CieError, EntityKind, Evidence, EvidenceGrade, EvidenceId, Relationship, RelationshipKind,
    RuntimeMode,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GraphError {
    #[error("graph storage error: {0}")]
    Storage(String),
    #[error(transparent)]
    Core(#[from] CieError),
}

pub type Result<T> = std::result::Result<T, GraphError>;

pub fn parse_entity_kind(value: &str) -> EntityKind {
    match value {
        "repository" => EntityKind::Repository,
        "package" => EntityKind::Package,
        "module" => EntityKind::Module,
        "type" => EntityKind::Type,
        "function" => EntityKind::Function,
        "test" => EntityKind::Test,
        "config_key" => EntityKind::ConfigKey,
        "service" => EntityKind::Service,
        "doc_section" => EntityKind::DocSection,
        "external_dependency" => EntityKind::ExternalDependency,
        "package_version" => EntityKind::PackageVersion,
        other => EntityKind::Extension(other.to_owned()),
    }
}

pub fn parse_relationship_kind(value: &str) -> RelationshipKind {
    match value {
        "CONTAINS" => RelationshipKind::Contains,
        "DEFINES" => RelationshipKind::Defines,
        "REFERENCES" => RelationshipKind::References,
        "CALLS" => RelationshipKind::Calls,
        "IMPLEMENTS" => RelationshipKind::Implements,
        "EXTENDS" => RelationshipKind::Extends,
        "IMPORTS" => RelationshipKind::Imports,
        "DEPENDS_ON" => RelationshipKind::DependsOn,
        "TESTS" => RelationshipKind::Tests,
        "DOCUMENTS" => RelationshipKind::Documents,
        "CONFIGURES" => RelationshipKind::Configures,
        "SUPERSEDES" => RelationshipKind::Supersedes,
        "OVERRIDES" => RelationshipKind::Overrides,
        "OBSERVED_IN" => RelationshipKind::ObservedIn,
        "EXECUTED_AS" => RelationshipKind::ExecutedAs,
        "DEPLOYED_IN" => RelationshipKind::DeployedIn,
        other => RelationshipKind::Extension(other.to_owned()),
    }
}

/// Convenience query over loaded rows applying `min_grade` (static only) and
/// `runtime` selection (RFC 0001 §6).
pub fn filter_relationships(
    relationships: &[Relationship],
    evidence: &[Evidence],
    min_grade: EvidenceGrade,
    runtime: RuntimeMode,
) -> Vec<Relationship> {
    let map: std::collections::BTreeMap<EvidenceId, Evidence> =
        evidence.iter().map(|e| (e.id.clone(), e.clone())).collect();
    cie_relationships::select_by_grade(relationships, &map, min_grade, runtime)
}
