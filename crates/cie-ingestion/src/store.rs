use crate::blob::BlobStore;
use crate::connector::{ChangeSet, SourceKind};
use crate::error::Result;
use crate::ids::{artifact_id, content_hash, manifest_hash, revision_id};
use crate::rules::{IngestRules, SkipReason};
use cie_core::revision::ResolvedRevision;
use cie_core::{ReadinessLevel, RevisionId, RevisionRef, TenantScope};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Removed,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Removed => "removed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestChange {
    pub path: String,
    pub content_hash: String,
    pub artifact_id: String,
    pub change_kind: ChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
    pub revision: ResolvedRevision,
    pub created_revision: bool,
    pub new_blob_rows: u64,
    pub new_artifact_rows: u64,
    pub new_manifest_rows: u64,
    pub skipped: Vec<(String, SkipReason)>,
}

impl IngestOutcome {
    /// Phase 1 exit criterion: a repeated ingest of the same source writes no rows.
    pub fn is_noop(&self) -> bool {
        !self.created_revision
            && self.new_blob_rows == 0
            && self.new_artifact_rows == 0
            && self.new_manifest_rows == 0
    }
}

#[derive(Debug, Clone)]
struct PreparedFile {
    path: String,
    bytes: Vec<u8>,
    hash: String,
    artifact_id: String,
    kind: &'static str,
    size_bytes: u64,
    generated: bool,
    vendored: bool,
}

#[derive(Debug, Clone)]
struct ManifestEntry {
    hash: String,
    artifact_id: String,
}

/// Applies migrations from the repository root.
pub async fn migrate(pool: &PgPool) -> Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}

pub struct Ingestor {
    pool: PgPool,
    blobs: Arc<dyn BlobStore>,
    rules: IngestRules,
}

impl Ingestor {
    pub fn new(pool: PgPool, blobs: Arc<dyn BlobStore>) -> Self {
        Self {
            pool,
            blobs,
            rules: IngestRules::default(),
        }
    }

    pub fn with_rules(pool: PgPool, blobs: Arc<dyn BlobStore>, rules: IngestRules) -> Self {
        Self { pool, blobs, rules }
    }

    pub async fn ingest(
        &self,
        scope: &TenantScope,
        change_set: &ChangeSet,
    ) -> Result<IngestOutcome> {
        ensure_scope(&self.pool, scope).await?;

        let mut skipped = Vec::new();
        let mut prepared = Vec::new();
        for file in &change_set.files {
            let decision = self.rules.decide_path(&file.path);
            if let Some(reason) = decision.skip {
                skipped.push((file.path.clone(), reason));
                continue;
            }
            if file.bytes.len() as u64 > self.rules.max_file_bytes {
                skipped.push((file.path.clone(), SkipReason::TooLarge));
                continue;
            }
            let hash = content_hash(&file.bytes);
            prepared.push(PreparedFile {
                artifact_id: artifact_id(&scope.project_id, &file.path, &hash)
                    .as_str()
                    .to_owned(),
                path: file.path.clone(),
                bytes: file.bytes.clone(),
                hash,
                kind: artifact_kind_str(file.kind.clone()),
                size_bytes: file.bytes.len() as u64,
                generated: file.generated || decision.generated,
                vendored: file.vendored || decision.vendored,
            });
        }
        prepared.sort_by(|a, b| a.path.cmp(&b.path));
        skipped.sort_by(|a, b| a.0.cmp(&b.0));

        let mut new_blob_rows = 0;
        let mut new_artifact_rows = 0;
        for file in &prepared {
            self.blobs.put(scope, &file.hash, &file.bytes).await?;
        }

        let mut tx = self.pool.begin().await?;
        upsert_repository(
            &mut tx,
            scope,
            &change_set.repository_id,
            change_set.source_kind,
        )
        .await?;
        for file in &prepared {
            new_blob_rows += sqlx::query(
                "INSERT INTO artifact_blob \
                 (tenant_id, project_id, content_hash, size_bytes, blob_key) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (tenant_id, project_id, content_hash) DO NOTHING",
            )
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(file.hash.as_str())
            .bind(file.size_bytes as i64)
            .bind(file.hash.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            new_artifact_rows += sqlx::query(
                "INSERT INTO artifact \
                 (tenant_id, project_id, artifact_id, path, content_hash, kind, \
                  size_bytes, generated, vendored) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (tenant_id, project_id, artifact_id) DO NOTHING",
            )
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(file.artifact_id.as_str())
            .bind(file.path.as_str())
            .bind(file.hash.as_str())
            .bind(file.kind)
            .bind(file.size_bytes as i64)
            .bind(file.generated)
            .bind(file.vendored)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }

        let current: BTreeMap<String, ManifestEntry> = prepared
            .iter()
            .map(|file| {
                (
                    file.path.clone(),
                    ManifestEntry {
                        hash: file.hash.clone(),
                        artifact_id: file.artifact_id.clone(),
                    },
                )
            })
            .collect();
        let full_manifest_hash = manifest_hash(
            &current
                .iter()
                .map(|(path, entry)| (path.as_str(), entry.hash.as_str()))
                .collect::<Vec<_>>(),
        );
        let revision = revision_id(
            &change_set.repository_id,
            &change_set.reference,
            full_manifest_hash,
        );

        if let Some(existing) = load_revision(&mut tx, scope, &revision).await? {
            tx.commit().await?;
            return Ok(IngestOutcome {
                revision: existing,
                created_revision: false,
                new_blob_rows,
                new_artifact_rows,
                new_manifest_rows: 0,
                skipped,
            });
        }

        let base_revision_id: Option<String> = sqlx::query_scalar(
            "SELECT revision_id FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND repository_id = $3 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(change_set.repository_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        let base_manifest = match &base_revision_id {
            Some(base) => {
                load_full_manifest(&mut tx, scope, &RevisionId::from_raw(base.clone())).await?
            }
            None => BTreeMap::new(),
        };

        let delta = build_delta(&base_manifest, &current);
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND repository_id = $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(change_set.repository_id.as_str())
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO revision \
             (tenant_id, project_id, repository_id, revision_id, revision_ref, kind, \
              base_revision_id, manifest_hash, seq, readiness) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (tenant_id, project_id, revision_id) DO NOTHING",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(change_set.repository_id.as_str())
        .bind(revision.as_str())
        .bind(change_set.reference.to_string())
        .bind(revision_kind_str(&change_set.reference))
        .bind(base_revision_id.as_deref())
        .bind(full_manifest_hash.to_hex().to_string())
        .bind(seq)
        .bind(readiness_str(ReadinessLevel::Pending))
        .execute(&mut *tx)
        .await?;

        let mut new_manifest_rows = 0;
        for change in &delta {
            new_manifest_rows += sqlx::query(
                "INSERT INTO revision_manifest \
                 (tenant_id, project_id, revision_id, path, content_hash, artifact_id, change_kind) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 ON CONFLICT (tenant_id, project_id, revision_id, path) DO NOTHING",
            )
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(revision.as_str())
            .bind(change.path.as_str())
            .bind(change.content_hash.as_str())
            .bind(change.artifact_id.as_str())
            .bind(change.change_kind.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;

        Ok(IngestOutcome {
            revision: ResolvedRevision {
                reference: change_set.reference.clone(),
                revision_id: revision,
                readiness: ReadinessLevel::Pending,
            },
            created_revision: true,
            new_blob_rows,
            new_artifact_rows,
            new_manifest_rows,
            skipped,
        })
    }
}

async fn ensure_scope(pool: &PgPool, scope: &TenantScope) -> Result<()> {
    sqlx::query(
        "INSERT INTO tenant (tenant_id, name) VALUES ($1, $1) \
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO project (tenant_id, project_id, name) VALUES ($1, $2, $2) \
         ON CONFLICT (tenant_id, project_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .execute(pool)
    .await?;
    Ok(())
}

async fn upsert_repository(
    tx: &mut PgConnection,
    scope: &TenantScope,
    repository_id: &crate::ids::RepositoryId,
    kind: SourceKind,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO repository \
         (tenant_id, project_id, repository_id, name, source_kind) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (tenant_id, project_id, repository_id) DO NOTHING",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .bind(repository_id.as_str())
    .bind(repository_id.as_str())
    .bind(kind.as_str())
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn load_revision(
    tx: &mut PgConnection,
    scope: &TenantScope,
    revision: &RevisionId,
) -> Result<Option<ResolvedRevision>> {
    let row = sqlx::query(
        "SELECT revision_ref, readiness FROM revision \
         WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
    )
    .bind(scope.tenant_id.as_str())
    .bind(scope.project_id.as_str())
    .bind(revision.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let reference: String = row.try_get(0)?;
    let readiness: String = row.try_get(1)?;
    Ok(Some(ResolvedRevision {
        reference: reference.parse()?,
        revision_id: revision.clone(),
        readiness: parse_readiness(&readiness),
    }))
}

async fn load_full_manifest(
    tx: &mut PgConnection,
    scope: &TenantScope,
    from_revision: &RevisionId,
) -> Result<BTreeMap<String, ManifestEntry>> {
    let mut chain = Vec::new();
    let mut current = Some(from_revision.clone());
    while let Some(id) = current {
        let base: Option<String> = sqlx::query_scalar(
            "SELECT base_revision_id FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(id.as_str())
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        chain.push(id);
        current = base.map(RevisionId::from_raw);
    }
    chain.reverse();

    let mut manifest = BTreeMap::new();
    for revision in chain {
        let rows = sqlx::query(
            "SELECT path, content_hash, artifact_id, change_kind FROM revision_manifest \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_id = $3 ORDER BY path",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(revision.as_str())
        .fetch_all(&mut *tx)
        .await?;
        for row in rows {
            let path: String = row.try_get(0)?;
            let kind: String = row.try_get(3)?;
            if kind == ChangeKind::Removed.as_str() {
                manifest.remove(&path);
            } else {
                manifest.insert(
                    path,
                    ManifestEntry {
                        hash: row.try_get(1)?,
                        artifact_id: row.try_get(2)?,
                    },
                );
            }
        }
    }
    Ok(manifest)
}

fn build_delta(
    base: &BTreeMap<String, ManifestEntry>,
    current: &BTreeMap<String, ManifestEntry>,
) -> Vec<ManifestChange> {
    let mut delta = Vec::new();
    for (path, entry) in current {
        let change_kind = match base.get(path) {
            None => ChangeKind::Added,
            Some(previous) if previous.hash == entry.hash => continue,
            Some(_) => ChangeKind::Modified,
        };
        delta.push(ManifestChange {
            path: path.clone(),
            content_hash: entry.hash.clone(),
            artifact_id: entry.artifact_id.clone(),
            change_kind,
        });
    }
    for (path, entry) in base {
        if !current.contains_key(path) {
            delta.push(ManifestChange {
                path: path.clone(),
                content_hash: entry.hash.clone(),
                artifact_id: entry.artifact_id.clone(),
                change_kind: ChangeKind::Removed,
            });
        }
    }
    delta
}

fn artifact_kind_str(kind: cie_core::ArtifactKind) -> &'static str {
    use cie_core::ArtifactKind as K;
    match kind {
        K::SourceFile => "source_file",
        K::Document => "document",
        K::Configuration => "configuration",
        K::ExternalRecord => "external_record",
    }
}

fn revision_kind_str(reference: &RevisionRef) -> &'static str {
    match reference {
        RevisionRef::Workspace { .. } => "workspace",
        RevisionRef::Git { .. } => "git",
        RevisionRef::Deployment { .. } => "deployment",
    }
}

fn readiness_str(level: ReadinessLevel) -> &'static str {
    match level {
        ReadinessLevel::Pending => "pending",
        ReadinessLevel::SyntaxReady => "syntax_ready",
        ReadinessLevel::SemanticReady => "semantic_ready",
        ReadinessLevel::IndexReady => "index_ready",
    }
}

fn parse_readiness(value: &str) -> ReadinessLevel {
    match value {
        "syntax_ready" => ReadinessLevel::SyntaxReady,
        "semantic_ready" => ReadinessLevel::SemanticReady,
        "index_ready" => ReadinessLevel::IndexReady,
        _ => ReadinessLevel::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::SkipReason;

    fn entry(hash: &str) -> ManifestEntry {
        ManifestEntry {
            hash: hash.to_owned(),
            artifact_id: format!("artifact-{hash}"),
        }
    }

    #[test]
    fn delta_excludes_unchanged_entries() {
        let mut base = BTreeMap::new();
        base.insert("same.rs".to_owned(), entry("a"));
        base.insert("changed.rs".to_owned(), entry("b"));
        base.insert("gone.rs".to_owned(), entry("c"));
        let mut current = BTreeMap::new();
        current.insert("same.rs".to_owned(), entry("a"));
        current.insert("changed.rs".to_owned(), entry("d"));
        current.insert("new.rs".to_owned(), entry("e"));

        let delta = build_delta(&base, &current);
        assert_eq!(delta.len(), 3);
        assert!(
            delta
                .iter()
                .any(|d| d.path == "changed.rs" && d.change_kind == ChangeKind::Modified)
        );
        assert!(
            delta
                .iter()
                .any(|d| d.path == "new.rs" && d.change_kind == ChangeKind::Added)
        );
        assert!(
            delta
                .iter()
                .any(|d| d.path == "gone.rs" && d.change_kind == ChangeKind::Removed)
        );
    }

    #[test]
    fn noop_requires_every_created_counter_to_be_zero() {
        let mut outcome = IngestOutcome {
            revision: ResolvedRevision {
                reference: RevisionRef::Workspace { id: "w".into() },
                revision_id: RevisionId::from_hash(blake3::hash(b"r")),
                readiness: ReadinessLevel::Pending,
            },
            created_revision: false,
            new_blob_rows: 0,
            new_artifact_rows: 0,
            new_manifest_rows: 0,
            skipped: vec![("secret".into(), SkipReason::SecretPath)],
        };
        assert!(outcome.is_noop());
        outcome.new_manifest_rows = 1;
        assert!(!outcome.is_noop());
    }
}
