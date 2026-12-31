//! Complete states of a project (ADR 0021): what a revision consists of, how it is named, and
//! the store that accepts it.

use crate::connector::{ChangeSet, SkippedFile, SourceConnector, SourceKind, SourceRef};
use crate::error::{IngestionError, Result};
use crate::ids::{RepositoryId, content_hash, derive_hash, normalize_relative_path};
use crate::rules::{IngestRules, SkipReason};
use async_trait::async_trait;
use cie_core::{ArtifactKind, RevisionId, RevisionKind, RevisionRef, TenantScope};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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

/// What a reference must stand for, so that a new state may take its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follows {
    /// Whatever it is. For states that depend on no earlier one, such as a commit.
    Anything,
    /// All files were read, and this was the revision when the reading began.
    Reading(Option<RevisionId>),
    /// Some files changed since this revision, and all others are taken from it.
    Changes(RevisionId),
}

/// A complete state, and the reference that is to stand for it from now on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    pub repository_id: RepositoryId,
    pub repository_name: String,
    pub source_kind: SourceKind,
    pub reference: RevisionRef,
    pub follows: Follows,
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
    /// Whether the workspace was opened here.
    pub is_base: bool,
    pub rules: String,
}

#[async_trait]
pub trait RevisionStore: Send + Sync {
    /// Stores contents that no revision names yet, all or none of them.
    async fn store_contents(&self, scope: &TenantScope, contents: &[&[u8]]) -> Result<()>;

    /// Stores the state and moves the reference, in one step. `contents` maps hashes to bytes
    /// and is used for contents that are not stored. A state that is already the present one is
    /// accepted whatever it follows, so that a caller can send it again after a lost reply.
    async fn accept(
        &self,
        scope: &TenantScope,
        request: &Acceptance,
        contents: &BTreeMap<&str, &[u8]>,
    ) -> Result<Accepted>;

    /// Lets a workspace stand where `base` stands, which counts as saved.
    async fn open_workspace(
        &self,
        scope: &TenantScope,
        workspace: &RevisionRef,
        base: &RevisionRef,
    ) -> Result<Accepted>;

    /// Forgets the workspace. False if it was not open.
    async fn close_workspace(&self, scope: &TenantScope, workspace: &RevisionRef) -> Result<bool>;

    /// The newest move of a reference. `None` if nothing is known of it.
    async fn current(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> Result<Option<ReferenceMove>>;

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

/// What some files of a workspace hold now, as an editor sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceChange {
    pub workspace: RevisionRef,
    /// The revision that the sender saw last. All other files are taken from it.
    pub follows: RevisionId,
    /// Of the state as a whole, not of single files.
    pub saved: bool,
    /// Path and whole content.
    pub changed: Vec<(String, Vec<u8>)>,
    pub removed: Vec<String>,
}

/// A file list in the making, after the rules, with the contents it names.
#[derive(Default)]
struct State<'a> {
    files: BTreeMap<String, FileEntry>,
    skipped: BTreeMap<String, SkipReason>,
    contents: BTreeMap<String, &'a [u8]>,
}

impl<'a> State<'a> {
    fn forget(&mut self, path: &str) {
        self.files.remove(path);
        self.skipped.remove(path);
    }

    fn skip(&mut self, path: &str, reason: SkipReason) {
        // Ignored files, such as build output, do not belong to the project. With them, every
        // build would give another revision.
        if reason != SkipReason::IgnoredPath {
            self.skipped.insert(path.to_owned(), reason);
        }
    }

    /// Adds a file, or notes why the rules leave it out.
    fn add(&mut self, rules: &IngestRules, path: &str, bytes: &'a [u8]) -> Option<&mut FileEntry> {
        let decision = rules.decide_path(path);
        let too_large = bytes.len() as u64 > rules.max_file_bytes;
        if let Some(reason) = decision.skip.or(too_large.then_some(SkipReason::TooLarge)) {
            self.skip(path, reason);
            return None;
        }
        let hash = content_hash(bytes);
        self.contents.insert(hash.clone(), bytes);
        let file = FileEntry {
            path: path.to_owned(),
            content_hash: hash,
            kind: decision.kind,
            generated: decision.generated,
            vendored: decision.vendored,
        };
        Some(
            self.files
                .entry(path.to_owned())
                .insert_entry(file)
                .into_mut(),
        )
    }

    fn list(self) -> Result<(RevisionFiles, BTreeMap<String, &'a [u8]>)> {
        let skipped = self.skipped.into_iter();
        let skipped = skipped.map(|(path, reason)| SkippedFile { path, reason });
        let files = RevisionFiles::new(self.files.into_values().collect(), skipped.collect())?;
        Ok((files, self.contents))
    }
}

async fn store_state(
    store: &dyn RevisionStore,
    scope: &TenantScope,
    request: &Acceptance,
    contents: &BTreeMap<String, &[u8]>,
) -> Result<Accepted> {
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
    store.accept(scope, request, &contents).await
}

async fn accept_read(
    store: &dyn RevisionStore,
    scope: &TenantScope,
    read: &ChangeSet,
    rules: &IngestRules,
    saved: bool,
    follows: Follows,
) -> Result<Accepted> {
    let mut state = State::default();
    for file in &read.skipped {
        state.skip(&file.path, file.reason);
    }
    for file in &read.files {
        if let Some(entry) = state.add(rules, &file.path, &file.bytes) {
            entry.kind = file.kind.clone();
            entry.generated |= file.generated;
            entry.vendored |= file.vendored;
        }
    }
    let (files, contents) = state.list()?;
    let request = Acceptance {
        repository_id: read.repository_id.clone(),
        repository_name: read.repository_name.clone(),
        source_kind: read.source_kind,
        reference: read.reference.clone(),
        follows,
        saved,
        rules: rules.fingerprint(),
        files,
    };
    store_state(store, scope, &request, &contents).await
}

/// Applies the rules to a complete state that a connector has read, and stores it, whatever
/// the reference stood for before.
pub async fn accept_state(
    store: &dyn RevisionStore,
    scope: &TenantScope,
    state: &ChangeSet,
    rules: &IngestRules,
    saved: bool,
) -> Result<Accepted> {
    accept_read(store, scope, state, rules, saved, Follows::Anything).await
}

/// Reads the whole folder of a workspace, which counts as saved. Refused with
/// `IngestionError::MovedOn` if the workspace gets another change meanwhile; then the folder
/// is to be read again. `connector` must use the same rules.
pub async fn read_folder(
    store: &dyn RevisionStore,
    connector: &dyn SourceConnector,
    scope: &TenantScope,
    source: &SourceRef,
    workspace: &RevisionRef,
    rules: &IngestRules,
) -> Result<Accepted> {
    let before = store.current(scope, workspace).await?;
    let read = connector.collect(scope, source).await?;
    if read.reference != *workspace {
        let message = format!(
            "the folder belongs to {} and not {workspace}",
            read.reference
        );
        return Err(IngestionError::invalid_source(message));
    }
    let follows = Follows::Reading(before.map(|before| before.revision_id));
    accept_read(store, scope, &read, rules, true, follows).await
}

/// Applies a change set of an editor to the revision it follows (ADR 0021, section 7).
pub async fn accept_change(
    store: &dyn RevisionStore,
    scope: &TenantScope,
    change: &WorkspaceChange,
    rules: &IngestRules,
) -> Result<Accepted> {
    if change.workspace.kind() != RevisionKind::Workspace {
        return Err(IngestionError::invalid_source(
            "only a workspace can change",
        ));
    }
    let followed = store.files(scope, &change.follows).await?;
    let name = store.repository_name(scope, &change.follows).await?;
    let (Some(followed), Some(name)) = (followed, name) else {
        let current = store.current(scope, &change.workspace).await?;
        let current = current.map(|current| current.revision_id);
        return Err(IngestionError::MovedOn { current });
    };
    let mut state = State::default();
    for file in followed.files {
        state.files.insert(file.path.clone(), file);
    }
    for file in followed.skipped {
        state.skipped.insert(file.path, file.reason);
    }
    let mut named = BTreeSet::new();
    let changed = change.changed.iter().map(|(path, _)| path);
    for path in changed.chain(&change.removed) {
        if normalize_relative_path(Path::new(path))? != *path || path.contains('\\') {
            let message = format!("{path} is not written as CIE writes paths");
            return Err(IngestionError::invalid_source(message));
        }
        if !named.insert(path) {
            let message = format!("the path {path} occurs twice");
            return Err(IngestionError::invalid_source(message));
        }
        // Whatever happens to the file, its old content does not stay.
        state.forget(path);
    }
    for (path, bytes) in &change.changed {
        state.add(rules, path, bytes);
    }
    let (files, contents) = state.list()?;
    let request = Acceptance {
        repository_id: RepositoryId::new(scope, &name)?,
        repository_name: name,
        source_kind: SourceKind::LocalFilesystem,
        reference: change.workspace.clone(),
        follows: Follows::Changes(change.follows.clone()),
        saved: change.saved,
        rules: rules.fingerprint(),
        files,
    };
    store_state(store, scope, &request, &contents).await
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
