//! Runs the stages of one revision, one after another.

use crate::facts::{CheckInput, CheckedFacts, NORMALISER_NUMBER, SET_FORMAT, check, signers};
use crate::input::{BuiltOnTexts, SyntaxInput, VectorInput};
use crate::memory::Memory;
use crate::project::Project;
use crate::store::{Settings, StageCoverage, StageInput, StageResult, StoreError, SyncStore};
use cie_core::ids::derive_artifact_id;
use cie_core::{
    ArtifactId, CieError, Entity, EntityKey, Fingerprint, RevisionId, Stage, TenantScope,
};
use cie_evidence::Permissions;
use cie_indexing::{Chunk, EmbeddingProvider, SpaceStatus, embed_missing};
use cie_ingestion::{IngestionError, RevisionStore, content_hash};
use cie_parsing::ParseLimits;
use cie_semantic::{Observation, ProjectFile, RESOLVER, SemanticError, SemanticProvider, resolve};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("unknown revision {0}")]
    UnknownRevision(RevisionId),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Files(#[from] IngestionError),
    #[error("a fact was refused: {0}")]
    Facts(#[from] CieError),
    #[error("{producer} has no permission for the {} stage of this project", stage.as_str())]
    NotPermitted { producer: String, stage: Stage },
    #[error("{0} takes a name that is reserved for CIE's own components")]
    ReservedName(String),
    #[error(transparent)]
    Semantic(#[from] SemanticError),
}

/// How a stage came to its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The revision had a final result with this input.
    Present,
    /// Another revision had one.
    TakenOver,
    Computed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbeddingOutcome {
    NoModel,
    /// Every text has a vector; `embedded` of them are new. The model did not read
    /// `truncated` of all chunks to their end, so their ends are found only by words; see
    /// `SyncStore::truncated_chunks`.
    Complete {
        embedded: usize,
        truncated: usize,
    },
    /// The revision can still be searched by words and names. Indexing it again goes on
    /// where this stopped.
    Failed {
        embedded: usize,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexReport {
    pub syntax: Outcome,
    pub vectors: EmbeddingOutcome,
    pub semantic: Outcome,
}

/// Indexes revisions that a `RevisionStore` has accepted.
pub struct Indexer<'a, S> {
    pub store: &'a S,
    pub provider: &'a dyn SemanticProvider,
    /// Without one, search works on words and names alone.
    pub embedder: Option<&'a dyn EmbeddingProvider>,
}

/// Every component of a stage needs a permission. If one has none, the stage does not run.
pub(crate) fn require(
    permissions: &Permissions,
    stage: Stage,
    indexer: Option<&str>,
) -> Result<(), SyncError> {
    if let Some(name) = indexer.filter(|name| name.starts_with("cie-")) {
        return Err(SyncError::ReservedName(name.to_owned()));
    }
    let own = signers(stage, None);
    // The resolver accepts facts, but states none.
    let own = own.iter().map(|own| own.name.as_str());
    let own = own.filter(|name| *name != RESOLVER);
    let mut all = own.chain(indexer);
    match all.find(|name| !permissions.allows(name, stage)) {
        None => Ok(()),
        Some(name) => Err(SyncError::NotPermitted {
            producer: name.to_owned(),
            stage,
        }),
    }
}

fn project_files(files: &[(String, Vec<u8>)]) -> Vec<ProjectFile<'_>> {
    files
        .iter()
        .map(|(path, bytes)| ProjectFile { path, bytes })
        .collect()
}

/// Raised numbers and changed limits make older results useless. Every part of CIE's code that
/// can change a result belongs to exactly one of them (ADR 0024, section 1).
pub fn numbers(stage: Stage) -> String {
    if stage == Stage::Vectors {
        return format!("vectors={}", cie_indexing::VECTOR_NUMBER);
    }
    let limits = ParseLimits::default();
    let mut parts = vec![
        ("graph", cie_graph::GRAPH_MODEL_VERSION.to_string()),
        ("parser", cie_parsing::PARSER_NUMBER.to_owned()),
        ("manifests", cie_parsing::MANIFEST_NUMBER.to_owned()),
        ("normaliser", NORMALISER_NUMBER.to_owned()),
        ("sets", SET_FORMAT.to_owned()),
    ];
    if stage == Stage::Syntax {
        parts.push(("documents", cie_documents::READER_NUMBER.to_owned()));
        parts.push(("chunker", cie_indexing::CHUNKER_VERSION.to_owned()));
        parts.push(("splitter", cie_indexing::SPLITTER_NUMBER.to_owned()));
    } else {
        parts.push(("resolver", cie_semantic::RESOLVER_NUMBER.to_owned()));
    }
    for (name, value) in [
        ("bytes", limits.max_bytes as u64),
        ("milliseconds", limits.max_time_ms),
        ("nodes", limits.max_nodes as u64),
        ("depth", limits.max_depth as u64),
    ] {
        parts.push((name, value.to_string()));
    }
    let parts: Vec<String> = parts.iter().map(|(n, v)| format!("{n}={v}")).collect();
    parts.join(" ")
}

/// What the syntax stage reads of a revision, and what the later stages need of it.
pub(crate) struct Prepared {
    pub project: Project,
    chunks: Vec<Chunk>,
    ids: BTreeMap<String, ArtifactId>,
    known: BTreeMap<EntityKey, Entity>,
    texts: BTreeMap<String, String>,
    /// Fingerprints of what the later stages are built on.
    pub code: String,
    pub all_texts: String,
}

impl Prepared {
    pub fn fits(&self, syntax: &StageResult) -> bool {
        let found = (Some(&self.code), Some(&self.all_texts));
        (syntax.code.as_ref(), syntax.texts.as_ref()) == found
    }
}

/// Path and content of every file of a revision.
pub(crate) type Files = Vec<(String, Vec<u8>)>;

pub(crate) fn syntax_input(revision: &RevisionId) -> StageInput {
    let input = SyntaxInput {
        revision: revision.clone(),
    };
    StageInput::of(Stage::Syntax, &input)
}

/// Whether a result was made with the present permissions, and another run would find the same.
pub(crate) fn is_settled(result: &StageResult, permissions: &Permissions, stage: Stage) -> bool {
    result.is_final && result.permissions == permissions.fingerprint(stage)
}

impl<S: SyncStore + RevisionStore> Indexer<'_, S> {
    pub async fn index(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<IndexReport, SyncError> {
        // Read before everything else, because whoever changes them wants this run to know.
        let settings = self.store.settings(scope).await?;
        let (files, ids) = self.files(scope, revision).await?;
        let permissions = &settings.permissions;
        require(permissions, Stage::Syntax, None)?;
        let present = self.settled_syntax(scope, revision, permissions).await?;
        let semantic = self.store.result(scope, revision, Stage::Semantic).await?;
        let semantic = semantic.filter(|one| is_settled(one, permissions, Stage::Semantic));
        // Asked here only if it can save all work. Else the syntax stage need not wait for it.
        let mut observed = None;
        if let (Some(syntax), Some(semantic)) = (&present, &semantic)
            && syntax.code == semantic.code
            && let Some(vectors) = self
                .present_vectors(scope, revision, syntax.texts.as_deref())
                .await?
        {
            let before = self.observe(&files, &settings)?;
            if semantic.input == StageInput::of(Stage::Semantic, &before.input) {
                return Ok(IndexReport {
                    syntax: Outcome::Present,
                    vectors,
                    semantic: Outcome::Present,
                });
            }
            observed = Some(before);
        }

        let memory = Memory::default();
        let prepared = self
            .prepare(scope, revision, (files, ids), present.is_some(), &memory)
            .await?;
        let syntax = match present.filter(|present| prepared.fits(present)) {
            Some(_) => Outcome::Present,
            None => {
                self.publish_syntax(&prepared, &settings).await?;
                Outcome::Computed
            }
        };
        let vectors = self
            .present_vectors(scope, revision, Some(&prepared.all_texts))
            .await?;
        let vectors = match vectors {
            Some(vectors) => vectors,
            None => self.publish_vectors(&prepared).await?,
        };
        // Without a permission it is not even started.
        self.require_semantic(permissions)?;
        let before = match observed {
            Some(before) => before,
            None => {
                let files = prepared.project.project_files();
                self.provider.observe(&files, settings.forced_runs)?
            }
        };
        let input = StageInput::of(Stage::Semantic, &before.input);
        let code = &prepared.code;
        let fits =
            |result: StageResult| result.input == input && result.code.as_ref() == Some(code);
        let is_final = prepared.project.is_final();
        let semantic = if semantic.is_some_and(fits) {
            Outcome::Present
        } else if is_final && self.take_over(scope, revision, &input, code).await? {
            Outcome::TakenOver
        } else {
            let facts = self.analyze(&prepared, &before, &settings)?;
            self.publish(&prepared.project, facts, &settings).await?;
            Outcome::Computed
        };
        Ok(IndexReport {
            syntax,
            vectors,
            semantic,
        })
    }

    pub(crate) fn require_semantic(&self, permissions: &Permissions) -> Result<(), SyncError> {
        require(permissions, Stage::Semantic, Some(self.provider.name()))
    }

    pub(crate) async fn files(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<(Files, BTreeMap<String, ArtifactId>), SyncError> {
        let listed = RevisionStore::files(self.store, scope, revision).await?;
        let listed = listed.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        let mut files = Vec::with_capacity(listed.files().len());
        let mut ids = BTreeMap::new();
        for file in listed.files() {
            let bytes = self.store.content(scope, &file.content_hash).await?;
            let id = derive_artifact_id(&scope.project_id, &file.path, &file.content_hash);
            ids.insert(file.path.clone(), id);
            files.push((file.path.clone(), bytes));
        }
        Ok((files, ids))
    }

    /// The syntax result, if no other run is needed.
    pub(crate) async fn settled_syntax(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        permissions: &Permissions,
    ) -> Result<Option<StageResult>, SyncError> {
        let result = self.store.result(scope, revision, Stage::Syntax).await?;
        let input = syntax_input(revision);
        Ok(result.filter(|one| one.input == input && is_settled(one, permissions, Stage::Syntax)))
    }

    /// `is_known` says that a final result shows that every file can be read to its end.
    pub(crate) async fn prepare(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        (files, ids): (Files, BTreeMap<String, ArtifactId>),
        is_known: bool,
        memory: &Memory,
    ) -> Result<Prepared, SyncError> {
        let repository = self.store.repository_name(scope, revision).await?;
        let repository = repository.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        let mut limits = ParseLimits::default();
        if is_known {
            // Without the clock, a busy computer cannot make this run see less than that result
            // holds.
            limits.max_time_ms = u64::MAX;
        }
        let (scope, revision) = (scope.clone(), revision.clone());
        let project = Project::with_memory(scope, revision, files, limits, memory);
        let project = project.in_repository(&repository);
        let entities = project.batch.entities.iter();
        let entities = entities.chain(&project.documents.entities);
        let known = entities.map(|entity| (entity.key.clone(), entity.clone()));
        let known = known.collect();
        let chunks = project.chunks(true);
        let texts = chunks.iter().map(|chunk| {
            let text = &chunk.indexed_text;
            (content_hash(text.as_bytes()), text.clone())
        });
        let texts: BTreeMap<String, String> = texts.collect();
        let built_on_texts = BuiltOnTexts {
            texts: texts.keys().cloned().collect(),
        };
        Ok(Prepared {
            code: project.built_on().fingerprint(),
            all_texts: built_on_texts.fingerprint(),
            project,
            chunks,
            ids,
            known,
            texts,
        })
    }

    pub(crate) fn observe(
        &self,
        files: &[(String, Vec<u8>)],
        settings: &Settings,
    ) -> Result<Observation, SyncError> {
        let files = project_files(files);
        Ok(self.provider.observe(&files, settings.forced_runs)?)
    }

    pub(crate) async fn take_over(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        input: &StageInput,
        code: &str,
    ) -> Result<bool, SyncError> {
        // Entities can be missing after a parse that ran out of time, so the result of such a
        // revision fits no other one.
        let taken = self
            .store
            .take_over(scope, revision, Stage::Semantic, input, code);
        Ok(taken.await?)
    }

    pub(crate) async fn publish(
        &self,
        project: &Project,
        (result, facts): (StageResult, CheckedFacts),
        settings: &Settings,
    ) -> Result<(), SyncError> {
        let (scope, revision) = (&project.scope, &project.revision);
        let publish = self
            .store
            .publish(scope, revision, &result, &facts, settings);
        Ok(publish.await?)
    }

    /// `None` if there is a model whose vectors are not finished for these texts.
    pub(crate) async fn present_vectors(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        texts: Option<&str>,
    ) -> Result<Option<EmbeddingOutcome>, SyncError> {
        let Some(embedder) = self.embedder else {
            return Ok(Some(EmbeddingOutcome::NoModel));
        };
        let space = embedder.space();
        let result = self.store.vector_result(scope, revision, &space).await?;
        let numbers = numbers(Stage::Vectors);
        let fits = |result: &StageResult| {
            result.is_final && result.input.numbers == numbers && result.texts.as_deref() == texts
        };
        if !result.as_ref().is_some_and(fits) {
            return Ok(None);
        }
        let truncated = self.store.truncated_chunks(scope, revision, &space).await?;
        Ok(Some(EmbeddingOutcome::Complete {
            embedded: 0,
            truncated: truncated.len(),
        }))
    }

    /// A failing model is reported, but takes nothing away.
    pub(crate) async fn publish_vectors(
        &self,
        prepared: &Prepared,
    ) -> Result<EmbeddingOutcome, SyncError> {
        let (project, texts) = (&prepared.project, &prepared.texts);
        let Some(embedder) = self.embedder else {
            return Ok(EmbeddingOutcome::NoModel);
        };
        let (scope, revision, space) = (&project.scope, &project.revision, embedder.space());
        let mut embedded = 0;
        if !self.accepts(scope, embedder).await? {
            let reason = format!("model {} is not enabled for this project", space.0);
            return Ok(EmbeddingOutcome::Failed { embedded, reason });
        }
        let done = embed_missing(self.store, embedder, scope, texts, &mut embedded).await;
        if let Err(error) = done {
            let reason = error.to_string();
            return Ok(EmbeddingOutcome::Failed { embedded, reason });
        }
        let input = VectorInput {
            texts: texts.keys().cloned().collect(),
            model: space.0.clone(),
        };
        let result = StageResult {
            input: StageInput::of(Stage::Vectors, &input),
            code: None,
            texts: Some(prepared.all_texts.clone()),
            is_final: project.is_final(),
            outdated: false,
            permissions: None,
            coverage: StageCoverage::default(),
        };
        self.store
            .publish_vectors(scope, revision, &space, &result)
            .await?;
        let truncated = self.store.truncated_chunks(scope, revision, &space).await?;
        Ok(EmbeddingOutcome::Complete {
            embedded,
            truncated: truncated.len(),
        })
    }

    /// Whether the project may be embedded with this model. A project without an active
    /// model takes this one, and so does one whose active model is the same, but with vectors
    /// that an older CIE prepared. Another model must have been enabled before.
    async fn accepts(
        &self,
        scope: &TenantScope,
        embedder: &dyn EmbeddingProvider,
    ) -> Result<bool, SyncError> {
        let models = self.store.models(scope).await?;
        let space = embedder.space();
        let older = |model: &SpaceStatus| {
            let same = model.model == embedder.model();
            same && model.dimension == embedder.dimension() && model.space != space
        };
        if models.iter().any(|model| model.active && !older(model)) {
            return Ok(models.iter().any(|model| model.space == space));
        }
        self.store.enable_model(scope, embedder).await?;
        self.store.activate_model(scope, &space).await?;
        Ok(true)
    }

    pub(crate) async fn publish_syntax(
        &self,
        prepared: &Prepared,
        settings: &Settings,
    ) -> Result<(), SyncError> {
        let project = &prepared.project;
        let mut batch = project.batch.clone();
        batch.entities.extend(project.documents.entities.clone());
        let documents = &project.documents;
        batch.relationships.extend(documents.relationships.clone());
        batch.evidence.extend(documents.evidence.clone());
        let facts = check(&CheckInput {
            scope: &project.scope,
            revision: &project.revision,
            stage: Stage::Syntax,
            batch: &batch,
            symbols: Vec::new(),
            chunks: &prepared.chunks,
            known: &BTreeMap::new(),
            files: &prepared.ids,
            permissions: &settings.permissions,
            signers: &signers(Stage::Syntax, None),
        })?;
        let result = StageResult {
            input: syntax_input(&project.revision),
            code: Some(prepared.code.clone()),
            texts: Some(prepared.all_texts.clone()),
            is_final: project.is_final(),
            outdated: false,
            permissions: settings.permissions.fingerprint(Stage::Syntax),
            coverage: StageCoverage {
                gaps: project.gaps.clone(),
                index: None,
            },
        };
        self.publish(project, (result, facts), settings).await
    }

    /// Runs the semantic stage. Stores nothing.
    pub(crate) fn analyze(
        &self,
        prepared: &Prepared,
        before: &Observation,
        settings: &Settings,
    ) -> Result<(StageResult, CheckedFacts), SyncError> {
        let (project, input) = (&prepared.project, &before.input);
        let indexes = self.provider.analyze(input)?;
        let after = self.provider.observe_again(before)?;
        let out = project.with_input(|parsed| resolve(parsed, &indexes, &input.producer()));
        let facts = check(&CheckInput {
            scope: &project.scope,
            revision: &project.revision,
            stage: Stage::Semantic,
            symbols: out.symbols.into_iter().collect(),
            chunks: &[],
            batch: &out.batch,
            known: &prepared.known,
            files: &prepared.ids,
            permissions: &settings.permissions,
            signers: &signers(Stage::Semantic, Some(&input.producer())),
        })?;
        let gaps = project.gaps.iter().filter(|gap| gap.is_in_code());
        let result = StageResult {
            input: StageInput::of(Stage::Semantic, input),
            is_final: project.is_final() && before.held_until(&after),
            outdated: !before.held_until(&after),
            permissions: settings.permissions.fingerprint(Stage::Semantic),
            code: Some(prepared.code.clone()),
            texts: None,
            coverage: StageCoverage {
                gaps: gaps.cloned().collect(),
                index: Some(project.coverage(&out.stats)),
            },
        };
        Ok((result, facts))
    }
}
