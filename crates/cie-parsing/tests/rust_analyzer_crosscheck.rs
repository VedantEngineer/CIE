//! Cross-checks the Rust adapter's function/method definitions against an
//! independent symbol listing from `rust-analyzer symbols`, plus a tree-sitter
//! walk of every `function_item` in the pinned benchmark sources.
//!
//! `rust-analyzer symbols` reports trait required signatures as `Method`; the
//! adapter intentionally emits definitions only, so symbols whose name start
//! falls inside a `function_signature_item` are reported as excluded declarations.
//!
//! Run locally with `cargo test -p cie-parsing --test rust_analyzer_crosscheck`.

use cie_core::ids::{derive_artifact_id, derive_project_id, derive_tenant_id};
use cie_core::{EntityKind, Language, RevisionId, TenantScope};
use cie_parsing::{ExtractionContext, LanguageAdapter, RustAdapter, SourceArtifact};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
struct RaSymbol {
    label: String,
    name_start: usize,
    kind: String,
}

fn parse_ra_symbols(output: &str) -> Vec<RaSymbol> {
    let mut out = Vec::new();
    for line in output.lines() {
        let Some(rest) = line.strip_prefix("StructureNode {") else {
            continue;
        };
        let Some(label) = extract_quoted(rest, "label:") else {
            continue;
        };
        let Some(range) = extract_between(rest, "navigation_range:", ',') else {
            continue;
        };
        let Some((start, _)) = range.split_once("..") else {
            continue;
        };
        let Ok(name_start) = start.trim().parse::<usize>() else {
            continue;
        };
        let kind = extract_between(rest, "kind: SymbolKind(", ')')
            .unwrap_or_default()
            .to_owned();
        out.push(RaSymbol {
            label,
            name_start,
            kind,
        });
    }
    out
}

fn extract_quoted(text: &str, key: &str) -> Option<String> {
    let after = text.split_once(key)?.1.trim_start();
    let rest = after.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn extract_between<'a>(text: &'a str, key: &str, terminator: char) -> Option<&'a str> {
    let after = text.split_once(key)?.1.trim_start();
    let end = after.find(terminator)?;
    Some(after[..end].trim())
}

fn collect_sources(root: &Path, project: &cie_core::ProjectId) -> Vec<SourceArtifact> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in walkdir::WalkDir::new(root.join("src")) {
        let entry = entry.expect("walk");
        if entry.file_type().is_file()
            && entry.path().extension().and_then(|s| s.to_str()) == Some("rs")
        {
            paths.push(entry.path().to_path_buf());
        }
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(root)
                .expect("strip")
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = std::fs::read(&path).expect("read");
            let hash = blake3::hash(&bytes).to_hex().to_string();
            SourceArtifact {
                id: derive_artifact_id(project, &relative, &hash),
                project_relative_path: relative,
                content_hash: hash,
                bytes,
                language: Language::rust(),
            }
        })
        .collect()
}

type ByteRanges = Vec<(usize, usize)>;

fn function_ranges(source: &SourceArtifact) -> (ByteRanges, ByteRanges) {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .expect("tree-sitter rust");
    let tree = parser.parse(&source.bytes, None).expect("parse");
    let mut stack = vec![tree.root_node()];
    let mut definitions = Vec::new();
    let mut declarations = Vec::new();
    while let Some(node) = stack.pop() {
        match node.kind() {
            "function_item" => definitions.push((node.start_byte(), node.end_byte())),
            "function_signature_item" => declarations.push((node.start_byte(), node.end_byte())),
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    definitions.sort();
    declarations.sort();
    (definitions, declarations)
}

#[test]
fn adapter_covers_all_function_definitions_and_independent_ra_symbols() {
    let ra = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    let ra_available = Command::new(&ra)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ra_available {
        eprintln!(
            "skipping rust-analyzer cross-check: `{ra}` not available (install with `rustup component add rust-analyzer`)"
        );
        return;
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let tenant = derive_tenant_id("bench-tenant");
    let project = derive_project_id(&tenant, "walkdir-bench");
    let ctx = ExtractionContext::new(
        TenantScope::new(tenant, project.clone()),
        RevisionId::from_raw("bench-rev-1"),
        "walkdir",
    );
    let adapter = RustAdapter::default();
    let sources = collect_sources(&root, &project);

    let mut ts_defs = 0usize;
    let mut ts_decls = 0usize;
    let mut ra_defs = 0usize;
    let mut ra_decls = 0usize;
    let mut unmatched = Vec::new();
    let mut mismatched_names = Vec::new();

    for source in &sources {
        let out = adapter.extract(source, &ctx).expect("extract");
        assert!(
            !out.degraded,
            "{}: {:?}",
            source.project_relative_path, out.errors
        );
        let (definitions, declarations) = function_ranges(source);
        ts_defs += definitions.len();
        ts_decls += declarations.len();

        let emitted: Vec<(usize, usize, String)> = out
            .batch
            .entities
            .iter()
            .filter(|e| matches!(e.kind, EntityKind::Function | EntityKind::Test))
            .filter_map(|e| {
                let span = e.location.as_ref()?;
                if span.artifact_id != source.id {
                    return None;
                }
                Some((
                    span.start_byte as usize,
                    span.end_byte as usize,
                    e.qualified_name.clone(),
                ))
            })
            .collect();
        // Each tree-sitter `function_item` definition must have an emitted
        // entity with an identical byte span.
        for (start, end) in &definitions {
            if !emitted.iter().any(|(s, e, _)| s == start && e == end) {
                unmatched.push(format!(
                    "{}: tree-sitter fn@{start}..{end}",
                    source.project_relative_path
                ));
            }
        }
        // Conversely, no emitted function may lack a `function_item` definition.
        for (start, end, name) in &emitted {
            if !definitions.contains(&(*start, *end)) {
                unmatched.push(format!(
                    "{}: emitted {name}@{start}..{end} has no function_item",
                    source.project_relative_path
                ));
            }
        }

        // Independent cross-check: rust-analyzer symbol listing.
        let mut child = Command::new(&ra)
            .arg("symbols")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn rust-analyzer symbols");
        // Write source bytes directly to the child stdin (avoid shell encoding issues).
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(&source.bytes).expect("write stdin");
        }
        let output = child.wait_with_output().expect("wait rust-analyzer");
        assert!(
            output.status.success(),
            "rust-analyzer symbols failed on {}",
            source.project_relative_path
        );
        let symbols = parse_ra_symbols(&String::from_utf8_lossy(&output.stdout));
        for sym in &symbols {
            if !matches!(sym.kind.as_str(), "Function" | "Method") {
                continue;
            }
            let in_decl = declarations
                .iter()
                .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
            if in_decl {
                ra_decls += 1;
                continue;
            }
            let in_def = definitions
                .iter()
                .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
            if !in_def {
                unmatched.push(format!(
                    "{}: rust-analyzer {} '{}' @{} matches no function_item",
                    source.project_relative_path, sym.kind, sym.label, sym.name_start
                ));
                continue;
            }
            ra_defs += 1;
            let covering: Vec<&str> = emitted
                .iter()
                .filter(|(s, e, _)| sym.name_start >= *s && sym.name_start < *e)
                .map(|(_, _, name)| name.as_str())
                .collect();
            // Adapter may append a stable cfg/occurrence suffix for
            // disambiguation (e.g. `device_num::unix`). Accept any emitted
            // name whose final base segment matches the rust-analyzer label.
            let matches_label = covering.iter().any(|name| {
                let segments: Vec<&str> = name.split("::").collect();
                segments.iter().any(|seg| *seg == sym.label)
            });
            if !matches_label {
                mismatched_names.push(format!(
                    "{}: rust-analyzer '{}' @{} vs emitted {:?}",
                    source.project_relative_path, sym.label, sym.name_start, covering
                ));
            }
        }
    }

    eprintln!(
        "rust-analyzer cross-check: sources={} tree_sitter_defs={} tree_sitter_decls={} \
         rust_analyzer_defs={} rust_analyzer_decls_excluded={} unmatched={} name_mismatches={}",
        sources.len(),
        ts_defs,
        ts_decls,
        ra_defs,
        ra_decls,
        unmatched.len(),
        mismatched_names.len()
    );
    assert_eq!(
        ts_defs, ra_defs,
        "tree-sitter and rust-analyzer must agree on function/method definitions"
    );
    assert!(unmatched.is_empty(), "unmatched definitions: {unmatched:?}");
    assert!(
        mismatched_names.is_empty(),
        "name mismatches: {mismatched_names:?}"
    );
}
