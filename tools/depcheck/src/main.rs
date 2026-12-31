#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail};
use cargo_metadata::{DependencyKind, MetadataCommand};
use clap::Parser;
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "depcheck", about = "Enforce CIE crate dependency direction")]
struct Args {
    /// Path to workspace Cargo.toml
    #[arg(long, default_value = "Cargo.toml")]
    manifest_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Foundation = 0,
    Provenance = 1,
    Producers = 2,
    Derivation = 3,
    Persistence = 4,
    SyncQuery = 5,
    Entry = 6,
    Adapter = 7, // adapters implement crate-owned traits; only composition roots use them
    CompositionRoot = 8, // programs that choose the adapters and wire them at startup
    Tooling = 9, // tools like depcheck; not allowed as dep target by crates
}

impl Layer {
    fn name(self) -> &'static str {
        match self {
            Layer::Foundation => "Foundation",
            Layer::Provenance => "Provenance",
            Layer::Producers => "Producers",
            Layer::Derivation => "Derivation",
            Layer::Persistence => "Persistence",
            Layer::SyncQuery => "Sync+Query",
            Layer::Entry => "Entry",
            Layer::Adapter => "Adapter",
            Layer::CompositionRoot => "Composition root",
            Layer::Tooling => "Tooling",
        }
    }
}

fn layer_for(crate_name: &str) -> Option<Layer> {
    Some(match crate_name {
        "cie-core" => Layer::Foundation,
        "cie-evidence" => Layer::Provenance,
        "cie-ingestion" | "cie-parsing" | "cie-semantic" | "cie-documents" => Layer::Producers,
        "cie-entities" | "cie-relationships" => Layer::Derivation,
        "cie-graph" | "cie-indexing" => Layer::Persistence,
        "cie-retrieval" | "cie-sync" => Layer::SyncQuery,
        "cie-sdk" => Layer::Entry,
        // `cie-graph-integration` holds only tests and an example of the whole chain (RFC 0003).
        "cie-api" | "cie-worker" | "cie-graph-integration" => Layer::CompositionRoot,
        "cie-local-blob-store" | "cie-local-embeddings" | "cie-sqlite-store" => Layer::Adapter,
        "depcheck" => Layer::Tooling,
        _ => return None,
    })
}

/// Returns allowed dependency layers for a given source layer.
fn allowed_downward_deps(from: Layer) -> BTreeSet<Layer> {
    use Layer::*;
    let mut allowed = BTreeSet::new();
    // A crate may depend only on layers below it. Same-layer deps are forbidden
    // (except not applicable; no rule allows same layer), per AGENTS.md.
    match from {
        Foundation => {}
        Provenance => {
            allowed.insert(Foundation);
        }
        Producers => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
        }
        Derivation => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
        }
        Persistence => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
            allowed.insert(Derivation);
        }
        SyncQuery => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
            allowed.insert(Derivation);
            allowed.insert(Persistence);
        }
        Entry => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
            allowed.insert(Derivation);
            allowed.insert(Persistence);
            allowed.insert(SyncQuery);
        }
        Adapter => {
            // Adapters may use any crate-owned trait, but only a composition root is
            // allowed to depend on them.
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
            allowed.insert(Derivation);
            allowed.insert(Persistence);
            allowed.insert(SyncQuery);
            allowed.insert(Entry);
        }
        CompositionRoot => {
            allowed.insert(Foundation);
            allowed.insert(Provenance);
            allowed.insert(Producers);
            allowed.insert(Derivation);
            allowed.insert(Persistence);
            allowed.insert(SyncQuery);
            allowed.insert(Entry);
            allowed.insert(Adapter);
        }
        Tooling => {
            // tooling must not be depended on; it may depend on nothing in-workspace.
        }
    }
    allowed
}

fn is_workspace_crate(name: &str, workspace_names: &BTreeSet<String>) -> bool {
    workspace_names.contains(name)
}

pub fn check_workspace(metadata: &cargo_metadata::Metadata) -> Result<Vec<String>> {
    let workspace_names: BTreeSet<String> = metadata
        .workspace_packages()
        .iter()
        .map(|p| p.name.clone())
        .collect();

    let mut violations = Vec::new();

    for pkg in metadata.workspace_packages() {
        let Some(from_layer) = layer_for(&pkg.name) else {
            // Unknown workspace crate - flag it so new crates can't bypass rules.
            violations.push(format!(
                "crate '{}' is in workspace but has no assigned layer in depcheck",
                pkg.name
            ));
            continue;
        };

        for dep in &pkg.dependencies {
            if !is_workspace_crate(&dep.name, &workspace_names) {
                continue;
            }
            // Only normal + build deps count for direction; dev-deps are allowed to
            // cross layers for tests but we still prefer discipline. We'll flag them too
            // except dev-deps on lower layers are fine; same rule applies.
            let _kind = match dep.kind {
                DependencyKind::Normal | DependencyKind::Build | DependencyKind::Development => {
                    dep.kind
                }
                _ => dep.kind,
            };

            let Some(to_layer) = layer_for(&dep.name) else {
                violations.push(format!(
                    "{} ({}) depends on workspace crate '{}' which has no assigned layer",
                    pkg.name,
                    from_layer.name(),
                    dep.name
                ));
                continue;
            };

            // Disallow depending on tooling.
            if to_layer == Layer::Tooling {
                violations.push(format!(
                    "{} ({}) must not depend on tooling crate {}",
                    pkg.name,
                    from_layer.name(),
                    dep.name
                ));
                continue;
            }

            if from_layer == Layer::Tooling {
                // Tooling should not depend on workspace crates.
                violations.push(format!(
                    "tooling crate {} must not depend on workspace crate {}",
                    pkg.name, dep.name
                ));
                continue;
            }

            if to_layer == from_layer {
                violations.push(format!(
                    "{} ({}) depends on {} ({}) but same-layer dependencies are forbidden",
                    pkg.name,
                    from_layer.name(),
                    dep.name,
                    to_layer.name()
                ));
                continue;
            }

            let allowed = allowed_downward_deps(from_layer);
            if !allowed.contains(&to_layer) {
                violations.push(format!(
                    "{} ({}) depends on {} ({}) which violates downward-only dependency rule",
                    pkg.name,
                    from_layer.name(),
                    dep.name,
                    to_layer.name()
                ));
            }
        }
    }

    // Extra rule: no crate imports an adapter (adapters/ are not workspace crates now,
    // but guard against future additions named adapter-* or under adapters path).
    for pkg in metadata.workspace_packages() {
        for dep in &pkg.dependencies {
            if dep.name.starts_with("adapter-") || dep.name.contains("_adapter") {
                violations.push(format!(
                    "{} must not depend on adapter crate {}",
                    pkg.name, dep.name
                ));
            }
        }
    }

    // Deterministic output.
    violations.sort();
    violations.dedup();
    Ok(violations)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let metadata = MetadataCommand::new()
        .manifest_path(&args.manifest_path)
        .no_deps()
        .exec()
        .context("failed to run cargo metadata")?;

    let violations = check_workspace(&metadata)?;
    if violations.is_empty() {
        println!(
            "depcheck: ok ({} workspace crates)",
            metadata.workspace_packages().len()
        );
        return Ok(());
    }

    eprintln!("depcheck: dependency direction violations found:");
    for v in &violations {
        eprintln!("  - {v}");
    }
    bail!("{} violation(s)", violations.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(s: &str) -> Layer {
        layer_for(s).expect("known crate")
    }

    #[test]
    fn known_layers_match_plan() {
        assert_eq!(layer("cie-core"), Layer::Foundation);
        assert_eq!(layer("cie-evidence"), Layer::Provenance);
        assert_eq!(layer("cie-ingestion"), Layer::Producers);
        assert_eq!(layer("cie-parsing"), Layer::Producers);
        assert_eq!(layer("cie-semantic"), Layer::Producers);
        assert_eq!(layer("cie-documents"), Layer::Producers);
        assert_eq!(layer("cie-entities"), Layer::Derivation);
        assert_eq!(layer("cie-relationships"), Layer::Derivation);
        assert_eq!(layer("cie-graph"), Layer::Persistence);
        assert_eq!(layer("cie-indexing"), Layer::Persistence);
        assert_eq!(layer("cie-retrieval"), Layer::SyncQuery);
        assert_eq!(layer("cie-sync"), Layer::SyncQuery);
        assert_eq!(layer("cie-sdk"), Layer::Entry);
        assert_eq!(layer("cie-api"), Layer::CompositionRoot);
        assert_eq!(layer("cie-worker"), Layer::CompositionRoot);
        assert_eq!(layer("cie-local-blob-store"), Layer::Adapter);
    }

    #[test]
    fn only_composition_roots_use_adapters() {
        assert_eq!(layer("cie-local-blob-store"), Layer::Adapter);
        assert_eq!(layer("cie-local-embeddings"), Layer::Adapter);
        assert_eq!(layer("cie-sqlite-store"), Layer::Adapter);
        assert_eq!(layer("cie-graph-integration"), Layer::CompositionRoot);
        assert!(allowed_downward_deps(Layer::CompositionRoot).contains(&Layer::Adapter));
        for from in [
            Layer::Foundation,
            Layer::Provenance,
            Layer::Producers,
            Layer::Derivation,
            Layer::Persistence,
            Layer::SyncQuery,
            Layer::Entry,
            Layer::Adapter,
            Layer::Tooling,
        ] {
            assert!(!allowed_downward_deps(from).contains(&Layer::Adapter));
            assert!(!allowed_downward_deps(from).contains(&Layer::CompositionRoot));
        }
        // Adapters may depend downward on the crate that owns the trait.
        assert!(allowed_downward_deps(Layer::Adapter).contains(&Layer::Producers));
    }

    #[test]
    fn downward_only_rules() {
        // core cannot depend on anything
        assert!(allowed_downward_deps(Layer::Foundation).is_empty());
        // evidence only on core
        let p = allowed_downward_deps(Layer::Provenance);
        assert!(p.contains(&Layer::Foundation));
        assert!(!p.contains(&Layer::Producers));
        // producers cannot depend on derivation/persistence/query/entry
        let prod = allowed_downward_deps(Layer::Producers);
        assert!(prod.contains(&Layer::Foundation));
        assert!(prod.contains(&Layer::Provenance));
        assert!(!prod.contains(&Layer::Derivation));
        // retrieval cannot depend on entry
        let q = allowed_downward_deps(Layer::SyncQuery);
        assert!(q.contains(&Layer::Persistence));
        assert!(!q.contains(&Layer::Entry));
    }

    #[test]
    fn detects_bad_dependency_direction() {
        // Simulate the rule: a Producers-layer crate depending on Persistence is bad.
        let from = Layer::Producers;
        let to = Layer::Persistence;
        let allowed = allowed_downward_deps(from);
        assert!(
            !allowed.contains(&to),
            "producers must not depend on persistence"
        );
    }
}
