use crate::model::{EvidenceRef, ProducerRef};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Macro to define a typed ID newtype backed by a blake3 hex string.
/// The inner value is private to preserve type safety; construct via `from_hash`/`from_raw`.
macro_rules! typed_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Construct from a 32-byte blake3 hash.
            pub fn from_hash(hash: blake3::Hash) -> Self {
                Self(hash.to_hex().to_string())
            }

            /// Construct from a pre-validated raw string. Intended for deserialization/tests.
            pub fn from_raw(raw: impl Into<String>) -> Self {
                Self(raw.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

typed_id!(
    /// Tenant isolation boundary. Required in every storage call.
    TenantId
);
typed_id!(
    /// Project within a tenant.
    ProjectId
);
typed_id!(
    /// A concrete revision (workspace, git, or deployment snapshot record).
    RevisionId
);
typed_id!(
    /// Content-addressed artifact identity.
    ArtifactId
);
typed_id!(
    /// Stable identity for an entity across revisions.
    EntityKey
);
typed_id!(
    /// Identity for a relationship edge.
    RelationshipId
);
typed_id!(
    /// Identity for an evidence record.
    EvidenceId
);

typed_id!(
    /// A span of file content, the unit of search (ADR 0020).
    ChunkId
);

/// Deterministic ID derivation helpers. Encoding is fixed by RFC-0001:
/// `blake3(domain || "\0" || field1 || "\0" || field2 || ...)` where fields are
/// UTF-8 strings and integer fields are decimal. The domain prefix prevents
/// cross-type collisions.
pub fn derive_id(domain: &str, fields: &[&str]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain.as_bytes());
    for field in fields {
        hasher.update(b"\0");
        hasher.update(field.as_bytes());
    }
    hasher.finalize()
}

pub fn derive_tenant_id(name: &str) -> TenantId {
    TenantId::from_hash(derive_id("cie:tenant", &[name]))
}

pub fn derive_project_id(tenant: &TenantId, name: &str) -> ProjectId {
    ProjectId::from_hash(derive_id("cie:project", &[tenant.as_str(), name]))
}

pub fn derive_artifact_id(project: &ProjectId, path: &str, content_hash: &str) -> ArtifactId {
    ArtifactId::from_hash(derive_id(
        "cie:artifact",
        &[project.as_str(), path, content_hash],
    ))
}

pub fn derive_chunk_id(content_hash: &str, start: u32, end: u32, chunker: &str) -> ChunkId {
    ChunkId::from_hash(derive_id(
        "cie:chunk",
        &[content_hash, &start.to_string(), &end.to_string(), chunker],
    ))
}

/// Always keyed on the qualified name, never on a semantic-index symbol, so every
/// producer derives the same key for the same entity (RFC 0002).
pub fn derive_entity_key(project: &ProjectId, kind: &str, qualified_name: &str) -> EntityKey {
    EntityKey::from_hash(derive_id(
        "cie:entity",
        &[project.as_str(), kind, qualified_name],
    ))
}

pub fn derive_relationship_id(
    kind: &str,
    source: &EntityKey,
    target: &EntityKey,
    qualifier: Option<&str>,
) -> RelationshipId {
    let q = qualifier.unwrap_or("");
    RelationshipId::from_hash(derive_id(
        "cie:relationship",
        &[kind, source.as_str(), target.as_str(), q],
    ))
}

pub fn derive_evidence_id(
    producer_name: &str,
    producer_version: &str,
    revision: &RevisionId,
    reference: &str,
) -> EvidenceId {
    EvidenceId::from_hash(derive_id(
        "cie:evidence",
        &[
            producer_name,
            producer_version,
            revision.as_str(),
            reference,
        ],
    ))
}

/// The same with the verifier, so that evidence without one keeps the identifier it had.
pub fn derive_verified_id(
    producer: &ProducerRef,
    verifier: &ProducerRef,
    revision: &RevisionId,
    reference: &str,
) -> EvidenceId {
    EvidenceId::from_hash(derive_id(
        "cie:evidence",
        &[
            &producer.name,
            &producer.version,
            revision.as_str(),
            reference,
            &verifier.name,
            &verifier.version,
        ],
    ))
}

/// Canonical string form of `EvidenceRef`, used as the `reference_locator` field
/// of `derive_evidence_id` (RFC 0001 §5). Stable and test-locked.
pub fn canonical_evidence_ref(reference: &EvidenceRef) -> String {
    match reference {
        EvidenceRef::SourceSpan { span } => format!(
            "span:{}:{}:{}",
            span.artifact_id, span.start_byte, span.end_byte
        ),
        EvidenceRef::IndexRecord { locator } => format!("index:{locator}"),
        EvidenceRef::ModelRun {
            model,
            prompt_version,
            input_hash,
        } => format!("model:{model}:{prompt_version}:{input_hash}"),
        EvidenceRef::ExternalRecord { system, record_id } => {
            format!("external:{system}:{record_id}")
        }
        EvidenceRef::Manifest {
            artifact_id,
            locator,
        } => format!("manifest:{artifact_id}:{locator}"),
    }
}
