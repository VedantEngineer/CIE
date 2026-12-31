//! What may be stored, and how it is divided (ADR 0021, section 2).

use cie_core::{
    ArtifactId, EvidenceMethod, ExtractionBatch, ProducerRef, ProjectId, RelationshipKind,
    RevisionId, Stage, TenantId, TenantScope,
};
use cie_evidence::Permissions;
use cie_sync::{CheckInput, CheckedFacts, Project, check, signers};
use std::collections::BTreeMap;

const LIB: &str = "pub mod m;\npub fn a() {}\n";
const M: &str = "pub fn b() {}\n";

fn project(revision: &str, files: &[(&str, &str)]) -> (Project, BTreeMap<String, ArtifactId>) {
    let scope = TenantScope::new(TenantId::from_raw("t"), ProjectId::from_raw("p"));
    let files: Vec<(String, Vec<u8>)> = files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec()))
        .collect();
    let id = |path: &str, bytes: &[u8]| {
        let hash = cie_ingestion::content_hash(bytes);
        cie_core::ids::derive_artifact_id(&scope.project_id, path, &hash)
    };
    let ids = files.iter().map(|(p, b)| (p.clone(), id(p, b))).collect();
    let revision = RevisionId::from_raw(revision);
    (Project::at(scope.clone(), revision, files), ids)
}

fn checked(
    project: &Project,
    files: &BTreeMap<String, ArtifactId>,
    stage: Stage,
    batch: &ExtractionBatch,
) -> Result<CheckedFacts, String> {
    let input = CheckInput {
        scope: &project.scope,
        revision: &project.revision,
        stage,
        batch,
        symbols: Vec::new(),
        chunks: &project.chunks(true),
        known: &BTreeMap::new(),
        files,
        permissions: &Permissions::standard(),
        // Of both stages, so that the check of the stage is reached too.
        signers: &[signers(Stage::Syntax, None), signers(Stage::Semantic, None)].concat(),
    };
    check(&input).map_err(|error| error.to_string())
}

fn sets(revision: &str, files: &[(&str, &str)]) -> CheckedFacts {
    let (project, ids) = project(revision, files);
    checked(&project, &ids, Stage::Syntax, &project.batch).unwrap()
}

#[test]
fn an_edit_changes_only_the_set_of_its_file() {
    let before = sets("1", &[("src/lib.rs", LIB), ("src/m.rs", M)]);
    // Another revision with the same files has the same sets.
    let same = sets("2", &[("src/lib.rs", LIB), ("src/m.rs", M)]);
    assert_eq!(before, same);
    assert_eq!(before.sets().len(), 2);
    let changed = "pub fn c() {}\n";
    let after = sets("3", &[("src/lib.rs", LIB), ("src/m.rs", changed)]);
    let kept = before.sets().keys();
    let kept = kept.filter(|hash| after.sets().contains_key(*hash));
    assert_eq!(kept.count(), 1);
}

#[test]
fn an_entity_in_two_files_belongs_to_one_of_them() {
    let facts = sets("1", &[("src/lib.rs", LIB), ("src/m.rs", M)]);
    let is_m = |name: &str| name == "root::m";
    let holding = facts.sets().values().filter(|set| {
        let mut entities = set.entities.iter();
        entities.any(|entity| is_m(&entity.qualified_name))
    });
    assert_eq!(holding.count(), 1);
}

#[test]
fn facts_that_must_not_be_stored_are_refused() {
    let (project, ids) = project("1", &[("src/lib.rs", LIB), ("src/m.rs", M)]);
    let refused = |stage, batch: &ExtractionBatch, files: &BTreeMap<_, _>| {
        checked(&project, files, stage, batch).unwrap_err()
    };
    let message = refused(Stage::Semantic, &project.batch, &ids);
    assert!(message.contains("does not find CONTAINS"), "{message}");

    let mut batch = project.batch.clone();
    batch.relationships[0].kind = RelationshipKind::Calls;
    refused(Stage::Syntax, &batch, &ids);

    let mut batch = project.batch.clone();
    for evidence in &mut batch.evidence {
        evidence.method = EvidenceMethod::RuntimeObservation;
        evidence.static_grade = None;
    }
    refused(Stage::Syntax, &batch, &ids);

    let mut batch = project.batch.clone();
    batch.entities[0].symbol = Some(cie_core::SymbolId::new("s"));
    let message = refused(Stage::Syntax, &batch, &ids);
    assert!(message.contains("must stand apart"), "{message}");

    let mut files = ids.clone();
    files.remove("src/m.rs");
    let message = refused(Stage::Syntax, &project.batch, &files);
    assert!(message.contains("no file of the revision"), "{message}");
}

/// The table in `cie-evidence` and the components themselves must use the same names.
#[test]
fn every_component_has_a_permission() {
    let standard = Permissions::standard();
    let indexer = ProducerRef::new(cie_semantic::provider::RUST_ANALYZER_PRODUCER, "1");
    for (stage, indexer) in [(Stage::Syntax, None), (Stage::Semantic, Some(&indexer))] {
        for ProducerRef { name, .. } in signers(stage, indexer) {
            let states = standard.allows(&name, stage);
            assert_ne!(states, name == cie_semantic::RESOLVER, "{name}");
        }
    }
}
