use crate::error::{IngestionError, Result};
use blake3::Hash;
use cie_core::{ArtifactId, ProjectId, RevisionId, RevisionRef, TenantScope};
use std::fmt;
use std::path::{Component, Path};

/// Ingestion-local identity for a repository. The frozen core ID list does not
/// include a repository ID; repositories are scoped by tenant + project + name.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepositoryId(String);

impl RepositoryId {
    pub fn new(scope: &TenantScope, name: &str) -> Result<Self> {
        if name.trim().is_empty() {
            return Err(IngestionError::invalid_source("repository name is empty"));
        }
        Ok(Self(
            derive_hash(
                "cie:repository",
                &[scope.tenant_id.as_str(), scope.project_id.as_str(), name],
            )
            .to_hex()
            .to_string(),
        ))
    }

    /// For values read back from storage. Prefer `new` for construction.
    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RepositoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for RepositoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable encoding shared by every ingestion-derived ID:
/// `hex(blake3(domain || 0x00 || field1 || 0x00 || ...))`.
pub(crate) fn derive_hash(domain: &str, fields: &[&str]) -> Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain.as_bytes());
    for field in fields {
        hasher.update(&[0]);
        hasher.update(field.as_bytes());
    }
    hasher.finalize()
}

pub fn content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn is_valid_content_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn artifact_id(project_id: &ProjectId, path: &str, hash: &str) -> ArtifactId {
    ArtifactId::from_hash(derive_hash(
        "cie:artifact",
        &[project_id.as_str(), path, hash],
    ))
}

/// Hash of the full, sorted path -> content-hash manifest. Included in the
/// revision ID so identical trees at the same source reference get one ID.
pub fn manifest_hash(entries: &[(&str, &str)]) -> Hash {
    let mut sorted = entries.to_vec();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
    let fields: Vec<&str> = sorted
        .iter()
        .flat_map(|(path, hash)| [*path, *hash])
        .collect();
    derive_hash("cie:manifest", &fields)
}

pub fn revision_id(
    repository_id: &RepositoryId,
    reference: &RevisionRef,
    manifest: Hash,
) -> RevisionId {
    RevisionId::from_hash(derive_hash(
        "cie:revision",
        &[
            repository_id.as_str(),
            &reference.to_string(),
            manifest.to_hex().as_ref(),
        ],
    ))
}

/// Normalises a project-relative path to `/` separators and rejects escapes.
pub fn normalize_relative_path(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => {
                let value = value
                    .to_str()
                    .ok_or_else(|| IngestionError::invalid_source("path is not valid UTF-8"))?;
                parts.push(value);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(IngestionError::invalid_source(format!(
                    "path escapes the source root: {}",
                    path.display()
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(IngestionError::invalid_source("empty relative path"));
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{ProjectId, TenantId};

    #[test]
    fn derived_hash_is_stable_and_order_independent_for_manifest() {
        let a = manifest_hash(&[("b", "2"), ("a", "1")]);
        let b = manifest_hash(&[("a", "1"), ("b", "2")]);
        assert_eq!(a, b);
        assert_ne!(a, manifest_hash(&[("a", "2"), ("b", "1")]));
    }

    #[test]
    fn content_hash_is_blake3_hex() {
        let hash = content_hash(b"hello");
        assert_eq!(hash.len(), 64);
        assert!(is_valid_content_hash(&hash));
    }

    #[test]
    fn repository_id_is_scoped_and_deterministic() {
        let tenant = TenantId::from_hash(derive_hash("test:tenant", &["t"]));
        let project = ProjectId::from_hash(derive_hash("test:project", &["p"]));
        let scope = TenantScope::new(tenant, project);
        let first = RepositoryId::new(&scope, "repo").unwrap();
        let second = RepositoryId::new(&scope, "repo").unwrap();
        let other = RepositoryId::new(&scope, "other").unwrap();
        assert_eq!(first, second);
        assert_ne!(first, other);
    }

    #[test]
    fn rejects_escaping_paths() {
        assert!(normalize_relative_path(Path::new("a/b.rs")).is_ok());
        assert!(normalize_relative_path(Path::new("../secret.rs")).is_err());
        assert!(normalize_relative_path(Path::new("/absolute.rs")).is_err());
    }
}
