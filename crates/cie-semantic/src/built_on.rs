//! The part of the syntax result that the resolver reads (ADR 0024, section 3).

use cie_core::{DuplicateKey, Sorted, SourceSpan};
use cie_core::{Entity, EntityKey, EntityKind, Fingerprint, Relationship, RelationshipKind};
use serde::Serialize;
use std::collections::BTreeSet;

/// An entity from a Rust or Cargo file. Its signature, body hash and symbol are not here, so
/// the resolver cannot use them without this type, and with it the fingerprint, changing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeEntity {
    pub key: EntityKey,
    pub kind: EntityKind,
    pub name: String,
    pub qualified_name: String,
    pub location: Option<SourceSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Contains,
    DependsOn,
}

/// A relationship without its attributes and evidence, which the resolver does not read.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct CodeLink {
    pub kind: LinkKind,
    pub source: EntityKey,
    pub target: EntityKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuiltOnSyntax {
    entities: Sorted<EntityKey, CodeEntity>,
    links: BTreeSet<CodeLink>,
}

impl Fingerprint for BuiltOnSyntax {
    const DOMAIN: &'static str = "cie:built-on:semantic";
}

impl BuiltOnSyntax {
    /// Takes its part out of all that the syntax stage found.
    pub fn new(entities: &[Entity], relationships: &[Relationship]) -> Result<Self, DuplicateKey> {
        let other = [EntityKind::DocSection, EntityKind::Repository];
        let code = entities.iter().filter(|e| !other.contains(&e.kind));
        let code = code.map(|entity| {
            let code = CodeEntity {
                key: entity.key.clone(),
                kind: entity.kind.clone(),
                name: entity.name.clone(),
                qualified_name: entity.qualified_name.clone(),
                location: entity.location.clone(),
            };
            (entity.key.clone(), code)
        });
        let links = relationships.iter().filter_map(|relationship| {
            let kind = match relationship.kind {
                RelationshipKind::Contains => LinkKind::Contains,
                RelationshipKind::DependsOn => LinkKind::DependsOn,
                _ => return None,
            };
            Some(CodeLink {
                kind,
                source: relationship.source.clone(),
                target: relationship.target.clone(),
            })
        });
        Ok(Self {
            entities: Sorted::new(code)?,
            links: links.collect(),
        })
    }

    /// In the order of their keys.
    pub fn entities(&self) -> impl Iterator<Item = &CodeEntity> {
        self.entities.values()
    }

    pub fn entity(&self, key: &EntityKey) -> Option<&CodeEntity> {
        self.entities.get(key)
    }

    pub fn links(&self, kind: LinkKind) -> impl Iterator<Item = (&EntityKey, &EntityKey)> {
        let links = self.links.iter().filter(move |link| link.kind == kind);
        links.map(|link| (&link.source, &link.target))
    }
}
