//! From the files of one revision to its facts. Computes everything, whatever was indexed
//! before (ADR 0021).

use crate::memory::Memory;
use cie_core::ids::{derive_artifact_id, derive_entity_key};
use cie_core::syntax::SyntaxFacts;
use cie_core::{
    ArtifactId, Entity, EntityKey, EntityKind, ExtractionBatch, Gap, GapReason, IndexCoverage,
    Language, RevisionId, TenantScope,
};
use cie_documents::{
    CodeIndex, Document, DocumentAdapter, DocumentContext, MarkdownAdapter, PlainTextAdapter,
    comment_sections, link,
};
use cie_indexing::{Chunk, SourceFile, chunk_file};
use cie_ingestion::content_hash;
use cie_parsing::cargo_manifest::{ManifestFile, cargo_packages, extract_manifests};
use cie_parsing::imports::connect;
use cie_parsing::{ExtractionContext, LanguageAdapter, ParseLimits, RustAdapter, SourceArtifact};
use cie_semantic::{
    BuiltOnSyntax, ParsedProject, ProjectFile, SemanticFile, SemanticOutput, SemanticStats,
    index_coverage,
};
use std::collections::{BTreeMap, BTreeSet};

pub struct Project {
    pub scope: TenantScope,
    pub revision: RevisionId,
    /// Every file: path and bytes.
    pub files: Vec<(String, Vec<u8>)>,
    pub sources: Vec<(ArtifactId, String, String, SyntaxFacts)>,
    /// Syntax and manifest facts of all files.
    pub batch: ExtractionBatch,
    /// Document sections and their links to code.
    pub documents: ExtractionBatch,
    /// Everything that could not be read, sorted.
    pub gaps: Vec<Gap>,
    /// Directory of every Cargo package.
    pub packages: Vec<String>,
}

impl Project {
    pub fn at(scope: TenantScope, revision: RevisionId, files: Vec<(String, Vec<u8>)>) -> Self {
        Self::with_limits(scope, revision, files, ParseLimits::default())
    }

    /// Whether the same files would give the same facts again.
    pub fn is_final(&self) -> bool {
        self.gaps.iter().all(|gap| gap.reason.is_final())
    }

    pub fn with_limits(
        scope: TenantScope,
        revision: RevisionId,
        files: Vec<(String, Vec<u8>)>,
        limits: ParseLimits,
    ) -> Self {
        Self::with_memory(scope, revision, files, limits, &Memory::default())
    }

    /// Takes from `memory` what the same files showed before, and adds what it reads.
    pub(crate) fn with_memory(
        scope: TenantScope,
        revision: RevisionId,
        files: Vec<(String, Vec<u8>)>,
        limits: ParseLimits,
        memory: &Memory,
    ) -> Self {
        memory.begin();
        let project = scope.project_id.clone();
        let id =
            |path: &str, bytes: &[u8]| derive_artifact_id(&project, path, &content_hash(bytes));
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();

        let mut gaps = Vec::new();
        let mut named = |name: &str| {
            let mut out = Vec::new();
            for (path, bytes) in &files {
                if path.rsplit('/').next() != Some(name) {
                    continue;
                }
                match std::str::from_utf8(bytes) {
                    Ok(text) => out.push(ManifestFile {
                        id: id(path, bytes),
                        path: path.clone(),
                        text: text.to_owned(),
                    }),
                    Err(error) => gaps.push(Gap::new(path, GapReason::InvalidEncoding, error)),
                }
            }
            out
        };
        let manifests = named("Cargo.toml");
        let locks = named("Cargo.lock");
        let mut ctx = ExtractionContext::new(scope.clone(), revision.clone(), "root");
        let mut packages = Vec::new();
        for package in cargo_packages(&manifests) {
            packages.push(package.directory.clone());
            if package.directory.is_empty() {
                ctx.crate_name = package.crate_name;
            } else {
                ctx = ctx.with_package(package.directory, package.crate_name);
            }
        }

        let manifest = extract_manifests(&manifests, &locks, &ctx);
        gaps.extend(manifest.errors);
        let mut batch = manifest.batch;
        let adapter = RustAdapter::new(limits);
        let mut sources = Vec::new();
        let mut imports = Vec::new();
        for (path, bytes) in files.iter().filter(|(path, _)| path.ends_with(".rs")) {
            let artifact_id = id(path, bytes);
            let hash = content_hash(bytes);
            let key = Memory::key(&ctx, path, &hash);
            let out = match memory.recall(&key, &revision) {
                Some(out) => out,
                None => {
                    let source = SourceArtifact {
                        id: artifact_id.clone(),
                        project_relative_path: path.clone(),
                        content_hash: hash,
                        bytes: bytes.clone(),
                        language: Language::rust(),
                    };
                    match adapter.extract(&source, &ctx) {
                        Ok(out) => {
                            memory.keep(key, &out);
                            out
                        }
                        Err(error) => {
                            gaps.push(error.in_file(path));
                            continue;
                        }
                    }
                }
            };
            gaps.extend(out.errors);
            batch.entities.extend(out.batch.entities);
            batch.relationships.extend(out.batch.relationships);
            batch.evidence.extend(out.batch.evidence);
            imports.extend(out.imports);
            sources.push((artifact_id, path.clone(), text(bytes), out.syntax));
        }
        // A module appears in the file declaring it and in the file defining it.
        batch.entities = merge_entities(batch.entities);
        let found = connect(&imports, &batch.entities, &manifest.crates, &ctx);
        batch.relationships.extend(found);
        let documents = read_documents(&files, &sources, &batch.entities, &ctx, &mut gaps);
        gaps.sort();
        Self {
            scope,
            revision,
            files,
            sources,
            batch,
            documents,
            gaps,
            packages,
        }
    }

    /// Adds the repository itself, which stands in none of its files.
    pub fn in_repository(mut self, name: &str) -> Self {
        let kind = EntityKind::Repository;
        let repository = Entity {
            key: derive_entity_key(&self.scope.project_id, kind.as_str(), name),
            kind,
            name: name.to_owned(),
            qualified_name: name.to_owned(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
        };
        self.batch.entities.push(repository);
        self.batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
        self
    }

    pub fn project_files(&self) -> Vec<ProjectFile<'_>> {
        self.files
            .iter()
            .map(|(path, bytes)| ProjectFile { path, bytes })
            .collect()
    }

    pub fn coverage(&self, stats: &SemanticStats) -> IndexCoverage {
        let read: BTreeSet<&String> = self.sources.iter().map(|(_, path, ..)| path).collect();
        let paths = self.files.iter().map(|(path, _)| path);
        let unreadable = paths.filter(|path| path.ends_with(".rs") && !read.contains(path));
        let unreadable: Vec<String> = unreadable.cloned().collect();
        self.with_input(|input| index_coverage(input, stats, &self.packages, &unreadable))
    }

    /// Chunks of every source file and document. Without `docs`, documentation comments
    /// are left out, so that they can serve as questions.
    pub fn chunks(&self, docs: bool) -> Vec<Chunk> {
        let documents = self.documents.entities.iter().filter(|_| docs);
        let mut by_file: BTreeMap<&ArtifactId, Vec<&Entity>> = BTreeMap::new();
        for entity in self.batch.entities.iter().chain(documents) {
            if let Some(location) = &entity.location {
                by_file
                    .entry(&location.artifact_id)
                    .or_default()
                    .push(entity);
            }
        }
        let mut out = Vec::new();
        for (path, bytes) in &self.files {
            let hash = content_hash(bytes);
            let id = derive_artifact_id(&self.scope.project_id, path, &hash);
            let (Some(entities), Ok(text)) = (by_file.get(&id), std::str::from_utf8(bytes)) else {
                continue;
            };
            let source = self.sources.iter().find(|(source, ..)| *source == id);
            let all = source.map_or(&[][..], |(.., syntax)| &syntax.docs[..]);
            // Else the comment would be found in the chunk of whatever surrounds it.
            let mut without = text.as_bytes().to_vec();
            for doc in all.iter().filter(|_| !docs) {
                let comment = &mut without[doc.start_byte as usize..doc.end_byte as usize];
                for byte in comment.iter_mut().filter(|byte| **byte != b'\n') {
                    *byte = b' ';
                }
            }
            let without = String::from_utf8(without).expect("whole comments");
            out.extend(chunk_file(&SourceFile {
                artifact_id: &id,
                content_hash: &hash,
                text: &without,
                entities,
                docs: if docs { all } else { &[] },
            }));
        }
        out
    }

    /// Calls `f` with the input for a semantic provider.
    pub fn with_input<T>(&self, f: impl FnOnce(&ParsedProject) -> T) -> T {
        let files: Vec<SemanticFile> = self
            .sources
            .iter()
            .map(|(artifact_id, path, text, syntax)| SemanticFile {
                artifact_id,
                path,
                text,
                syntax,
            })
            .collect();
        f(&ParsedProject {
            revision: &self.revision,
            files: &files,
            built_on: &self.built_on(),
        })
    }

    /// What the semantic stage reads of the syntax facts.
    pub fn built_on(&self) -> BuiltOnSyntax {
        let found = BuiltOnSyntax::new(&self.batch.entities, &self.batch.relationships);
        found.expect("`merge_entities` keeps one entity for each key")
    }

    /// The syntax facts together with the semantic ones.
    pub fn combined(&self, semantic: &SemanticOutput) -> ExtractionBatch {
        let mut batch = self.batch.clone();
        for entity in &mut batch.entities {
            entity.symbol = semantic.symbols.get(&entity.key).cloned();
        }
        let semantic = &semantic.batch;
        batch
            .entities
            .extend(self.documents.entities.iter().cloned());
        for part in [semantic, &self.documents] {
            batch
                .relationships
                .extend(part.relationships.iter().cloned());
            batch.evidence.extend(part.evidence.iter().cloned());
        }
        let mut seen = BTreeSet::new();
        batch.evidence.retain(|e| seen.insert(e.id.clone()));
        batch
    }
}

fn read_documents(
    files: &[(String, Vec<u8>)],
    sources: &[(ArtifactId, String, String, SyntaxFacts)],
    entities: &[Entity],
    ctx: &ExtractionContext,
    gaps: &mut Vec<Gap>,
) -> ExtractionBatch {
    let ctx = DocumentContext {
        scope: ctx.scope.clone(),
        revision: ctx.revision_id.clone(),
    };
    let names: BTreeMap<_, _> = entities
        .iter()
        .map(|e| (&e.key, e.qualified_name.as_str()))
        .collect();
    let adapters: [&dyn DocumentAdapter; 2] = [&MarkdownAdapter, &PlainTextAdapter];
    let mut sections = Vec::new();
    for (path, bytes) in files {
        let Some(adapter) = adapters.iter().find(|adapter| adapter.accepts(path)) else {
            continue;
        };
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => {
                gaps.push(Gap::new(path, GapReason::InvalidEncoding, error));
                continue;
            }
        };
        let id = derive_artifact_id(&ctx.scope.project_id, path, &content_hash(bytes));
        let document = Document {
            artifact_id: &id,
            path,
            text,
        };
        sections.extend(adapter.sections(&document, &ctx));
    }
    for (artifact_id, path, text, syntax) in sources {
        let document = Document {
            artifact_id,
            path,
            text,
        };
        sections.extend(comment_sections(&document, &syntax.docs, &names, &ctx));
    }
    let modules = sources
        .iter()
        .filter_map(|(_, path, _, syntax)| Some((path.as_str(), syntax.module.as_ref()?)));
    link(&sections, &CodeIndex::new(entities, modules), &ctx)
}

fn merge_entities(entities: Vec<cie_core::Entity>) -> Vec<cie_core::Entity> {
    let mut merged: BTreeMap<EntityKey, cie_core::Entity> = BTreeMap::new();
    for entity in entities {
        merged.entry(entity.key.clone()).or_insert(entity);
    }
    merged.into_values().collect()
}
