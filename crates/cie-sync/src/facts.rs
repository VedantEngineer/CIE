//! Merges and checks the facts of a stage and divides them into sets (ADR 0021, section 2).

use cie_core::ids::{canonical_evidence_ref, derive_id};
use cie_core::{
    ArtifactId, Attributes, ChunkId, CieError, Entity, EntityKey, EntityKind, Evidence,
    EvidenceGrade, EvidenceMethod, EvidenceRef, ExtractionBatch, ProducerRef, RelationshipKind,
    Result, RevisionId, Stage, SymbolId, TenantScope,
};
use cie_entities::normalize_batch;
use cie_evidence::Permissions;
use cie_indexing::{Chunk, SPLITTER_NUMBER};
use cie_ingestion::content_hash;
use cie_parsing::{LanguageAdapter, RustAdapter, cargo_manifest};
use cie_relationships::{ValidationOptions, validate_batch};
use cie_semantic::{heuristic_producer, resolver};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Raise it when the same facts would be divided or written differently.
pub const SET_FORMAT: &str = "4";
/// Raise it when `check` would merge, normalise or refuse the same facts differently. It covers
/// `normalize_batch` and `validate_batch` too.
pub const NORMALISER_NUMBER: &str = "2";

/// Evidence without its revision, which a set does not know.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SetEvidence {
    pub method: EvidenceMethod,
    pub grade: EvidenceGrade,
    pub confidence: Option<f32>,
    pub producer: ProducerRef,
    pub verifier: Option<ProducerRef>,
    pub reference: EvidenceRef,
}

/// A relationship with the evidence that stands in one file. Its attributes are the same in
/// every set that holds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SetRelationship {
    pub kind: RelationshipKind,
    pub source: EntityKey,
    pub target: EntityKey,
    pub attrs: Attributes,
    pub evidence: Vec<SetEvidence>,
}

impl SetRelationship {
    /// The best grade of the evidence in this set.
    pub fn grade(&self) -> EvidenceGrade {
        let grades = self.evidence.iter().map(|evidence| evidence.grade);
        grades.max().unwrap_or(EvidenceGrade::Inferred)
    }
}

/// A part of the file, with the hash of the text that is searched. The number of the word
/// splitter belongs to it, because the words are stored with the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetChunk {
    pub id: ChunkId,
    pub entity: EntityKey,
    pub text: String,
    pub splitter: String,
    pub start_byte: u32,
    pub end_byte: u32,
}

/// What one stage found in one file, or without any file.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FactSet {
    pub file: Option<ArtifactId>,
    pub entities: Vec<Entity>,
    pub symbols: Vec<(EntityKey, SymbolId)>,
    pub relationships: Vec<SetRelationship>,
    /// Sorted by identifier.
    pub chunks: Vec<SetChunk>,
}

impl FactSet {
    fn is_empty(&self) -> bool {
        self.entities.is_empty()
            && self.symbols.is_empty()
            && self.relationships.is_empty()
            && self.chunks.is_empty()
    }

    /// Names the set by everything it holds. Two sets with one hash can stand for each other.
    pub fn hash(&self, stage: Stage) -> String {
        let facts = serde_json::to_string(self).expect("facts have text keys only");
        let hash = derive_id("cie:fact-set", &[SET_FORMAT, stage.as_str(), &facts]);
        hash.to_hex().to_string()
    }
}

/// Facts that passed every check. Only `check` makes them, so a store cannot be given others.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedFacts {
    stage: Stage,
    sets: BTreeMap<String, FactSet>,
    texts: BTreeMap<String, String>,
}

impl CheckedFacts {
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The sets by their hash.
    pub fn sets(&self) -> &BTreeMap<String, FactSet> {
        &self.sets
    }

    /// Texts of the chunks by their hash.
    pub fn texts(&self) -> &BTreeMap<String, String> {
        &self.texts
    }
}

/// Who may sign facts in a run of this stage: CIE's own components, each as what it is now, and
/// the `indexer` as it was found before this run.
pub fn signers(stage: Stage, indexer: Option<&ProducerRef>) -> Vec<ProducerRef> {
    let own = match stage {
        Stage::Syntax => vec![
            RustAdapter::default().id(),
            cargo_manifest::producer(),
            cie_documents::producer(),
        ],
        Stage::Semantic => vec![heuristic_producer(), resolver()],
        Stage::Vectors => Vec::new(),
    };
    own.into_iter().chain(indexer.cloned()).collect()
}

pub struct CheckInput<'a> {
    pub scope: &'a TenantScope,
    pub revision: &'a RevisionId,
    pub stage: Stage,
    /// Entities must stand in the order of their files; the first of several counts.
    pub batch: &'a ExtractionBatch,
    pub symbols: Vec<(EntityKey, SymbolId)>,
    pub chunks: &'a [Chunk],
    /// Entities of the syntax stage, for the stage that builds on them.
    pub known: &'a BTreeMap<EntityKey, Entity>,
    /// The files of the revision by path.
    pub files: &'a BTreeMap<String, ArtifactId>,
    pub permissions: &'a Permissions,
    /// The components of this run, see `signers`.
    pub signers: &'a [ProducerRef],
}

fn invalid(message: String) -> CieError {
    CieError::InvalidRelationship(message)
}

fn file_of(
    evidence: &Evidence,
    input: &CheckInput,
    files: &BTreeSet<&ArtifactId>,
) -> Result<ArtifactId> {
    let named = match &evidence.reference {
        EvidenceRef::SourceSpan { span } => Some(&span.artifact_id),
        EvidenceRef::Manifest { artifact_id, .. } => Some(artifact_id),
        // `path:line:column`
        EvidenceRef::IndexRecord { locator } => {
            let path = locator.rsplitn(3, ':').nth(2);
            path.and_then(|path| input.files.get(path))
        }
        EvidenceRef::ModelRun { .. } | EvidenceRef::ExternalRecord { .. } => None,
    };
    let known = named.filter(|id| files.contains(id));
    known.cloned().ok_or_else(|| {
        let place = canonical_evidence_ref(&evidence.reference);
        invalid(format!("{place} is no place in a file of the revision"))
    })
}

/// Merges, checks and divides. If one fact is refused, nothing is returned.
pub fn check(input: &CheckInput) -> Result<CheckedFacts> {
    let mut batch = input.batch.clone();
    // Before `normalize_batch`, which alone would prefer the place nearest to the start of
    // some file.
    let mut seen = BTreeSet::new();
    batch
        .entities
        .retain(|entity| seen.insert(entity.key.clone()));
    let (batch, _) = normalize_batch(input.scope, &batch)?;
    let kinds: BTreeMap<EntityKey, EntityKind> = input
        .known
        .iter()
        .map(|(key, entity)| (key.clone(), entity.kind.clone()))
        .collect();
    let options = ValidationOptions::new(input.revision, &kinds, input.permissions, input.signers);
    let (batch, _) = validate_batch(&batch, &options)?;

    let files: BTreeSet<&ArtifactId> = input.files.values().collect();
    let mut sets: BTreeMap<Option<ArtifactId>, FactSet> = BTreeMap::new();
    let mut places: BTreeMap<&EntityKey, Option<ArtifactId>> = BTreeMap::new();
    for entity in input.known.values().chain(&batch.entities) {
        let place = entity.location.as_ref().map(|place| &place.artifact_id);
        if let Some(place) = place
            && !files.contains(place)
        {
            let name = &entity.qualified_name;
            return Err(invalid(format!("{name} is in no file of the revision")));
        }
        places.insert(&entity.key, place.cloned());
    }
    for entity in &batch.entities {
        if entity.symbol.is_some() {
            let name = &entity.qualified_name;
            return Err(invalid(format!("the symbol of {name} must stand apart")));
        }
        let set = sets.entry(places[&entity.key].clone()).or_default();
        set.entities.push(entity.clone());
    }
    for (key, symbol) in &input.symbols {
        let Some(place) = places.get(key) else {
            return Err(invalid(format!("a symbol names the unknown entity {key}")));
        };
        let set = sets.entry(place.clone()).or_default();
        set.symbols.push((key.clone(), symbol.clone()));
    }
    let evidence: BTreeMap<_, &Evidence> = batch.evidence.iter().map(|e| (&e.id, e)).collect();
    for relationship in &batch.relationships {
        let kind = &relationship.kind;
        if kind.stage() != Some(input.stage) {
            let stage = input.stage.as_str();
            return Err(invalid(format!("the {stage} stage does not find {kind}")));
        }
        let mut parts: BTreeMap<ArtifactId, Vec<SetEvidence>> = BTreeMap::new();
        for id in &relationship.evidence {
            let evidence = evidence[id];
            let Some(grade) = evidence.static_grade else {
                return Err(invalid(format!("{kind} rests on runtime evidence")));
            };
            let part = parts.entry(file_of(evidence, input, &files)?).or_default();
            part.push(SetEvidence {
                method: evidence.method.clone(),
                grade,
                confidence: evidence.confidence,
                producer: evidence.producer.clone(),
                verifier: evidence.verifier.clone(),
                reference: evidence.reference.clone(),
            });
        }
        for (file, mut evidence) in parts {
            // The identifiers contain the revision, so their order would too.
            evidence.sort_by_cached_key(|evidence| {
                let producer = &evidence.producer;
                let place = canonical_evidence_ref(&evidence.reference);
                let verifier = evidence.verifier.as_ref();
                let verifier = verifier.map(|v| (v.name.clone(), v.version.clone()));
                (
                    place,
                    producer.name.clone(),
                    producer.version.clone(),
                    verifier,
                )
            });
            let set = sets.entry(Some(file)).or_default();
            set.relationships.push(SetRelationship {
                kind: kind.clone(),
                source: relationship.source.clone(),
                target: relationship.target.clone(),
                attrs: relationship.attrs.clone(),
                evidence,
            });
        }
    }
    let mut texts = BTreeMap::new();
    for chunk in input.chunks {
        if !files.contains(&chunk.artifact_id) || !places.contains_key(&chunk.entity) {
            let id = &chunk.id;
            return Err(invalid(format!("the chunk {id} is not of this revision")));
        }
        let text = content_hash(chunk.indexed_text.as_bytes());
        let set = sets.entry(Some(chunk.artifact_id.clone())).or_default();
        set.chunks.push(SetChunk {
            id: chunk.id.clone(),
            entity: chunk.entity.clone(),
            text: text.clone(),
            splitter: SPLITTER_NUMBER.to_owned(),
            start_byte: chunk.start_byte,
            end_byte: chunk.end_byte,
        });
        texts.insert(text, chunk.indexed_text.clone());
    }
    let mut out = BTreeMap::new();
    for (file, mut set) in sets {
        if set.is_empty() {
            continue;
        }
        set.file = file;
        set.symbols.sort_by(|a, b| a.0.cmp(&b.0));
        set.chunks.sort_by(|a, b| a.id.cmp(&b.id));
        out.insert(set.hash(input.stage), set);
    }
    Ok(CheckedFacts {
        stage: input.stage,
        sets: out,
        texts,
    })
}
