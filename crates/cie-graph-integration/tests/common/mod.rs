//! What the tests of the whole chain share.
#![allow(dead_code, unused_imports)] // each test binary uses a part of this

pub mod benchmark;
pub mod db;
pub mod file;
pub mod memory;

use cie_core::ids::{derive_project_id, derive_tenant_id};
use cie_core::{EvidenceGrade, ExtractionBatch, ProducerRef, RevisionId, TenantScope};
use cie_evidence::ProducerRegistration;
pub use cie_sync::Project;
use std::collections::BTreeMap;
use std::path::Path;

pub fn new_project(files: Vec<(String, Vec<u8>)>) -> Project {
    let tenant = derive_tenant_id("semantic");
    let project = derive_project_id(&tenant, "semantic");
    let scope = TenantScope::new(tenant, project);
    Project::at(scope, RevisionId::from_raw("semantic-r1"), files)
}

/// The labelled project at `root`, without its fixtures.
pub fn project_from_dir(root: &Path) -> Project {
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
    new_project(files)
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
