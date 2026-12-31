//! Complete states of a project (ADR 0021): what a revision consists of, how it is named, and
//! the store that accepts it. Replaces the differences of `store.rs` once PostgreSQL is gone.

use crate::connector::{ChangeSet, SkippedFile, SourceKind};
use crate::error::{IngestionError, Result};
use crate::ids::{RepositoryId, content_hash, derive_hash};
use crate::rules::{IngestRules, SkipReason};
use async_trait::async_trait;
use cie_core::{ArtifactKind, RevisionId, RevisionRef, TenantScope};
use std::collections::BTreeMap;

/// Contents stored in one transaction, so that other writers never wait long.
const BYTES_PER_WRITE: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub content_hash: String,
    pub kind: ArtifactKind,
    pub generated: bool,
    pub vendored: bool,
}

/// All files of one state, and those left out although they belong to the project. Both are
/// sorted by path, and no path occurs twice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevisionFiles {
    files: Vec<FileEntry>,
    skipped: Vec<SkippedFile>,
}

impl RevisionFiles {
    pub fn new(mut files: Vec<FileEntry>, mut skipped: Vec<SkippedFile>) -> Result<Self> {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        skipped.sort_by(|a, b| a.path.cmp(&b.path));
        let mut paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        paths.extend(skipped.iter().map(|file| file.path.as_str()));
        paths.sort_unstable();
        if let Some(pair) = paths.windows(2).find(|pair| pair[0] == pair[1]) {
            let message = format!("the path {} occurs twice", pair[0]);
            return Err(IngestionError::invalid_source(message));
        }
        Ok(Self { files, skipped })
    }

    pub fn files(&self) -> &[FileEntry] {
        &self.files
    }

    pub fn skipped(&self) -> &[SkippedFile] {
        &self.skipped
    }

    /// Depends on the repository and this state only, so the same state is one revision
    /// wherever it was found.
    pub fn revision_id(&self, repository: &RepositoryId) -> RevisionId {
        let count = self.files.len().to_string();
        let mut fields = vec![repository.as_str(), count.as_str()];
        for file in &self.files {
            fields.extend([file.path.as_str(), file.content_hash.as_str()]);
            fields.push(kind_name(&file.kind));
            fields.extend([file.generated, file.vendored].map(bool_name));
        }
        for file in &self.skipped {
            fields.extend([file.path.as_str(), file.reason.as_str()]);
        }
        RevisionId::from_hash(derive_hash("cie:revision:state", &fields))
    }
}

fn bool_name(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn kind_name(kind: &ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::SourceFile => "source_file",
        ArtifactKind::Document => "document",
        ArtifactKind::Configuration => "configuration",
        ArtifactKind::ExternalRecord => "external_record",
    }
}

/// A complete state, and the reference that is to stand for it from now on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    pub repository_id: RepositoryId,
    pub repository_name: String,
    pub source_kind: SourceKind,
    pub reference: RevisionRef,
    pub saved: bool,
    /// `IngestRules::fingerprint` of the rules the files were read with.
    pub rules: String,
    pub files: RevisionFiles,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub revision_id: RevisionId,
    /// False when this state was already stored.
    pub created: bool,
    /// False when the reference stood for it already.
    pub moved: bool,
}

/// What a reference stood for, one entry of its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceMove {
    pub number: u64,
    pub revision_id: RevisionId,
    pub saved: bool,
    pub rules: String,
}

#[async_trait]
pub trait RevisionStore: Send + Sync {
    /// Stores contents that no revision names yet, all or none of them.
    async fn store_contents(&self, scope: &TenantScope, contents: &[&[u8]]) -> Result<()>;

    /// Stores the state and moves the reference, in one step. `contents` maps hashes to bytes
    /// and is used for contents that are not stored.
    async fn accept(
        &self,
        scope: &TenantScope,
        request: &Acceptance,
        contents: &BTreeMap<&str, &[u8]>,
    ) -> Result<Accepted>;

    /// All moves of a reference, oldest first.
    async fn moves(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> Result<Vec<ReferenceMove>>;

    /// `None` when the revision is unknown.
    async fn files(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<RevisionFiles>>;

    /// The name of the repository of a revision. `None` when the revision is unknown.
    async fn repository_name(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<Option<String>>;

    /// A missing content, or one that does not have its hash, is an error.
    async fn content(&self, scope: &TenantScope, content_hash: &str) -> Result<Vec<u8>>;
}

/// Applies the rules to a complete state that a connector has read, and stores it.
pub async fn accept_state(
    store: &dyn RevisionStore,
    scope: &TenantScope,
    state: &ChangeSet,
    rules: &IngestRules,
    saved: bool,
) -> Result<Accepted> {
    let mut contents: BTreeMap<String, &[u8]> = BTreeMap::new();
    let mut files = Vec::new();
    // Ignored files, such as build output, do not belong to the project. With them, every
    // build would give another revision.
    let kept = |file: &&SkippedFile| file.reason != SkipReason::IgnoredPath;
    let mut skipped: Vec<SkippedFile> = state.skipped.iter().filter(kept).cloned().collect();
    for file in &state.files {
        let decision = rules.decide_path(&file.path);
        let too_large = file.bytes.len() as u64 > rules.max_file_bytes;
        let reason = decision.skip.or(too_large.then_some(SkipReason::TooLarge));
        match reason {
            Some(SkipReason::IgnoredPath) => {}
            Some(reason) => skipped.push(SkippedFile {
                path: file.path.clone(),
                reason,
            }),
            None => {
                let hash = content_hash(&file.bytes);
                contents.insert(hash.clone(), &file.bytes);
                files.push(FileEntry {
                    path: file.path.clone(),
                    content_hash: hash,
                    kind: file.kind.clone(),
                    generated: file.generated || decision.generated,
                    vendored: file.vendored || decision.vendored,
                });
            }
        }
    }
    let request = Acceptance {
        repository_id: state.repository_id.clone(),
        repository_name: state.repository_name.clone(),
        source_kind: state.source_kind,
        reference: state.reference.clone(),
        saved,
        rules: rules.fingerprint(),
        files: RevisionFiles::new(files, skipped)?,
    };
    let mut batch: Vec<&[u8]> = Vec::new();
    let mut size = 0;
    for bytes in contents.values() {
        if size + bytes.len() > BYTES_PER_WRITE && !batch.is_empty() {
            store.store_contents(scope, &batch).await?;
            batch.clear();
            size = 0;
        }
        batch.push(bytes);
        size += bytes.len();
    }
    store.store_contents(scope, &batch).await?;
    let contents = contents.iter().map(|(h, b)| (h.as_str(), *b)).collect();
    store.accept(scope, &request, &contents).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{ProjectId, TenantId};

    fn repository() -> RepositoryId {
        let hash = |name: &str| blake3::hash(name.as_bytes());
        let scope = TenantScope::new(
            TenantId::from_hash(hash("t")),
            ProjectId::from_hash(hash("p")),
        );
        RepositoryId::new(&scope, "r").unwrap()
    }

    fn file(path: &str, text: &str) -> FileEntry {
        FileEntry {
            path: path.into(),
            content_hash: content_hash(text.as_bytes()),
            kind: ArtifactKind::SourceFile,
            generated: false,
            vendored: false,
        }
    }

    fn skip(path: &str, reason: SkipReason) -> SkippedFile {
        SkippedFile {
            path: path.into(),
            reason,
        }
    }

    fn id(files: Vec<FileEntry>, skipped: Vec<SkippedFile>) -> RevisionId {
        let files = RevisionFiles::new(files, skipped).unwrap();
        files.revision_id(&repository())
    }

    #[test]
    fn the_identifier_covers_everything_a_state_consists_of() {
        let base = id(vec![file("a", "1"), file("b", "2")], vec![]);
        assert_eq!(base, id(vec![file("b", "2"), file("a", "1")], vec![]));
        let labelled = |change: fn(&mut FileEntry)| {
            let mut other = file("a", "1");
            change(&mut other);
            id(vec![other, file("b", "2")], vec![])
        };
        let mut all = vec![
            base,
            id(vec![file("a", "1")], vec![]),
            id(vec![file("a", "3"), file("b", "2")], vec![]),
            id(vec![file("c", "1"), file("b", "2")], vec![]),
            labelled(|file| file.kind = ArtifactKind::Document),
            labelled(|file| file.generated = true),
            labelled(|file| file.vendored = true),
        ];
        for reason in [SkipReason::SecretPath, SkipReason::TooLarge] {
            let files = vec![file("a", "1"), file("b", "2")];
            all.push(id(files, vec![skip("c", reason)]));
        }
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn a_path_cannot_occur_twice() {
        assert!(RevisionFiles::new(vec![file("a", "1"), file("a", "2")], vec![]).is_err());
        let skipped = vec![skip("a", SkipReason::TooLarge)];
        assert!(RevisionFiles::new(vec![file("a", "1")], skipped).is_err());
    }
}
