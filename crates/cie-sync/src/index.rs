//! Runs the stages of one revision, one after another.

use crate::facts::{CheckInput, NORMALISER_NUMBER, SET_FORMAT, check, signers};
use crate::input::{BuiltOnTexts, SyntaxInput, VectorInput};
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
fn require(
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

impl<S: SyncStore + RevisionStore> Indexer<'_, S> {
    pub async fn index(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<IndexReport, SyncError> {
        let listed = RevisionStore::files(self.store, scope, revision).await?;
        let listed = listed.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        // Read before everything else, because whoever changes them wants this run to know.
        let settings = self.store.settings(scope).await?;
        let syntax_input = StageInput::of(
            Stage::Syntax,
            &SyntaxInput {
                revision: revision.clone(),
            },
        );
        let permissions = &settings.permissions;
        require(permissions, Stage::Syntax, None)?;
        let permitted = |result: &StageResult, stage| {
            result.is_final && result.permissions == permissions.fingerprint(stage)
        };
        let present = self.store.result(scope, revision, Stage::Syntax).await?;
        let present = present
            .filter(|result| result.input == syntax_input && permitted(result, Stage::Syntax));
        let semantic = self.store.result(scope, revision, Stage::Semantic).await?;
        let semantic = semantic.filter(|result| permitted(result, Stage::Semantic));

        let mut files = Vec::with_capacity(listed.files().len());
        let mut ids = BTreeMap::new();
        for file in listed.files() {
            let bytes = self.store.content(scope, &file.content_hash).await?;
            let id = derive_artifact_id(&scope.project_id, &file.path, &file.content_hash);
            ids.insert(file.path.clone(), id);
            files.push((file.path.clone(), bytes));
        }
        // Asked here only if it can save all work. Else the syntax stage need not wait for it.
        let mut observed = None;
        if let (Some(syntax), Some(semantic)) = (&present, &semantic)
            && syntax.code == semantic.code
            && let Some(vectors) = self
                .present_vectors(scope, revision, syntax.texts.as_deref())
                .await?
        {
            let before = self
                .provider
                .observe(&project_files(&files), settings.forced_runs)?;
            if semantic.input == StageInput::of(Stage::Semantic, &before.input) {
                return Ok(IndexReport {
                    syntax: Outcome::Present,
                    vectors,
                    semantic: Outcome::Present,
                });
            }
            observed = Some(before);
        }

        let repository = self.store.repository_name(scope, revision).await?;
        let repository = repository.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        let mut limits = ParseLimits::default();
        if present.is_some() {
            // The final result shows that every file can be read to its end. Without the clock,
            // a busy computer cannot make this run see less than that result holds.
            limits.max_time_ms = u64::MAX;
        }
        let project = Project::with_limits(scope.clone(), revision.clone(), files, limits)
            .in_repository(&repository);
        let known: BTreeMap<EntityKey, Entity> = project
            .batch
            .entities
            .iter()
            .chain(&project.documents.entities)
            .map(|entity| (entity.key.clone(), entity.clone()))
            .collect();
        let chunks = project.chunks(true);
        let texts = chunks.iter().map(|chunk| {
            let text = &chunk.indexed_text;
            (content_hash(text.as_bytes()), text.clone())
        });
        let texts: BTreeMap<String, String> = texts.collect();
        let built_on_texts = BuiltOnTexts {
            texts: texts.keys().cloned().collect(),
        };
        let (code, all) = (
            project.built_on().fingerprint(),
            built_on_texts.fingerprint(),
        );
        let found = (Some(code.clone()), Some(all.clone()));
        let same = |result: &StageResult| (&result.code, &result.texts) == (&found.0, &found.1);
        let syntax = match present.filter(same) {
            Some(_) => Outcome::Present,
            None => {
                self.publish_syntax(
                    &project,
                    &chunks,
                    &ids,
                    syntax_input,
                    found.clone(),
                    &settings,
                )
                .await?;
                Outcome::Computed
            }
        };
        let vectors = match self.present_vectors(scope, revision, Some(&all)).await? {
            Some(vectors) => vectors,
            None => self.publish_vectors(&project, &texts, all).await?,
        };
        // Without a permission it is not even started.
        require(permissions, Stage::Semantic, Some(self.provider.name()))?;
        let before = match observed {
            Some(before) => before,
            None => self
                .provider
                .observe(&project.project_files(), settings.forced_runs)?,
        };
        let semantic_input = StageInput::of(Stage::Semantic, &before.input);
        let fits = |result: StageResult| result.input == semantic_input && result.code == found.0;
        if semantic.is_some_and(fits) {
            return Ok(IndexReport {
                syntax,
                vectors,
                semantic: Outcome::Present,
            });
        }
        // Entities can be missing after a parse that ran out of time, so its result fits no
        // other one.
        let taken = project.is_final()
            && self
                .store
                .take_over(scope, revision, Stage::Semantic, &semantic_input, &code)
                .await?;
        if taken {
            return Ok(IndexReport {
                syntax,
                vectors,
                semantic: Outcome::TakenOver,
            });
        }
        self.publish_semantic(&project, &ids, &known, &before, code, &settings)
            .await?;
        Ok(IndexReport {
            syntax,
            vectors,
            semantic: Outcome::Computed,
        })
    }

    /// `None` if there is a model whose vectors are not finished for these texts.
    async fn present_vectors(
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
    async fn publish_vectors(
        &self,
        project: &Project,
        texts: &BTreeMap<String, String>,
        all: String,
    ) -> Result<EmbeddingOutcome, SyncError> {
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
            texts: Some(all),
            is_final: project.is_final(),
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

    async fn publish_syntax(
        &self,
        project: &Project,
        chunks: &[Chunk],
        files: &BTreeMap<String, ArtifactId>,
        input: StageInput,
        (code, texts): (Option<String>, Option<String>),
        settings: &Settings,
    ) -> Result<(), SyncError> {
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
            chunks,
            known: &BTreeMap::new(),
            files,
            permissions: &settings.permissions,
            signers: &signers(Stage::Syntax, None),
        })?;
        let result = StageResult {
            input,
            code,
            texts,
            is_final: project.is_final(),
            permissions: settings.permissions.fingerprint(Stage::Syntax),
            coverage: StageCoverage {
                gaps: project.gaps.clone(),
                index: None,
            },
        };
        let publish =
            self.store
                .publish(&project.scope, &project.revision, &result, &facts, settings);
        Ok(publish.await?)
    }

    async fn publish_semantic(
        &self,
        project: &Project,
        files: &BTreeMap<String, ArtifactId>,
        known: &BTreeMap<EntityKey, Entity>,
        before: &Observation,
        code: String,
        settings: &Settings,
    ) -> Result<(), SyncError> {
        let input = &before.input;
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
            known,
            files,
            permissions: &settings.permissions,
            signers: &signers(Stage::Semantic, Some(&input.producer())),
        })?;
        let gaps = project.gaps.iter().filter(|gap| gap.is_in_code());
        let result = StageResult {
            input: StageInput::of(Stage::Semantic, input),
            is_final: project.is_final() && before.held_until(&after),
            permissions: settings.permissions.fingerprint(Stage::Semantic),
            code: Some(code),
            texts: None,
            coverage: StageCoverage {
                gaps: gaps.cloned().collect(),
                index: Some(project.coverage(&out.stats)),
            },
        };
        let publish =
            self.store
                .publish(&project.scope, &project.revision, &result, &facts, settings);
        Ok(publish.await?)
    }
}
