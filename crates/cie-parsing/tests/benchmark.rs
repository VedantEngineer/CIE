//! Benchmark scoring for Phase 2 entity extraction (Gate A).
//! Ground truth is hand-labeled; precision is scored only on exhaustively
//! labeled files (benchmark README).

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{EntityKind, EvidenceGrade, ExtractionBatch, Language, RevisionId, TenantScope};
use cie_parsing::{
    ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact,
    conformance::{assert_adapter_conformance, assert_error_tolerance},
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct GroundTruth {
    #[allow(dead_code)]
    exhaustively_labeled_files: Vec<String>,
    entities: Vec<Label>,
}

#[derive(Debug, Deserialize)]
struct Label {
    kind: String,
    qualified_name: String,
    #[allow(dead_code)]
    file: String,
    #[serde(default)]
    notes: Option<String>,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[derive(Debug)]
struct Scored {
    recall: f64,
    precision_exhaustive: f64,
    expected_phase2: usize,
    historical_excluded: usize,
    found: usize,
    false_positives_exhaustive: Vec<String>,
    missing: Vec<String>,
    historical_missing: Vec<String>,
    degraded_files: Vec<String>,
    entities: usize,
    relationships: usize,
    evidence: usize,
    all_relationships_valid: bool,
    all_evidence_structural: bool,
}

fn collect_sources(
    repo_root: &Path,
    project: &cie_core::ProjectId,
) -> Result<Vec<SourceArtifact>, Box<dyn std::error::Error>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in walkdir::WalkDir::new(repo_root.join("src")) {
        let entry = entry?;
        if entry.file_type().is_file()
            && entry.path().extension().and_then(|s| s.to_str()) == Some("rs")
        {
            paths.push(entry.path().to_path_buf());
        }
    }
    paths.sort();
    let mut sources = Vec::new();
    for path in paths {
        let relative = path
            .strip_prefix(repo_root)?
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(&path)?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        sources.push(SourceArtifact {
            id: derive_artifact_id(project, &relative, &hash),
            project_relative_path: relative,
            content_hash: hash,
            bytes,
            language: Language::rust(),
        });
    }
    Ok(sources)
}

fn extract_all(
    sources: &[SourceArtifact],
    ctx: &ExtractionContext,
) -> Result<(ExtractionBatch, Vec<String>), Box<dyn std::error::Error>> {
    let adapter = RustAdapter::default();
    let mut merged = ExtractionBatch::new();
    let mut degraded = Vec::new();
    let mut entities: BTreeMap<String, cie_core::Entity> = BTreeMap::new();
    let mut relationships: BTreeMap<String, cie_core::Relationship> = BTreeMap::new();
    let mut evidence: BTreeMap<String, cie_core::Evidence> = BTreeMap::new();
    for source in sources {
        let out = adapter.extract(source, ctx)?;
        if out.degraded {
            degraded.push(format!(
                "{}: {}",
                source.project_relative_path,
                out.errors.join("; ")
            ));
        }
        for e in out.batch.entities {
            entities.insert(e.key.as_str().to_owned(), e);
        }
        for r in out.batch.relationships {
            relationships.insert(r.id.as_str().to_owned(), r);
        }
        for e in out.batch.evidence {
            evidence.insert(e.id.as_str().to_owned(), e);
        }
    }
    merged.entities = entities.into_values().collect();
    merged.relationships = relationships.into_values().collect();
    merged.evidence = evidence.into_values().collect();
    Ok((merged, degraded))
}

fn score(
    repo_root: &Path,
    project: &cie_core::ProjectId,
) -> Result<Scored, Box<dyn std::error::Error>> {
    let gt: GroundTruth = serde_json::from_str(&std::fs::read_to_string(
        repo_root.join("ground_truth/entities.json"),
    )?)?;
    let tenant = derive_tenant_id("bench-tenant");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("bench-rev-1"),
        "walkdir",
    );
    let first_sources = collect_sources(repo_root, project)?;
    let (first, degraded) = extract_all(&first_sources, &ctx)?;
    let second_sources = collect_sources(repo_root, project)?;
    let (second, _) = extract_all(&second_sources, &ctx)?;
    assert_eq!(
        first, second,
        "extraction must be deterministic across runs"
    );

    // Shared conformance suite on the largest source file.
    let largest = first_sources
        .iter()
        .max_by_key(|s| s.bytes.len())
        .expect("sources");
    let report = assert_adapter_conformance(&RustAdapter::default(), largest, &ctx);
    assert!(!report.degraded, "golden file must parse cleanly");
    assert_error_tolerance(&RustAdapter::default(), &ctx);

    let extracted: BTreeSet<(String, String)> = first
        .entities
        .iter()
        .filter(|e| !matches!(e.kind, EntityKind::Extension(_)))
        .map(|e| (format!("{:?}", e.kind), e.qualified_name.clone()))
        .collect();

    // Phase 2 syntax scope: Module / Type / Function / Test. Package,
    // DocSection and ExternalDependency are produced in Phases 3 and 4.
    let phase2_kinds = ["Module", "Type", "Function", "Test"];
    let is_historical = |l: &Label| {
        l.notes.as_deref().is_some_and(|n| {
            n.contains("HISTORICAL_RENAME") || n.contains("not present at pinned commit")
        })
    };
    let mut historical_missing = Vec::new();
    let label_keys: BTreeSet<(String, String)> = gt
        .entities
        .iter()
        .filter(|l| phase2_kinds.contains(&l.kind.as_str()))
        .filter(|l| {
            if is_historical(l) {
                historical_missing.push(format!("{}:{}", l.kind, l.qualified_name));
                false
            } else {
                true
            }
        })
        .map(|l| (l.kind.clone(), l.qualified_name.clone()))
        .collect();
    let historical_excluded = historical_missing.len();
    let mut found = 0usize;
    let mut missing = Vec::new();
    for (kind, name) in &label_keys {
        if extracted.contains(&(kind.clone(), name.clone())) {
            found += 1;
        } else {
            missing.push(format!("{kind}:{name}"));
        }
    }

    // Precision is scored only on entities whose source file is exhaustively labeled.
    let exhaustive: BTreeSet<&str> = gt
        .exhaustively_labeled_files
        .iter()
        .filter(|f| f.ends_with(".rs"))
        .map(|f| f.as_str())
        .collect();
    let artifact_to_path: BTreeMap<&str, &str> = first_sources
        .iter()
        .map(|s| (s.id.as_str(), s.project_relative_path.as_str()))
        .collect();
    let extracted_exhaustive: Vec<(String, String, String)> = first
        .entities
        .iter()
        .filter_map(|e| {
            let span = e.location.as_ref()?;
            let path = artifact_to_path.get(span.artifact_id.as_str())?;
            if exhaustive.contains(path) {
                Some((
                    format!("{:?}", e.kind),
                    e.qualified_name.clone(),
                    (*path).to_owned(),
                ))
            } else {
                None
            }
        })
        .collect();
    let tp = extracted_exhaustive
        .iter()
        .filter(|(kind, name, _)| label_keys.contains(&(kind.clone(), name.clone())))
        .count();
    let false_positives_exhaustive: Vec<String> = extracted_exhaustive
        .iter()
        .filter(|(kind, name, _)| !label_keys.contains(&(kind.clone(), name.clone())))
        .map(|(kind, name, file)| format!("{file}: {kind} {name}"))
        .collect();
    let recall = found as f64 / label_keys.len().max(1) as f64;
    let precision_exhaustive = tp as f64 / extracted_exhaustive.len().max(1) as f64;

    Ok(Scored {
        recall,
        precision_exhaustive,
        expected_phase2: label_keys.len(),
        historical_excluded,
        found,
        false_positives_exhaustive,
        missing,
        historical_missing,
        degraded_files: degraded,
        entities: first.entities.len(),
        relationships: first.relationships.len(),
        evidence: first.evidence.len(),
        all_relationships_valid: first.relationships.iter().all(|r| {
            matches!(
                r.kind,
                cie_core::RelationshipKind::Contains | cie_core::RelationshipKind::Imports
            ) && !r.evidence.is_empty()
        }),
        all_evidence_structural: first.evidence.iter().all(|e| {
            e.static_grade == Some(EvidenceGrade::Structural)
                && e.method == cie_core::EvidenceMethod::SyntaxTree
        }),
    })
}

#[test]
fn walkdir_entity_extraction_meets_gate_a() -> Result<(), Box<dyn std::error::Error>> {
    let root = workspace_root().join("tests/benchmark/walkdir");
    let tenant = derive_tenant_id("bench-tenant");
    let project = derive_project_id(&tenant, "walkdir-bench");
    let scored = score(&root, &project)?;
    eprintln!("=== Phase 2 benchmark (walkdir 2.5.0) ===");
    eprintln!(
        "entities={} relationships={} evidence={}",
        scored.entities, scored.relationships, scored.evidence
    );
    eprintln!(
        "label_recall={:.3} ({}/{}) historical_excluded={} exhaustive_file_precision={:.3}",
        scored.recall,
        scored.found,
        scored.expected_phase2,
        scored.historical_excluded,
        scored.precision_exhaustive
    );
    eprintln!("missing={:?}", scored.missing);
    eprintln!(
        "historical_missing_excluded={:?}",
        scored.historical_missing
    );
    eprintln!(
        "false_positives_exhaustive={:?}",
        scored.false_positives_exhaustive
    );
    eprintln!("degraded_files={:?}", scored.degraded_files);

    assert!(
        scored.degraded_files.is_empty(),
        "all pinned sources must parse cleanly: {:?}",
        scored.degraded_files
    );
    assert!(
        scored.all_relationships_valid,
        "Phase 2 emits only CONTAINS/IMPORTS with evidence"
    );
    assert!(
        scored.all_evidence_structural,
        "all Phase 2 evidence is Structural/SyntaxTree"
    );
    // Gate A: deterministic IDs and correct entities on the benchmark repository.
    assert!(
        scored.recall >= 0.85,
        "entity recall too low: {:.3}",
        scored.recall
    );
    assert!(
        scored.precision_exhaustive >= 0.90,
        "exhaustive precision too low: {:.3}",
        scored.precision_exhaustive
    );
    Ok(())
}

#[test]
fn greeter_smoke_fixture_extracts_consistent_entities() -> Result<(), Box<dyn std::error::Error>> {
    let root = workspace_root().join("tests/benchmark/repo");
    let tenant = derive_tenant_id("smoke-tenant");
    let project = derive_project_id(&tenant, "greeter-smoke");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("smoke-rev"),
        "greeter",
    );
    let sources = collect_sources(&root, &project)?;
    assert!(!sources.is_empty(), "smoke fixture must have Rust sources");
    let (batch, degraded) = extract_all(&sources, &ctx)?;
    assert!(degraded.is_empty(), "{degraded:?}");
    let names: BTreeSet<&str> = batch
        .entities
        .iter()
        .map(|e| e.qualified_name.as_str())
        .collect();
    assert!(names.contains("greeter"), "{names:?}");
    assert!(
        batch
            .relationships
            .iter()
            .any(|r| r.kind == cie_core::RelationshipKind::Contains)
    );
    assert_eq!(sources[0].id.as_str().len(), 64);
    Ok(())
}
