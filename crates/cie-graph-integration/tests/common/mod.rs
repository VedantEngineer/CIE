//! Runs the syntax pass over a set of files, as an indexer would.
#![allow(dead_code)] // each test binary uses a part of this

pub mod benchmark;
pub mod db;

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::syntax::SyntaxFacts;
use cie_core::{
    ArtifactId, Entity, EntityKey, EvidenceGrade, ExtractionBatch, IndexCoverage, Language,
    ProducerRef, RevisionId, TenantScope,
};
use cie_documents::{
    CodeIndex, Document, DocumentAdapter, DocumentContext, MarkdownAdapter, PlainTextAdapter,
    comment_sections, link,
};
use cie_evidence::ProducerRegistration;
use cie_indexing::{Chunk, SourceFile, chunk_file};
use cie_ingestion::content_hash;
use cie_parsing::cargo_manifest::{ManifestFile, cargo_packages, extract_manifests};
use cie_parsing::{ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact};
use cie_semantic::{ProjectFile, SemanticFile, SemanticInput, SemanticStats, index_coverage};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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
    /// Files or items that could not be read, with the reason.
    pub problems: Vec<String>,
    /// Directory of every Cargo package.
    pub packages: Vec<String>,
    /// Rust files that could not be parsed at all.
    pub unreadable: Vec<String>,
}

impl Project {
    pub fn new(files: Vec<(String, Vec<u8>)>) -> Self {
        let tenant = derive_tenant_id("semantic");
        let project = derive_project_id(&tenant, "semantic");
        let scope = TenantScope::new(tenant, project);
        Self::at(scope, RevisionId::from_raw("semantic-r1"), files)
    }

    pub fn at(scope: TenantScope, revision: RevisionId, files: Vec<(String, Vec<u8>)>) -> Self {
        let project = scope.project_id.clone();
        let id =
            |path: &str, bytes: &[u8]| derive_artifact_id(&project, path, &content_hash(bytes));
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();

        let manifest = |(path, bytes): &(String, Vec<u8>)| ManifestFile {
            id: id(path, bytes),
            path: path.clone(),
            text: text(bytes),
        };
        let manifests: Vec<ManifestFile> = files
            .iter()
            .filter(|(path, _)| path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
            .map(manifest)
            .collect();
        let is_lock = |(path, _): &&(String, _)| path.rsplit('/').next() == Some("Cargo.lock");
        let locks: Vec<_> = files.iter().filter(is_lock).map(manifest).collect();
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
        let mut problems = manifest.errors;
        let mut batch = manifest.batch;
        let mut sources = Vec::new();
        let mut unreadable = Vec::new();
        for (path, bytes) in files.iter().filter(|(path, _)| path.ends_with(".rs")) {
            let artifact_id = id(path, bytes);
            let source = SourceArtifact {
                id: artifact_id.clone(),
                project_relative_path: path.clone(),
                content_hash: content_hash(bytes),
                bytes: bytes.clone(),
                language: Language::rust(),
            };
            let out = match RustAdapter::default().extract(&source, &ctx) {
                Ok(out) => out,
                Err(error) => {
                    problems.push(format!("{path}: {error}"));
                    unreadable.push(path.clone());
                    continue;
                }
            };
            problems.extend(out.errors.iter().map(|error| format!("{path}: {error}")));
            batch.entities.extend(out.batch.entities);
            batch.relationships.extend(out.batch.relationships);
            batch.evidence.extend(out.batch.evidence);
            sources.push((artifact_id, path.clone(), text(bytes), out.syntax));
        }
        // A module appears in the file declaring it and in the file defining it.
        batch.entities = merge_entities(batch.entities);
        let documents = read_documents(&files, &sources, &batch.entities, &ctx);
        Self {
            scope,
            revision,
            files,
            sources,
            batch,
            documents,
            problems,
            packages,
            unreadable,
        }
    }

    pub fn from_dir(root: &Path) -> Self {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
            for entry in std::fs::read_dir(dir).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let relative = path.strip_prefix(root).expect("under root");
                    let relative = relative.to_string_lossy().replace('\\', "/");
                    out.push((relative, std::fs::read(&path).expect("read")));
                }
            }
        }
        let mut files = Vec::new();
        for part in ["src", "walkdir-list"] {
            walk(root, &root.join(part), &mut files);
        }
        let manifest = std::fs::read(root.join("Cargo.toml")).expect("manifest");
        files.push(("Cargo.toml".into(), manifest));
        let readme = std::fs::read(root.join("README.md")).expect("readme");
        files.push(("README.md".into(), readme));
        files.sort();
        Self::new(files)
    }

    pub fn project_files(&self) -> Vec<ProjectFile<'_>> {
        self.files
            .iter()
            .map(|(path, bytes)| ProjectFile { path, bytes })
            .collect()
    }

    pub fn coverage(&self, stats: &SemanticStats) -> IndexCoverage {
        self.with_input(|input| index_coverage(input, stats, &self.packages, &self.unreadable))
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
    pub fn with_input<T>(&self, f: impl FnOnce(&SemanticInput) -> T) -> T {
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
        f(&SemanticInput {
            revision: &self.revision,
            valid_from: 0,
            files: &files,
            entities: &self.batch.entities,
            relationships: &self.batch.relationships,
        })
    }

    /// The syntax facts together with the semantic ones.
    pub fn combined(&self, semantic: &ExtractionBatch) -> ExtractionBatch {
        let mut batch = self.batch.clone();
        batch.entities = semantic.entities.clone();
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
) -> ExtractionBatch {
    let ctx = DocumentContext {
        scope: ctx.scope.clone(),
        revision: ctx.revision_id.clone(),
        valid_from: ctx.valid_from,
    };
    let names: BTreeMap<_, _> = entities
        .iter()
        .map(|e| (&e.key, e.qualified_name.as_str()))
        .collect();
    let adapters: [&dyn DocumentAdapter; 2] = [&MarkdownAdapter, &PlainTextAdapter];
    let mut sections = Vec::new();
    for (path, bytes) in files {
        let (Some(adapter), Ok(text)) = (
            adapters.iter().find(|adapter| adapter.accepts(path)),
            std::str::from_utf8(bytes),
        ) else {
            continue;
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

/// The indexer may verify; everything else keeps the ceiling of its method.
pub fn registrations(indexer: ProducerRef) -> Vec<ProducerRegistration> {
    vec![ProducerRegistration {
        producer: indexer,
        ceiling: EvidenceGrade::Verified,
        is_verifier: true,
    }]
}

/// `(kind, source, target, grade)`, sorted.
pub type Edge = (String, String, String, EvidenceGrade);

pub fn edges(batch: &ExtractionBatch) -> Vec<Edge> {
    let names: BTreeMap<_, _> = batch
        .entities
        .iter()
        .map(|e| (&e.key, &e.qualified_name))
        .collect();
    let grades: BTreeMap<_, _> = batch
        .evidence
        .iter()
        .map(|e| (&e.id, e.static_grade))
        .collect();
    let mut out: Vec<Edge> = batch
        .relationships
        .iter()
        .map(|r| {
            let grade = r.evidence.iter().filter_map(|id| grades[id]).max();
            (
                r.kind.as_str().to_owned(),
                names[&r.source].clone(),
                names[&r.target].clone(),
                grade.expect("static grade"),
            )
        })
        .collect();
    out.sort();
    out
}
