//! Checks the walkdir relationship labels against the RFC 0001 taxonomy and the
//! vendored source, so the benchmark cannot contradict the contract it measures.

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{EntityKind, Language, RelationshipKind, RevisionId, TenantScope};
use cie_ingestion::content_hash;
use cie_parsing::{ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact};
use cie_relationships::is_endpoint_allowed;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Relationships {
    relationships: Vec<Label>,
}

#[derive(Deserialize)]
struct Label {
    kind: String,
    source: String,
    target: String,
    expected_grade: Option<String>,
    class: Option<String>,
    snapshot: Option<String>,
}

#[derive(Deserialize)]
struct Entities {
    exhaustively_labeled_files: Vec<String>,
    entities: Vec<EntityLabel>,
}

#[derive(Deserialize)]
struct EntityLabel {
    kind: String,
    qualified_name: String,
}

type Kinds = BTreeMap<String, EntityKind>;
/// `(file, source, target)`
type Contains = BTreeSet<(String, String, String)>;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir")
}

fn load<T: serde::de::DeserializeOwned>(file: &str) -> T {
    let text = std::fs::read_to_string(fixture().join("ground_truth").join(file)).expect("read");
    serde_json::from_str(&text).expect("parse")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn extract(root: &Path) -> (Kinds, Contains) {
    let tenant = derive_tenant_id("labels");
    let project = derive_project_id(&tenant, "labels");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("labels"),
        "walkdir",
    );
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let (mut kinds, mut contains) = (Kinds::new(), Contains::new());
    for path in files {
        let relative = path
            .strip_prefix(root)
            .expect("under root")
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(&path).expect("read");
        let hash = content_hash(&bytes);
        let batch = RustAdapter::default()
            .extract(
                &SourceArtifact {
                    id: derive_artifact_id(&project, &relative, &hash),
                    project_relative_path: relative.clone(),
                    content_hash: hash,
                    bytes,
                    language: Language::rust(),
                },
                &ctx,
            )
            .expect("extract")
            .batch;
        let names: BTreeMap<_, _> = batch
            .entities
            .iter()
            .map(|e| (&e.key, &e.qualified_name))
            .collect();
        for r in &batch.relationships {
            if r.kind == RelationshipKind::Contains {
                contains.insert((
                    relative.clone(),
                    names[&r.source].clone(),
                    names[&r.target].clone(),
                ));
            }
        }
        for e in batch.entities {
            kinds.insert(e.qualified_name, e.kind);
        }
    }
    (kinds, contains)
}

/// Kind and the only static grade its labels may use (RFC 0001 §4).
fn taxonomy(kind: &str) -> (RelationshipKind, &'static str) {
    use RelationshipKind as R;
    match kind {
        "CONTAINS" => (R::Contains, "Structural"),
        "IMPORTS" => (R::Imports, "Structural"),
        "DEFINES" => (R::Defines, "Verified"),
        "CALLS" => (R::Calls, "Verified"),
        "IMPLEMENTS" => (R::Implements, "Verified"),
        "OVERRIDES" => (R::Overrides, "Verified"),
        "DEPENDS_ON" => (R::DependsOn, "Declared"),
        "DOCUMENTS" => (R::Documents, "Declared"),
        "TESTS" => (R::Tests, "Inferred"),
        "SUPERSEDES" => (R::Supersedes, "Inferred"),
        other => panic!("no rule for {other}; add one from RFC 0001 §4"),
    }
}

#[test]
fn relationship_labels_follow_the_taxonomy_and_the_source() {
    let (mut kinds, _) = extract(&fixture());
    // Package, DocSection and ExternalDependency come from later phases, so
    // their labels are the only source for them.
    let mut later = Kinds::new();
    for e in load::<Entities>("entities.json").entities {
        let kind = match e.kind.as_str() {
            "Package" => EntityKind::Package,
            "DocSection" => EntityKind::DocSection,
            "ExternalDependency" => EntityKind::ExternalDependency,
            _ => continue,
        };
        later.insert(e.qualified_name, kind);
    }
    let package = later.remove("walkdir").expect("package label");
    kinds.extend(later);

    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for l in load::<Relationships>("relationships.json").relationships {
        let edge = format!("{} {} -> {}", l.kind, l.source, l.target);
        if !seen.insert(edge.clone()) {
            problems.push(format!("duplicate: {edge}"));
        }
        if l.class.as_deref() == Some("runtime") {
            if l.expected_grade.is_some() {
                problems.push(format!("runtime edge has a static grade: {edge}"));
            }
            continue;
        }
        let (kind, grade) = taxonomy(&l.kind);
        if l.expected_grade.as_deref() != Some(grade) {
            problems.push(format!("{edge}: {:?}, expected {grade}", l.expected_grade));
        }
        // Lineage runs from the renamed module to the one in the older tree.
        let (source, target) = if let Some(case) = &l.snapshot {
            let root = fixture().join("renames").join(case);
            (
                extract(&root.join("after")).0.get(&l.source).cloned(),
                extract(&root.join("before")).0.get(&l.target).cloned(),
            )
        } else {
            // The module has the same name as the package.
            let source = if kind == RelationshipKind::DependsOn && l.source == "walkdir" {
                Some(package.clone())
            } else {
                kinds.get(&l.source).cloned()
            };
            (source, kinds.get(&l.target).cloned())
        };
        match (source, target) {
            (Some(s), Some(t)) if is_endpoint_allowed(&kind, &s, &t) => {}
            (s, t) => problems.push(format!("{edge}: bad endpoints {s:?} -> {t:?}")),
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn contains_labels_are_complete_for_exhaustive_files() {
    let files = load::<Entities>("entities.json").exhaustively_labeled_files;
    let labels: BTreeSet<_> = load::<Relationships>("relationships.json")
        .relationships
        .into_iter()
        .filter(|l| l.kind == "CONTAINS")
        .map(|l| (l.source, l.target))
        .collect();
    let unlabeled: Vec<_> = extract(&fixture())
        .1
        .into_iter()
        .filter(|(file, s, t)| files.contains(file) && !labels.contains(&(s.clone(), t.clone())))
        .collect();
    assert!(unlabeled.is_empty(), "{unlabeled:#?}");
}
