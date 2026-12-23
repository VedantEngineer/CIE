//! Deterministic parser fuzz / stress harness (no cargo-fuzz or LLVM required).
//!
//! Run with `cargo test -p cie-parsing --test fuzz -- --nocapture`.
//! Optional environment variables:
//! - `CIE_FUZZ_ITERS` (default 250): number of mutated inputs
//! - `CIE_FUZZ_SEED`  (default 0xC1E2026): PRNG seed for reproducibility

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{EvidenceGrade, Language, RevisionId, TenantScope};
use cie_parsing::{
    AdapterError, ExtractionContext, LanguageAdapter, ParseLimits, RustAdapter, SourceArtifact,
    conformance::assert_adapter_conformance,
};
use std::path::PathBuf;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn context() -> ExtractionContext {
    let tenant = derive_tenant_id("fuzz-tenant");
    let project = derive_project_id(&tenant, "fuzz-project");
    ExtractionContext::new(
        TenantScope::new(tenant, project),
        RevisionId::from_raw("fuzz-rev"),
        "fuzzcrate",
    )
}

fn seed_corpus() -> Vec<Vec<u8>> {
    let mut corpus: Vec<Vec<u8>> = vec![
        b"pub fn f() {}".to_vec(),
        b"pub struct S; impl S { pub fn m(&self) {} }".to_vec(),
        b"use crate::a::b; #[cfg(unix)] pub fn g() {}".to_vec(),
        b"#[test] fn t() { assert!(true); }".to_vec(),
        b"pub mod a { pub enum E { A, B } }".to_vec(),
        "pub fn ünicode() -> &'static str { \"λ\" }"
            .as_bytes()
            .to_vec(),
        vec![0xff, 0xfe, 0x00, 0x01, b'}'],
        Vec::new(),
        b"(".repeat(400),
        b"pub fn ".repeat(100),
    ];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir/src");
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                if let Ok(bytes) = std::fs::read(path) {
                    corpus.push(bytes);
                }
            }
        }
    }
    corpus
}

fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    let edits = 1 + rng.below(12);
    for _ in 0..edits {
        match rng.below(6) {
            0 if !bytes.is_empty() => {
                let i = rng.below(bytes.len());
                bytes[i] ^= 1 << rng.below(8);
            }
            1 if !bytes.is_empty() => {
                let i = rng.below(bytes.len());
                bytes.remove(i);
            }
            2 => {
                let i = rng.below(bytes.len() + 1);
                let insert = match rng.below(5) {
                    0 => b"{".to_vec(),
                    1 => b"}".to_vec(),
                    2 => b"pub fn ".to_vec(),
                    3 => vec![0xff, 0xfe],
                    _ => "// \u{1F600}\n".as_bytes().to_vec(),
                };
                bytes.splice(i..i, insert);
            }
            3 => {
                let i = rng.below(bytes.len() + 1);
                bytes.truncate(i);
            }
            4 if !bytes.is_empty() => {
                let start = rng.below(bytes.len());
                let end = start + rng.below(bytes.len() - start + 1);
                let chunk = bytes[start..end].to_vec();
                let insert_at = rng.below(bytes.len() + 1);
                bytes.splice(insert_at..insert_at, chunk);
            }
            _ => {
                bytes.extend(b"\n#[cfg(unix)] pub struct Duplicated;");
            }
        }
        if bytes.len() > 128 * 1024 {
            bytes.truncate(128 * 1024);
        }
    }
    bytes
}

fn artifact(ctx: &ExtractionContext, index: usize, bytes: &[u8]) -> SourceArtifact {
    let path = format!("src/fuzz_{index}.rs");
    let hash = blake3::hash(bytes).to_hex().to_string();
    let id = derive_artifact_id(&ctx.scope.project_id, &path, &hash);
    SourceArtifact {
        id,
        project_relative_path: path,
        content_hash: hash,
        bytes: bytes.to_vec(),
        language: Language::rust(),
    }
}

fn iterations() -> usize {
    std::env::var("CIE_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(250)
        .min(100_000)
}

fn seed() -> u64 {
    std::env::var("CIE_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0x0C1E_2026)
}

#[test]
fn parser_never_panics_and_is_deterministic_on_mutated_inputs() {
    let ctx = context();
    let adapter = RustAdapter::default();
    let corpus = seed_corpus();
    let mut rng = Rng(seed());
    let mut degraded = 0usize;
    let mut clean = 0usize;

    // Corpus itself must be covered first.
    for (i, bytes) in corpus.iter().enumerate() {
        let source = artifact(&ctx, i, bytes);
        assert_adapter_conformance(&adapter, &source, &ctx);
    }

    for i in 0..iterations() {
        let parent = &corpus[rng.below(corpus.len())];
        let bytes = mutate(&mut rng, parent);
        let source = artifact(&ctx, i, &bytes);
        let report = assert_adapter_conformance(&adapter, &source, &ctx);
        if report.degraded {
            degraded += 1;
        } else {
            clean += 1;
        }
    }

    eprintln!(
        "fuzz: seed={:#x} corpus={} iterations={} clean={} degraded={}",
        seed(),
        corpus.len(),
        iterations(),
        clean,
        degraded
    );
}

#[test]
fn parser_limits_are_enforced_on_stress_inputs() {
    let ctx = context();
    let big = "pub fn f() {}\n".repeat(2_000);
    let source = artifact(&ctx, 0, big.as_bytes());

    let too_small = RustAdapter::new(ParseLimits {
        max_bytes: 64,
        ..ParseLimits::default()
    });
    assert!(matches!(
        too_small.extract(&source, &ctx),
        Err(AdapterError::SizeLimit { .. })
    ));

    let no_time = RustAdapter::new(ParseLimits {
        max_time_ms: 0,
        ..ParseLimits::default()
    });
    assert!(matches!(
        no_time.extract(&source, &ctx),
        Err(AdapterError::TimeLimit { .. }) | Ok(_)
    ));

    let tiny_budget = RustAdapter::new(ParseLimits {
        max_nodes: 5,
        ..ParseLimits::default()
    });
    let out = tiny_budget.extract(&source, &ctx).expect("degraded parse");
    assert!(out.degraded);
    assert!(!out.errors.is_empty());
    assert!(out.stats.nodes_visited <= 6);

    let nested = artifact(
        &ctx,
        2,
        b"pub mod outer { pub mod inner { pub fn f() {} } }",
    );
    let shallow = RustAdapter::new(ParseLimits {
        max_depth: 0,
        ..ParseLimits::default()
    });
    let out = shallow.extract(&nested, &ctx).expect("degraded parse");
    assert!(out.degraded);

    let invalid_utf8 = artifact(&ctx, 1, &[0xff, 0xfe]);
    assert!(matches!(
        RustAdapter::default().extract(&invalid_utf8, &ctx),
        Err(AdapterError::InvalidUtf8(_))
    ));
    assert!(
        RustAdapter::default()
            .id()
            .name
            .contains("cie-rust-tree-sitter")
    );
    assert_eq!(
        RustAdapter::default().max_grade(),
        EvidenceGrade::Structural
    );
}
