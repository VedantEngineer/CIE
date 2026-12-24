#![no_main]

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{Language, RevisionId, TenantScope};
use cie_parsing::{ExtractionContext, LanguageAdapter, ParseLimits, RustAdapter, SourceArtifact};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let tenant = derive_tenant_id("fuzz-tenant");
    let project = derive_project_id(&tenant, "fuzz-project");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("fuzz-rev"),
        "fuzz",
    );
    let hash = blake3::hash(data).to_hex().to_string();
    let source = SourceArtifact {
        id: derive_artifact_id(&project, "src/lib.rs", &hash),
        project_relative_path: "src/lib.rs".into(),
        content_hash: hash,
        bytes: data.to_vec(),
        language: Language::rust(),
    };
    let limits = ParseLimits {
        max_bytes: 256 * 1024,
        max_time_ms: 250,
        max_nodes: 100_000,
        max_depth: 256,
    };
    let adapter = RustAdapter::new(limits);
    let _ = cie_parsing::conformance::assert_adapter_conformance(&adapter, &source, &ctx);
});
