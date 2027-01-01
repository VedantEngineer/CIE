//! A project file for one test, and the ways to fill it.

use cie_core::ids::{derive_project_id, derive_tenant_id};
use cie_core::{
    Content, EntityKey, ExtractionBatch, IndexCoverage, Known, ProducerRef, RevisionId,
    RevisionRef, Sorted, Stage, TenantScope,
};
use cie_indexing::{
    Chunk, EmbeddingProvider, HashingEmbedding, RevisionChunk, VectorSearch, Words, embed_missing,
};
use cie_ingestion::ids::artifact_id;
use cie_ingestion::{
    IngestRules, LocalFilesystemConnector, RevisionStore, SourceConnector, SourceRef, accept_state,
};
use cie_semantic::input::needed_files;
use cie_semantic::process::ProcessLimits;
use cie_semantic::scip::Index;
use cie_semantic::{
    Computer, Observation, ProjectFile, SemanticError, SemanticInput, SemanticProvider, Tool,
};
use cie_sqlite_store::SqliteStore;
use cie_sync::{
    CheckInput, StageCoverage, StageInput, StageResult, SyncStore, check, numbers, signers,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Stands in for rust-analyzer. It proves nothing, so every call becomes a guess.
pub struct Guesses {
    pub runs: AtomicUsize,
    pub version: Mutex<String>,
    computer: Mutex<Known<String>>,
    /// When `computer` was last changed.
    changed: Mutex<Known<SystemTime>>,
    /// Happens while it runs.
    pub during: Mutex<Option<During>>,
}

pub type During = Box<dyn Fn(&Guesses) + Send>;

impl Default for Guesses {
    fn default() -> Self {
        Self {
            runs: AtomicUsize::new(0),
            version: Mutex::new("1".into()),
            computer: Mutex::new(Known::Absent),
            changed: Mutex::new(Known::Absent),
            during: Mutex::new(None),
        }
    }
}

impl Guesses {
    /// Changes something on the computer.
    pub fn set_computer(&self, value: Known<String>) {
        *self.computer.lock().unwrap() = value;
        let mut changed = self.changed.lock().unwrap();
        let time = changed.value().copied().unwrap_or(SystemTime::UNIX_EPOCH);
        *changed = Known::Value(time + Duration::from_secs(1));
    }

    /// Finds the computer as `other` does.
    pub fn like(&self, other: &Self) {
        *self.computer.lock().unwrap() = other.computer.lock().unwrap().clone();
    }

    fn look(&self, files: Sorted<String, Content>, forced_runs: u64) -> Observation {
        let input = SemanticInput {
            files,
            indexer: Tool {
                name: self.name().into(),
                version: self.version.lock().unwrap().clone(),
            },
            platforms: Vec::new(),
            limits: ProcessLimits::default(),
            computer: Computer {
                rust: self.computer.lock().unwrap().clone(),
                ..Computer::unused()
            },
            forced_runs,
        };
        let mark = ("computer".into(), self.changed.lock().unwrap().clone());
        let marks = Sorted::new([mark]).unwrap();
        Observation { input, marks }
    }
}

impl SemanticProvider for Guesses {
    /// It has the permissions of the tool that it stands for.
    fn name(&self) -> &str {
        "rust-analyzer"
    }

    fn observe(&self, project: &[ProjectFile], forced: u64) -> Result<Observation, SemanticError> {
        Ok(self.look(needed_files(project)?, forced))
    }

    fn observe_again(&self, before: &Observation) -> Result<Observation, SemanticError> {
        Ok(self.look(before.input.files.clone(), before.input.forced_runs))
    }

    fn analyze(&self, _: &SemanticInput) -> Result<Vec<Index>, SemanticError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let during = self.during.lock().unwrap().take();
        if let Some(during) = during {
            during(self);
        }
        Ok(Vec::new())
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

/// Accepts a folder as the files of a commit.
pub async fn accept_commit(
    store: &SqliteStore,
    s: &TenantScope,
    root: &Path,
    sha: &str,
) -> AnyResult<RevisionId> {
    let source = SourceRef::LocalFilesystem {
        name: "project".into(),
        root: root.to_path_buf(),
        workspace_id: "project".into(),
    };
    let mut state = LocalFilesystemConnector::default()
        .collect(s, &source)
        .await?;
    state.reference = RevisionRef::Git { sha: sha.into() };
    let accepted = accept_state(store, s, &state, &IngestRules::default(), true).await?;
    Ok(accepted.revision_id)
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
    pub indexer: Option<ProducerRef>,
    /// The syntax stage is finished already.
    pub only_semantic: bool,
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
    let built_on = SyncStore::result(store, s, revision, Stage::Syntax).await?;
    let built_on = built_on.filter(|_| facts.only_semantic);
    let code = built_on.map_or_else(|| Some(hash("code")), |result| result.code);
    let nothing = BTreeMap::new();
    let settings = SyncStore::settings(store, s).await?;
    for (stage, batch, known, chunks, symbols) in [
        (Stage::Syntax, &facts.syntax, &nothing, facts.chunks, vec![]),
        (Stage::Semantic, &semantic, &known, &[], symbols.collect()),
    ] {
        if facts.only_semantic && stage == Stage::Syntax {
            continue;
        }
        let checked = check(&CheckInput {
            scope: s,
            revision,
            stage,
            batch,
            symbols,
            chunks,
            known,
            files: &files,
            permissions: &settings.permissions,
            signers: &signers(stage, facts.indexer.as_ref()),
        })?;
        let is_syntax = stage == Stage::Syntax;
        let result = StageResult {
            input: StageInput {
                numbers: numbers(stage),
                hash: hash("made by a test"),
            },
            code: code.clone(),
            texts: is_syntax.then(|| hash("texts")),
            is_final: false,
            outdated: false,
            permissions: settings.permissions.fingerprint(stage),
            coverage: StageCoverage {
                gaps: Vec::new(),
                index: (!is_syntax).then(|| facts.coverage.clone()),
            },
        };
        SyncStore::publish(store, s, revision, &result, &checked, &settings).await?;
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
        outdated: false,
        permissions: None,
        coverage: StageCoverage::default(),
    };
    SyncStore::publish_vectors(store, s, revision, &space, &result).await?;
    Ok(store.truncated_chunks(s, revision, &space).await?.len())
}

/// Everything that a revision holds.
#[derive(Debug, PartialEq)]
pub struct Everything {
    pub facts: ExtractionBatch,
    pub chunks: Vec<RevisionChunk>,
    pub words: BTreeMap<String, Words>,
    pub vectors: BTreeMap<String, Vec<f32>>,
    pub coverage: Vec<StageCoverage>,
}

impl Everything {
    pub async fn of(store: &SqliteStore, s: &TenantScope, revision: &RevisionId) -> Self {
        let snapshot = store.snapshot(s, revision).await.unwrap();
        let mut snapshot = snapshot.unwrap();
        let chunks = snapshot.chunks().await.unwrap();
        let texts: Vec<&str> = chunks.iter().map(|chunk| chunk.text.as_str()).collect();
        let vectors = snapshot.vectors(&HashingEmbedding.space()).await.unwrap();
        assert!(texts.iter().all(|text| vectors.contains_key(*text)));
        Self {
            facts: snapshot.facts().await.unwrap(),
            words: snapshot.words(&texts).await.unwrap(),
            coverage: [&snapshot.syntax_result]
                .into_iter()
                .chain(&snapshot.semantic_result)
                .map(|result| result.coverage.clone())
                .collect(),
            chunks,
            vectors,
        }
    }
}
