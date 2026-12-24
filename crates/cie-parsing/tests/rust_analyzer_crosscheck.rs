//! Cross-checks the Rust adapter against independent sources:
//! - `rust-analyzer symbols` for function/method definitions, type definitions,
//!   and module items on each pinned benchmark source.
//! - tree-sitter node walk for `function_item`/`function_signature_item` spans.
//!
//! `rust-analyzer symbols` reports trait required signatures as `Method`; the
//! adapter intentionally emits definitions only, so symbols whose name start
//! falls inside a `function_signature_item` are reported as excluded declarations.
//! Out-of-line `mod foo;` declarations are checked as emitted Module entities
//! (path-convention mapping at Structural grade; file-content resolution stays Phase 3).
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

fn node_ranges(source: &SourceArtifact, kinds: &[&str]) -> ByteRanges {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .expect("tree-sitter rust");
    let tree = parser.parse(&source.bytes, None).expect("parse");
    let mut stack = vec![tree.root_node()];
    let mut out = Vec::new();
    while let Some(node) = stack.pop() {
        if kinds.contains(&node.kind()) {
            out.push((node.start_byte(), node.end_byte()));
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    out.sort();
    out
}

#[test]
fn adapter_covers_ra_functions_types_and_modules() {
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

    let mut ts_fn_defs = 0usize;
    let mut ts_fn_decls = 0usize;
    let mut ra_fn_defs = 0usize;
    let mut ra_fn_decls = 0usize;
    let mut ra_types = 0usize;
    let mut ra_modules = 0usize;
    let mut unmatched = Vec::new();
    let mut mismatched_names = Vec::new();

    for source in &sources {
        let out = adapter.extract(source, &ctx).expect("extract");
        assert!(
            !out.degraded,
            "{}: {:?}",
            source.project_relative_path, out.errors
        );

        let fn_defs = node_ranges(source, &["function_item"]);
        let fn_decls = node_ranges(source, &["function_signature_item"]);
        let type_ranges = node_ranges(
            source,
            &[
                "struct_item",
                "enum_item",
                "trait_item",
                "union_item",
                "type_item",
            ],
        );
        let mod_ranges = node_ranges(source, &["mod_item"]);
        ts_fn_defs += fn_defs.len();
        ts_fn_decls += fn_decls.len();

        let emitted_fns: Vec<(usize, usize, String)> = out
            .batch
            .entities
            .iter()
            .filter(|e| matches!(e.kind, EntityKind::Function | EntityKind::Test))
            .filter_map(|e| {
                let s = e.location.as_ref()?;
                if s.artifact_id != source.id {
                    return None;
                }
                Some((
                    s.start_byte as usize,
                    s.end_byte as usize,
                    e.qualified_name.clone(),
                ))
            })
            .collect();
        let emitted_types: Vec<(usize, usize, String)> = out
            .batch
            .entities
            .iter()
            .filter(|e| matches!(e.kind, EntityKind::Type))
            .filter_map(|e| {
                let s = e.location.as_ref()?;
                if s.artifact_id != source.id {
                    return None;
                }
                Some((
                    s.start_byte as usize,
                    s.end_byte as usize,
                    e.qualified_name.clone(),
                ))
            })
            .collect();
        let emitted_mods: Vec<(usize, usize, String)> = out
            .batch
            .entities
            .iter()
            .filter(|e| matches!(e.kind, EntityKind::Module))
            .filter_map(|e| {
                let s = e.location.as_ref()?;
                if s.artifact_id != source.id {
                    return None;
                }
                Some((
                    s.start_byte as usize,
                    s.end_byte as usize,
                    e.qualified_name.clone(),
                ))
            })
            .collect();

        for (start, end) in &fn_defs {
            if !emitted_fns.iter().any(|(s, e, _)| s == start && e == end) {
                unmatched.push(format!(
                    "{}: fn@{start}..{end}",
                    source.project_relative_path
                ));
            }
        }
        for (start, end, name) in &emitted_fns {
            if !fn_defs.contains(&(*start, *end)) {
                unmatched.push(format!(
                    "{}: emitted fn {name}@{start}..{end} has no function_item",
                    source.project_relative_path
                ));
            }
        }
        for (start, end) in &type_ranges {
            if !emitted_types.iter().any(|(s, e, _)| s == start && e == end) {
                unmatched.push(format!(
                    "{}: type@{start}..{end}",
                    source.project_relative_path
                ));
            }
        }
        // module_item ranges: each mod_item should produce a module entity (inline or out-of-line declaration).
        for (start, end) in &mod_ranges {
            if !emitted_mods.iter().any(|(s, e, _)| s == start && e == end) {
                unmatched.push(format!(
                    "{}: mod@{start}..{end}",
                    source.project_relative_path
                ));
            }
        }

        let mut child = Command::new(&ra)
            .arg("symbols")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn rust-analyzer symbols");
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
            match sym.kind.as_str() {
                "Function" | "Method" => {
                    let in_decl = fn_decls
                        .iter()
                        .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
                    if in_decl {
                        ra_fn_decls += 1;
                        continue;
                    }
                    let in_def = fn_defs
                        .iter()
                        .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
                    if !in_def {
                        unmatched.push(format!(
                            "{}: RA {} '{}' @{} no function_item",
                            source.project_relative_path, sym.kind, sym.label, sym.name_start
                        ));
                        continue;
                    }
                    ra_fn_defs += 1;
                    let covering: Vec<&str> = emitted_fns
                        .iter()
                        .filter(|(s, e, _)| sym.name_start >= *s && sym.name_start < *e)
                        .map(|(_, _, n)| n.as_str())
                        .collect();
                    if !covering
                        .iter()
                        .any(|name| name.split("::").any(|seg| seg == sym.label))
                    {
                        mismatched_names.push(format!(
                            "{}: RA fn '{}' @{} vs {:?}",
                            source.project_relative_path, sym.label, sym.name_start, covering
                        ));
                    }
                }
                "Struct" | "Enum" | "Trait" | "TypeAlias" | "Union" => {
                    let in_type = type_ranges
                        .iter()
                        .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
                    if !in_type {
                        unmatched.push(format!(
                            "{}: RA type '{}' @{} no type item",
                            source.project_relative_path, sym.label, sym.name_start
                        ));
                        continue;
                    }
                    ra_types += 1;
                    let covering: Vec<&str> = emitted_types
                        .iter()
                        .filter(|(s, e, _)| sym.name_start >= *s && sym.name_start < *e)
                        .map(|(_, _, n)| n.as_str())
                        .collect();
                    if !covering
                        .iter()
                        .any(|name| name.split("::").any(|seg| seg == sym.label))
                    {
                        mismatched_names.push(format!(
                            "{}: RA type '{}' @{} vs {:?}",
                            source.project_relative_path, sym.label, sym.name_start, covering
                        ));
                    }
                }
                "Module" => {
                    // Inline or out-of-line `mod_item` in this file.
                    let in_mod = mod_ranges
                        .iter()
                        .any(|(s, e)| sym.name_start >= *s && sym.name_start < *e);
                    if !in_mod {
                        continue;
                    } // file-level module is represented by file path, not a mod_item
                    ra_modules += 1;
                    let covering: Vec<&str> = emitted_mods
                        .iter()
                        .filter(|(s, e, _)| sym.name_start >= *s && sym.name_start < *e)
                        .map(|(_, _, n)| n.as_str())
                        .collect();
                    if !covering
                        .iter()
                        .any(|name| name.split("::").any(|seg| seg == sym.label))
                    {
                        mismatched_names.push(format!(
                            "{}: RA mod '{}' @{} vs {:?}",
                            source.project_relative_path, sym.label, sym.name_start, covering
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    eprintln!(
        "rust-analyzer cross-check: sources={} ts_fn_defs={} ts_fn_decls={} ra_fn_defs={} ra_fn_decls_excluded={} ra_types={} ra_modules={} unmatched={} name_mismatches={}",
        sources.len(),
        ts_fn_defs,
        ts_fn_decls,
        ra_fn_defs,
        ra_fn_decls,
        ra_types,
        ra_modules,
        unmatched.len(),
        mismatched_names.len()
    );
    assert_eq!(
        ts_fn_defs, ra_fn_defs,
        "tree-sitter and rust-analyzer must agree on function/method definitions"
    );
    assert!(unmatched.is_empty(), "unmatched: {unmatched:?}");
    assert!(
        mismatched_names.is_empty(),
        "name mismatches: {mismatched_names:?}"
    );
}
