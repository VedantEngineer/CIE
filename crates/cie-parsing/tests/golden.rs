//! Golden snapshot for the Rust adapter on a representative source file.
//! Update deliberately with `CIE_UPDATE_GOLDEN=1 cargo test -p cie-parsing --test golden`.

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{Language, RevisionId, TenantScope};
use cie_parsing::{
    ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact,
    conformance::assert_adapter_conformance,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

const SAMPLE: &str = r#"use crate::other::Thing;

pub mod other {
    pub struct Thing;
}

pub struct Widget {
    value: u64,
}

impl Widget {
    pub fn open(&self) -> u64 { self.value }
    fn helper(&self) {}
    pub(crate) fn internal(&self) {}
}

#[cfg(unix)]
pub fn device_num() -> u64 { 1 }
#[cfg(windows)]
pub fn device_num() -> u64 { 2 }

#[test]
fn opens_widget() { assert_eq!(Widget { value: 0 }.open(), 0); }
"#;

fn render() -> String {
    let tenant = derive_tenant_id("golden-tenant");
    let project = derive_project_id(&tenant, "golden-project");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("golden-rev"),
        "golden",
    );
    let hash = blake3::hash(SAMPLE.as_bytes()).to_hex().to_string();
    let source = SourceArtifact {
        id: derive_artifact_id(&project, "src/lib.rs", &hash),
        project_relative_path: "src/lib.rs".into(),
        content_hash: hash,
        bytes: SAMPLE.as_bytes().to_vec(),
        language: Language::rust(),
    };
    let adapter = RustAdapter::default();
    let report = assert_adapter_conformance(&adapter, &source, &ctx);
    assert!(!report.degraded, "golden sample must parse cleanly");
    let out = adapter.extract(&source, &ctx).expect("extract");
    assert!(!out.degraded, "{:?}", out.errors);

    let names: BTreeMap<_, _> = out
        .batch
        .entities
        .iter()
        .map(|e| (e.key.as_str().to_owned(), e.qualified_name.clone()))
        .collect();
    let mut lines = Vec::new();
    lines.push("ENTITIES".to_owned());
    for e in &out.batch.entities {
        lines.push(format!("{} {}", e.kind, e.qualified_name));
    }
    lines.push("RELATIONSHIPS".to_owned());
    let crates = Default::default();
    let found = cie_parsing::imports::connect(&out.imports, &out.batch.entities, &crates, &ctx);
    let mut relationships = [out.batch.relationships, found].concat();
    relationships.sort_by(|a, b| a.id.cmp(&b.id));
    for r in &relationships {
        let src = names
            .get(r.source.as_str())
            .map(String::as_str)
            .unwrap_or("?");
        let tgt = names
            .get(r.target.as_str())
            .map(String::as_str)
            .unwrap_or("?");
        lines.push(format!("{} {src} -> {tgt}", r.kind.as_str()));
    }
    lines.push(format!("EVIDENCE {}", out.batch.evidence.len()));
    for e in &out.batch.evidence {
        lines.push(format!("{:?} {}", e.method, e.static_grade.unwrap()));
    }
    format!("{}\n", lines.join("\n"))
}

#[test]
fn rust_adapter_matches_golden_snapshot() {
    let actual = render();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/rust_sample.txt");
    if std::env::var_os("CIE_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, &actual).expect("write golden");
        return;
    }
    let expected = std::fs::read_to_string(&path).expect("read golden snapshot");
    assert_eq!(actual, expected, "golden snapshot mismatch");
}
