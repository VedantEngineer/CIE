//! Runs the stages of one revision, one after another.

use crate::facts::{CheckInput, check};
use crate::project::Project;
use crate::store::{StageCoverage, StageInput, StageResult, StoreError, SyncStore};
use cie_core::ids::{derive_artifact_id, derive_id};
use cie_core::{
    ArtifactId, CieError, Entity, EntityKey, EntityKind, ExtractionBatch, RevisionId, Stage,
    TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_ingestion::{IngestionError, RevisionStore};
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
    /// The revision had a result with this input.
    Present,
    /// Another revision had one.
    TakenOver,
    Computed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexReport {
    pub syntax: Outcome,
    pub semantic: Outcome,
}

/// Indexes revisions that a `RevisionStore` has accepted.
pub struct Indexer<'a, S> {
    pub store: &'a S,
    pub provider: &'a dyn SemanticProvider,
    pub trusted: &'a [ProducerRegistration],
}

fn hash(domain: &str, fields: &[(String, String)]) -> String {
    let fields: Vec<&str> = fields
        .iter()
        .flat_map(|(name, value)| [name.as_str(), value.as_str()])
        .collect();
    derive_id(domain, &fields).to_hex().to_string()
}

/// Raised numbers and changed limits make older results useless.
pub fn numbers(stage: Stage) -> String {
    let limits = ParseLimits::default();
    let mut parts = vec![
        ("graph", cie_graph::GRAPH_MODEL_VERSION.to_string()),
        ("parser", cie_parsing::PARSER_NUMBER.to_owned()),
        ("manifests", cie_parsing::MANIFEST_NUMBER.to_owned()),
    ];
    match stage {
        Stage::Syntax => parts.push(("documents", cie_documents::READER_NUMBER.to_owned())),
        Stage::Semantic => parts.push(("resolver", cie_semantic::RESOLVER_NUMBER.to_owned())),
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
        let present = present.filter(|result| result.input == syntax_input);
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
        let semantic = semantic.filter(|result| result.input == semantic_input);
        let codes = [&present, &semantic].map(|r| r.as_ref().map(|r| &r.code));
        if codes[0].is_some() && codes[0] == codes[1] {
            return Ok(IndexReport {
                syntax: Outcome::Present,
                semantic: Outcome::Present,
            });
        }

        let repository = self.store.repository_name(scope, revision).await?;
        let repository = repository.ok_or_else(|| SyncError::UnknownRevision(revision.clone()))?;
        let project =
            Project::at(scope.clone(), revision.clone(), files).in_repository(&repository);
        let known: BTreeMap<EntityKey, Entity> = project
            .batch
            .entities
            .iter()
            .chain(&project.documents.entities)
            .map(|entity| (entity.key.clone(), entity.clone()))
            .collect();
        let code = code_part(&known);
        // A time limit can make this run see less, or more, than the stored result.
        let syntax = match present.filter(|result| result.code == code) {
            Some(_) => Outcome::Present,
            None => {
                self.publish_syntax(&project, &ids, syntax_input, &code)
                    .await?;
                Outcome::Computed
            }
        };
        if semantic.is_some_and(|result| result.code == code) {
            return Ok(IndexReport {
                syntax,
                semantic: Outcome::Present,
            });
        }
        // Entities can be missing after a parse that ran out of time, so its result fits no
        // other one.
        let taken = project.cut_short.is_empty()
            && self
                .store
                .take_over(scope, revision, Stage::Semantic, &semantic_input, &code)
                .await?;
        if taken {
            return Ok(IndexReport {
                syntax,
                semantic: Outcome::TakenOver,
            });
        }
        self.publish_semantic(&project, &ids, &known, semantic_input, code)
            .await?;
        Ok(IndexReport {
            syntax,
            semantic: Outcome::Computed,
        })
    }

    async fn publish_syntax(
        &self,
        project: &Project,
        files: &BTreeMap<String, ArtifactId>,
        input: StageInput,
        code: &str,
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
            known: &BTreeMap::new(),
            files,
            trusted: self.trusted,
        })?;
        let result = StageResult {
            input,
            code: code.to_owned(),
            reusable: project.cut_short.is_empty(),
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
            reusable: project.cut_short.is_empty() && after == input.hash,
            input,
            code,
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
