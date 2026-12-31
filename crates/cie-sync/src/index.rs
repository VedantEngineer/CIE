//! Runs the stages of one revision, one after another.

use crate::facts::{CheckInput, NORMALISER_NUMBER, SET_FORMAT, check};
use crate::project::Project;
use crate::store::{StageCoverage, StageInput, StageResult, StoreError, SyncStore};
use cie_core::ids::{derive_artifact_id, derive_id};
use cie_core::{
    ArtifactId, CieError, Entity, EntityKey, EntityKind, ExtractionBatch, RevisionId, Stage,
    TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_indexing::{Chunk, EmbeddingProvider, SpaceStatus, embed_missing};
use cie_ingestion::{IngestionError, RevisionStore, content_hash};
use cie_parsing::ParseLimits;
use cie_semantic::{SemanticError, SemanticProvider};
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
    pub trusted: &'a [ProducerRegistration],
}

fn hash(domain: &str, fields: &[(String, String)]) -> String {
    let fields: Vec<&str> = fields
        .iter()
        .flat_map(|(name, value)| [name.as_str(), value.as_str()])
        .collect();
    derive_id(domain, &fields).to_hex().to_string()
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

/// Entities from Rust and Cargo files, the only part of the syntax result that the semantic
/// stage reads.
fn code_part(entities: &BTreeMap<EntityKey, Entity>) -> String {
    let other = [EntityKind::DocSection, EntityKind::Repository];
    let code = entities.values();
    let code = code.filter(|entity| !other.contains(&entity.kind));
    let fields: Vec<(String, String)> = code
        .map(|entity| {
            let text = serde_json::to_string(entity).expect("entities have text keys only");
            (entity.key.as_str().to_owned(), text)
        })
        .collect();
    hash("cie:code", &fields)
}

/// The texts of all chunks, the part that the vectors are built on.
fn texts_part(texts: &BTreeMap<String, String>) -> String {
    let texts: Vec<(String, String)> = texts
        .keys()
        .map(|hash| (hash.clone(), String::new()))
        .collect();
    hash("cie:texts", &texts)
}

impl<S: SyncStore + RevisionStore> Indexer<'_, S> {
    pub async fn index(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
    ) -> Result<IndexReport, SyncError> {
        let listed = RevisionStore::files(self.store, scope, revision).await?;
        let listed = listed.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        // The revision names all its files with their content and labels.
        let syntax_input = StageInput {
            numbers: numbers(Stage::Syntax),
            hash: hash(
                "cie:input:syntax",
                &[("revision".into(), revision.as_str().to_owned())],
            ),
        };
        let present = self.store.result(scope, revision, Stage::Syntax).await?;
        let present = present.filter(|result| result.is_final && result.input == syntax_input);
        let semantic = self.store.result(scope, revision, Stage::Semantic).await?;

        let mut files = Vec::with_capacity(listed.files().len());
        let mut ids = BTreeMap::new();
        for file in listed.files() {
            let bytes = self.store.content(scope, &file.content_hash).await?;
            let id = derive_artifact_id(&scope.project_id, &file.path, &file.content_hash);
            ids.insert(file.path.clone(), id);
            files.push((file.path.clone(), bytes));
        }
        let semantic_input = StageInput {
            numbers: numbers(Stage::Semantic),
            hash: {
                let project: Vec<_> = files
                    .iter()
                    .map(|(path, bytes)| cie_semantic::ProjectFile { path, bytes })
                    .collect();
                hash("cie:input:semantic", &self.provider.inputs(&project)?)
            },
        };
        let semantic = semantic.filter(|result| result.is_final && result.input == semantic_input);
        if let (Some(syntax), Some(semantic)) = (&present, &semantic)
            && syntax.code == semantic.code
            && let Some(vectors) = self
                .present_vectors(scope, revision, syntax.texts.as_deref())
                .await?
        {
            return Ok(IndexReport {
                syntax: Outcome::Present,
                vectors,
                semantic: Outcome::Present,
            });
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
        let (code, all) = (code_part(&known), texts_part(&texts));
        let found = (Some(code.clone()), Some(all.clone()));
        let same = |result: &StageResult| (&result.code, &result.texts) == (&found.0, &found.1);
        let syntax = match present.filter(same) {
            Some(_) => Outcome::Present,
            None => {
                self.publish_syntax(&project, &chunks, &ids, syntax_input, found.clone())
                    .await?;
                Outcome::Computed
            }
        };
        let vectors = match self.present_vectors(scope, revision, Some(&all)).await? {
            Some(vectors) => vectors,
            None => self.publish_vectors(&project, &texts, all).await?,
        };
        if semantic.is_some_and(|result| result.code == found.0) {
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
        self.publish_semantic(&project, &ids, &known, semantic_input, code)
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
        let result = StageResult {
            input: StageInput {
                numbers: numbers(Stage::Vectors),
                hash: hash("cie:input:vectors", &[("space".into(), space.0.clone())]),
            },
            code: None,
            texts: Some(all),
            is_final: project.is_final(),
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
            trusted: self.trusted,
        })?;
        let result = StageResult {
            input,
            code,
            texts,
            is_final: project.is_final(),
            coverage: StageCoverage {
                partial_files: project.partial_files(),
                index: None,
            },
        };
        let publish = self
            .store
            .publish(&project.scope, &project.revision, &result, &facts);
        Ok(publish.await?)
    }

    async fn publish_semantic(
        &self,
        project: &Project,
        files: &BTreeMap<String, ArtifactId>,
        known: &BTreeMap<EntityKey, Entity>,
        input: StageInput,
        code: String,
    ) -> Result<(), SyncError> {
        let out =
            project.with_input(|input| self.provider.analyze(&project.project_files(), input))?;
        // What it depends on can have changed while it ran, such as a download.
        let after = hash(
            "cie:input:semantic",
            &self.provider.inputs(&project.project_files())?,
        );
        let symbols = out.batch.entities.iter().filter_map(|entity| {
            let symbol = entity.symbol.clone()?;
            Some((entity.key.clone(), symbol))
        });
        let facts = check(&CheckInput {
            scope: &project.scope,
            revision: &project.revision,
            stage: Stage::Semantic,
            symbols: symbols.collect(),
            chunks: &[],
            batch: &ExtractionBatch {
                entities: Vec::new(),
                relationships: out.batch.relationships.clone(),
                evidence: out.batch.evidence.clone(),
            },
            known,
            files,
            trusted: self.trusted,
        })?;
        let result = StageResult {
            is_final: project.is_final() && after == input.hash,
            input,
            code: Some(code),
            texts: None,
            coverage: StageCoverage {
                partial_files: project.partial_files(),
                index: Some(project.coverage(&out.stats)),
            },
        };
        let publish = self
            .store
            .publish(&project.scope, &project.revision, &result, &facts);
        Ok(publish.await?)
    }
}
