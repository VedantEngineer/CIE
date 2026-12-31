//! A project file for one test, and the ways to fill it.

use cie_core::ids::{derive_project_id, derive_tenant_id};
use cie_core::{
    EntityKey, ExtractionBatch, IndexCoverage, ProducerRef, RevisionId, RevisionRef, Stage,
    TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_indexing::{Chunk, EmbeddingProvider, embed_missing};
use cie_ingestion::ids::artifact_id;
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, RevisionStore, SourceConnector, SourceRef, accept_state,
};
use cie_semantic::{
    ProjectFile, SemanticError, SemanticInput, SemanticOutput, SemanticProvider, resolve,
};
use cie_sqlite_store::SqliteStore;
use cie_sync::{CheckInput, StageCoverage, StageInput, StageResult, SyncStore, check, numbers};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Stands in for rust-analyzer. It proves nothing, so every call becomes a guess.
#[derive(Default)]
pub struct Guesses {
    pub runs: AtomicUsize,
    /// Something on the computer, such as a downloaded package.
    pub computer: Mutex<String>,
}

impl SemanticProvider for Guesses {
    fn id(&self) -> ProducerRef {
        ProducerRef::new("stand-in", "1")
    }

    fn inputs(&self, project: &[ProjectFile]) -> Result<Vec<(String, String)>, SemanticError> {
        let code = |path: &str| path.ends_with(".rs") || path.ends_with("Cargo.toml");
        let files = project.iter().filter(|file| code(file.path));
        let hash = |file: &ProjectFile| blake3::hash(file.bytes).to_hex().to_string();
        let mut out: Vec<_> = files.map(|f| (f.path.to_owned(), hash(f))).collect();
        out.push(("computer".into(), self.computer.lock().unwrap().clone()));
        Ok(out)
    }

    fn analyze(
        &self,
        _: &[ProjectFile],
        input: &SemanticInput,
    ) -> Result<SemanticOutput, SemanticError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        Ok(resolve(input, &[], &self.id()))
    }
}

pub fn scope(name: &str) -> TenantScope {
    let tenant = derive_tenant_id(&format!("{name}-tenant"));
    let project = derive_project_id(&tenant, &format!("{name}-project"));
    TenantScope::new(tenant, project)
}

pub fn workspace() -> RevisionRef {
    RevisionRef::Workspace {
        id: "project".into(),
    }
}

pub fn write(root: &Path, files: &[(&str, &str)]) -> std::io::Result<()> {
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(root))?;
        std::fs::write(path, text)?;
    }
    Ok(())
}

/// Accepts a folder as the state of the workspace. Returns the revision and its files.
pub async fn accept(
    store: &SqliteStore,
    s: &TenantScope,
    root: &Path,
) -> AnyResult<(RevisionId, Vec<(String, Vec<u8>)>)> {
    let source = SourceRef::LocalFilesystem {
        name: "project".into(),
        root: root.to_path_buf(),
        workspace_id: "project".into(),
    };
    let connector = LocalFilesystemConnector::default();
    let state = connector.collect(s, &source).await?;
    let accepted = accept_state(store, s, &state, &IngestRules::default(), true).await?;
    let files = state.files.into_iter().map(|f| (f.path, f.bytes));
    Ok((accepted.revision_id, files.collect()))
}

fn hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// Facts that a test made up, or changed.
#[derive(Default)]
pub struct Facts<'a> {
    /// Entities, and relationships that the syntax stage finds.
    pub syntax: ExtractionBatch,
    pub chunks: &'a [Chunk],
    /// Relationships that the semantic stage finds. Symbols are taken from its entities.
    pub semantic: ExtractionBatch,
    pub coverage: IndexCoverage,
    pub trusted: Vec<ProducerRegistration>,
}

/// Checks and publishes facts as the stages do.
pub async fn publish(
    store: &SqliteStore,
    s: &TenantScope,
    revision: &RevisionId,
    facts: Facts<'_>,
) -> AnyResult<()> {
    let listed = RevisionStore::files(store, s, revision).await?;
    let listed = listed.ok_or("unknown revision")?;
    let files = listed.files().iter().map(|file| {
        let id = artifact_id(&s.project_id, &file.path, &file.content_hash);
        (file.path.clone(), id)
    });
    let files: BTreeMap<_, _> = files.collect();
    let entities = facts.syntax.entities.iter();
    let known: BTreeMap<EntityKey, _> = entities.map(|e| (e.key.clone(), e.clone())).collect();
    let symbols = facts.semantic.entities.iter().filter_map(|entity| {
        let symbol = entity.symbol.clone()?;
        Some((entity.key.clone(), symbol))
    });
    let semantic = ExtractionBatch {
        entities: Vec::new(),
        ..facts.semantic.clone()
    };
    let nothing = BTreeMap::new();
    for (stage, batch, known, chunks, symbols) in [
        (Stage::Syntax, &facts.syntax, &nothing, facts.chunks, vec![]),
        (Stage::Semantic, &semantic, &known, &[], symbols.collect()),
    ] {
        let checked = check(&CheckInput {
            scope: s,
            revision,
            stage,
            batch,
            symbols,
            chunks,
            known,
            files: &files,
            trusted: &facts.trusted,
        })?;
        let is_syntax = stage == Stage::Syntax;
        let result = StageResult {
            input: StageInput {
                numbers: numbers(stage),
                hash: hash("made by a test"),
            },
            code: Some(hash("code")),
            texts: is_syntax.then(|| hash("texts")),
            is_final: false,
            coverage: StageCoverage {
                partial_files: Vec::new(),
                index: (!is_syntax).then(|| facts.coverage.clone()),
            },
        };
        SyncStore::publish(store, s, revision, &result, &checked).await?;
    }
    Ok(())
}

/// Embeds the chunks of facts that `publish` has stored. Returns how many were cut off.
pub async fn publish_vectors(
    store: &SqliteStore,
    s: &TenantScope,
    revision: &RevisionId,
    chunks: &[Chunk],
    embedder: &dyn EmbeddingProvider,
) -> AnyResult<usize> {
    let space = embedder.space();
    store.enable_model(s, embedder).await?;
    store.activate_model(s, &space).await?;
    let texts = chunks.iter().map(|chunk| &chunk.indexed_text);
    let texts: BTreeMap<_, _> = texts.map(|text| (hash(text), text.clone())).collect();
    embed_missing(store, embedder, s, &texts, &mut 0).await?;
    let result = StageResult {
        input: StageInput {
            numbers: numbers(Stage::Vectors),
            hash: hash("made by a test"),
        },
        code: None,
        texts: Some(hash("texts")),
        is_final: false,
        coverage: StageCoverage::default(),
    };
    SyncStore::publish_vectors(store, s, revision, &space, &result).await?;
    Ok(store.truncated_chunks(s, revision, &space).await?.len())
}
