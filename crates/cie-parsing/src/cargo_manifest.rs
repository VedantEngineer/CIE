//! Reads `Cargo.toml` and `Cargo.lock` into `Package` and `ExternalDependency`
//! entities with `DEPENDS_ON` relationships at `Declared` grade (ADR 0016).

use crate::ExtractionContext;
use cie_core::ids::{
    canonical_evidence_ref, derive_entity_key, derive_evidence_id, derive_relationship_id,
};
use cie_core::{
    ArtifactId, Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceMethod,
    EvidenceRef, ExtractionBatch, ProducerRef, Relationship, RelationshipKind, RevisionRange,
    SymbolId,
};
use std::collections::{BTreeMap, BTreeSet};
use toml::{Table, Value};

pub const CARGO_MANIFEST_PRODUCER: &str = "cie-cargo-manifest";
/// Manifests are small; anything larger is not worth parsing.
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub id: ArtifactId,
    /// Project-relative, `/`-separated, ending in `Cargo.toml`.
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManifestOutput {
    pub batch: ExtractionBatch,
    /// Files or dependencies that could not be read, with the reason.
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoPackage {
    /// Package directory, empty for the project root.
    pub directory: String,
    pub name: String,
    /// Name used in Rust paths: `[lib] name`, else the package name with `_`.
    pub crate_name: String,
}

pub fn producer() -> ProducerRef {
    ProducerRef::new(CARGO_MANIFEST_PRODUCER, env!("CARGO_PKG_VERSION"))
}

fn parse(path: &str, text: &str) -> Result<Table, String> {
    if text.len() > MAX_MANIFEST_BYTES {
        return Err(format!("{path}: larger than {MAX_MANIFEST_BYTES} bytes"));
    }
    text.parse::<Table>()
        .map_err(|e| format!("{path}: {}", e.message()))
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Resolves `relative` against `base`; `None` when it leaves the project.
fn join(base: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn package(path: &str, manifest: &Table) -> Option<CargoPackage> {
    let name = manifest.get("package")?.get("name")?.as_str()?;
    let lib = manifest
        .get("lib")
        .and_then(|lib| lib.get("name"))
        .and_then(Value::as_str);
    Some(CargoPackage {
        directory: directory(path).to_owned(),
        name: name.to_owned(),
        crate_name: lib.unwrap_or(name).replace('-', "_"),
    })
}

/// Packages declared by the given manifests, for `ExtractionContext::with_package`.
/// Unreadable manifests are skipped; `extract_manifests` reports them.
pub fn cargo_packages(manifests: &[ManifestFile]) -> Vec<CargoPackage> {
    let mut out: Vec<_> = manifests
        .iter()
        .filter_map(|m| package(&m.path, &parse(&m.path, &m.text).ok()?))
        .collect();
    out.sort_by(|a, b| a.directory.cmp(&b.directory));
    out
}

/// One declared dependency.
struct Dependency<'a> {
    /// Manifest table, for example `dev-dependencies` or
    /// `target.'cfg(windows)'.dependencies`.
    section: String,
    alias: &'a str,
    spec: &'a Value,
}

const SECTIONS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

fn dependencies(manifest: &Table) -> Vec<Dependency<'_>> {
    fn add<'a>(prefix: &str, table: &'a Table, out: &mut Vec<Dependency<'a>>) {
        for section in SECTIONS {
            let Some(entries) = table.get(section).and_then(Value::as_table) else {
                continue;
            };
            out.extend(entries.iter().map(|(alias, spec)| Dependency {
                section: format!("{prefix}{section}"),
                alias,
                spec,
            }));
        }
    }
    let mut out = Vec::new();
    add("", manifest, &mut out);
    if let Some(targets) = manifest.get("target").and_then(Value::as_table) {
        for (target, table) in targets {
            if let Some(table) = table.as_table() {
                add(&format!("target.'{target}'."), table, &mut out);
            }
        }
    }
    out
}

/// Resolved versions by package name, and per package its dependency versions.
#[derive(Default)]
struct Lock {
    versions: BTreeMap<String, BTreeSet<String>>,
    edges: BTreeMap<String, BTreeMap<String, String>>,
}

impl Lock {
    fn parse(lock: &Table) -> Self {
        let mut out = Self::default();
        let packages = lock.get("package").and_then(Value::as_array);
        for package in packages.into_iter().flatten() {
            let field = |key| package.get(key).and_then(Value::as_str);
            let (Some(name), Some(version)) = (field("name"), field("version")) else {
                continue;
            };
            out.versions
                .entry(name.to_owned())
                .or_default()
                .insert(version.to_owned());
            // `name version` is written only when several versions are locked.
            let edges = package.get("dependencies").and_then(Value::as_array);
            for edge in edges.into_iter().flatten().filter_map(Value::as_str) {
                let mut words = edge.split(' ');
                if let (Some(dep), Some(version)) = (words.next(), words.next()) {
                    out.edges
                        .entry(name.to_owned())
                        .or_default()
                        .insert(dep.to_owned(), version.to_owned());
                }
            }
        }
        out
    }

    /// The locked version, or `None` when it is absent or not unique.
    fn version(&self, from: &str, to: &str) -> Option<&str> {
        if let Some(version) = self.edges.get(from).and_then(|e| e.get(to)) {
            return Some(version);
        }
        let versions = self.versions.get(to)?;
        (versions.len() == 1).then(|| versions.first().map(String::as_str))?
    }
}

struct Output<'a> {
    ctx: &'a ExtractionContext,
    batch: ExtractionBatch,
}

impl Output<'_> {
    fn entity(&mut self, kind: EntityKind, qualified_name: &str, name: &str) -> &mut Entity {
        let key = self.key(&kind, qualified_name);
        let at = match self.batch.entities.iter().position(|e| e.key == key) {
            Some(at) => at,
            None => {
                self.batch.entities.push(Entity {
                    key,
                    kind,
                    name: name.to_owned(),
                    qualified_name: qualified_name.to_owned(),
                    symbol: None,
                    location: None,
                    signature: None,
                    content_hash: None,
                    valid: RevisionRange::open_from(self.ctx.valid_from),
                });
                self.batch.entities.len() - 1
            }
        };
        &mut self.batch.entities[at]
    }

    fn key(&self, kind: &EntityKind, qualified_name: &str) -> EntityKey {
        derive_entity_key(&self.ctx.scope.project_id, kind.as_str(), qualified_name)
    }

    fn relationship(
        &mut self,
        kind: RelationshipKind,
        source: EntityKey,
        target: EntityKey,
        attrs: Attributes,
        artifact_id: &ArtifactId,
        locator: String,
    ) {
        let producer = producer();
        let reference = EvidenceRef::Manifest {
            artifact_id: artifact_id.clone(),
            locator,
        };
        let evidence_id = derive_evidence_id(
            &producer.name,
            &producer.version,
            &self.ctx.revision_id,
            &canonical_evidence_ref(&reference),
        );
        let qualifier = attrs.get("qualifier").and_then(|q| q.as_str());
        self.batch.relationships.push(Relationship {
            id: derive_relationship_id(kind.as_str(), &source, &target, qualifier),
            kind,
            source,
            target,
            attrs,
            valid: RevisionRange::open_from(self.ctx.valid_from),
            evidence: vec![evidence_id.clone()],
        });
        self.batch.evidence.push(Evidence {
            id: evidence_id,
            method: EvidenceMethod::Manifest,
            static_grade: Some(EvidenceGrade::Declared),
            confidence: None,
            producer,
            revision: self.ctx.revision_id.clone(),
            reference,
        });
    }
}

/// Extracts packages and their direct dependencies.
///
/// An external crate is identified by its package URL without a version, so an
/// upgrade does not create a new entity. The locked version is recorded in the
/// entity's `symbol` (a full package URL) and on the relationship.
pub fn extract_manifests(
    manifests: &[ManifestFile],
    lockfile: Option<&str>,
    ctx: &ExtractionContext,
) -> ManifestOutput {
    let mut errors = Vec::new();
    let mut parsed: Vec<(&ManifestFile, Table)> = Vec::new();
    for file in manifests {
        match parse(&file.path, &file.text) {
            Ok(table) => parsed.push((file, table)),
            Err(error) => errors.push(error),
        }
    }
    parsed.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let lock = match lockfile.map(|text| parse("Cargo.lock", text)) {
        Some(Ok(table)) => Lock::parse(&table),
        Some(Err(error)) => {
            errors.push(error);
            Lock::default()
        }
        None => Lock::default(),
    };
    let packages: BTreeMap<String, CargoPackage> = parsed
        .iter()
        .filter_map(|(file, table)| package(&file.path, table))
        .map(|p| (p.directory.clone(), p))
        .collect();
    let workspace: BTreeMap<&str, (&str, &Table)> = parsed
        .iter()
        .filter_map(|(file, table)| {
            let deps = table.get("workspace")?.get("dependencies")?.as_table()?;
            Some((directory(&file.path), (file.path.as_str(), deps)))
        })
        .collect();

    let mut out = Output {
        ctx,
        batch: ExtractionBatch::new(),
    };
    for (file, table) in &parsed {
        let Some(package) = packages.get(directory(&file.path)) else {
            continue; // a virtual workspace manifest
        };
        let source = out
            .entity(EntityKind::Package, &package.name, &package.name)
            .key
            .clone();
        for dependency in dependencies(table) {
            let inherits = dependency
                .spec
                .get("workspace")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // `workspace = true` takes the rest from the nearest workspace root.
            let (base, spec) = if inherits {
                let root = workspace
                    .iter()
                    .filter(|(dir, _)| {
                        dir.is_empty()
                            || package.directory == **dir
                            || package.directory.starts_with(&format!("{dir}/"))
                    })
                    .max_by_key(|(dir, _)| dir.len());
                match root.and_then(|(dir, (_, deps))| Some((*dir, deps.get(dependency.alias)?))) {
                    Some(found) => found,
                    None => {
                        errors.push(format!(
                            "{}: {} is not declared by a workspace",
                            file.path, dependency.alias
                        ));
                        continue;
                    }
                }
            } else {
                (package.directory.as_str(), dependency.spec)
            };
            let text = |value: &Value, key: &str| {
                value.get(key).and_then(Value::as_str).map(str::to_owned)
            };
            let name = text(spec, "package").unwrap_or_else(|| dependency.alias.to_owned());
            let member = text(spec, "path")
                .and_then(|path| join(base, &path))
                .and_then(|dir| packages.get(&dir));
            let version = lock.version(&package.name, &name);

            let target = if let Some(member) = member {
                out.entity(EntityKind::Package, &member.name, &member.name)
                    .key
                    .clone()
            } else {
                let purl = format!("pkg:cargo/{name}");
                let entity = out.entity(EntityKind::ExternalDependency, &purl, &name);
                entity.symbol = version.map(|v| SymbolId(format!("{purl}@{v}")));
                entity.key.clone()
            };

            let mut attrs = Attributes::from([
                ("ecosystem".to_owned(), "cargo".into()),
                ("section".to_owned(), dependency.section.as_str().into()),
            ]);
            // One package may be listed in several tables; keep each apart.
            if dependency.section != "dependencies" {
                attrs.insert("qualifier".into(), dependency.section.as_str().into());
            }
            let requirement = spec.as_str().map(str::to_owned);
            if let Some(requirement) = requirement.or_else(|| text(spec, "version")) {
                attrs.insert("requirement".into(), requirement.into());
            }
            if let Some(version) = version {
                attrs.insert("version".into(), version.into());
            }
            let optional = |v: &Value| v.get("optional").and_then(Value::as_bool);
            if optional(dependency.spec).or(optional(spec)) == Some(true) {
                attrs.insert("optional".into(), true.into());
            }
            out.relationship(
                RelationshipKind::DependsOn,
                source.clone(),
                target,
                attrs,
                &file.id,
                format!("{}.{}", dependency.section, dependency.alias),
            );
        }
    }
    out.batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
    out.batch.relationships.sort_by(|a, b| a.id.cmp(&b.id));
    out.batch.evidence.sort_by(|a, b| a.id.cmp(&b.id));
    ManifestOutput {
        batch: out.batch,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::ids::{derive_project_id, derive_tenant_id};
    use cie_core::{RevisionId, TenantScope};

    fn file(path: &str, text: &str) -> ManifestFile {
        ManifestFile {
            id: ArtifactId::from_raw(path),
            path: path.into(),
            text: text.into(),
        }
    }

    fn ctx() -> ExtractionContext {
        let tenant = derive_tenant_id("t");
        let project = derive_project_id(&tenant, "p");
        ExtractionContext::new(
            TenantScope::new(tenant, project),
            RevisionId::from_raw("r"),
            "root",
        )
    }

    /// `(source, target, section, version)`
    fn edges(out: &ManifestOutput) -> Vec<(String, String, String, String)> {
        let name = |key: &EntityKey| {
            let entity = out.batch.entities.iter().find(|e| &e.key == key);
            entity.expect("endpoint").qualified_name.clone()
        };
        let mut edges: Vec<_> = out
            .batch
            .relationships
            .iter()
            .map(|r| {
                let attr = |key| {
                    let value = r.attrs.get(key).and_then(|v| v.as_str());
                    value.unwrap_or_default().to_owned()
                };
                (
                    name(&r.source),
                    name(&r.target),
                    attr("section"),
                    attr("version"),
                )
            })
            .collect();
        edges.sort();
        edges
    }

    #[test]
    fn reads_every_dependency_form() {
        let manifests = [
            file(
                "Cargo.toml",
                "[package]\nname='root'\n[dependencies]\na='1'\nrenamed={package='real-b',version='2',optional=true}\n\
                 [dev-dependencies]\na='1'\n[target.'cfg(windows)'.dependencies.w]\nversion='3'\n\
                 [workspace]\nmembers=['crates/m']\n[workspace.dependencies]\nshared='4'\nroot={path='.'}\n",
            ),
            file(
                "crates/m/Cargo.toml",
                "[package]\nname='m-er'\n[dependencies]\nshared.workspace=true\nroot.workspace=true\nsib={path='../n'}\nmissing.workspace=true\n",
            ),
            file(
                "crates/n/Cargo.toml",
                "[package]\nname='n'\n[lib]\nname='nn'\n",
            ),
            file("broken/Cargo.toml", "[package\n"),
        ];
        let lock = "[[package]]\nname='a'\nversion='1.0.1'\n[[package]]\nname='a'\nversion='0.9.0'\n\
                    [[package]]\nname='shared'\nversion='4.2.0'\n\
                    [[package]]\nname='root'\nversion='0.0.0'\ndependencies=['a 1.0.1','shared']\n";
        let out = extract_manifests(&manifests, Some(lock), &ctx());
        let e = |a: &str, b: &str, c: &str, d: &str| (a.into(), b.into(), c.into(), d.into());
        assert_eq!(
            edges(&out),
            [
                e("m-er", "n", "dependencies", ""),
                e("m-er", "pkg:cargo/shared", "dependencies", "4.2.0"),
                e("m-er", "root", "dependencies", "0.0.0"),
                e("root", "pkg:cargo/a", "dependencies", "1.0.1"),
                e("root", "pkg:cargo/a", "dev-dependencies", "1.0.1"),
                e("root", "pkg:cargo/real-b", "dependencies", ""),
                e(
                    "root",
                    "pkg:cargo/w",
                    "target.'cfg(windows)'.dependencies",
                    ""
                ),
            ]
        );
        assert_eq!(out.errors.len(), 2, "{:?}", out.errors);
        let ids: BTreeSet<_> = out.batch.relationships.iter().map(|r| &r.id).collect();
        assert_eq!(ids.len(), 7, "the same package in two tables stays apart");
        assert!(
            out.batch
                .evidence
                .iter()
                .all(|e| e.static_grade == Some(EvidenceGrade::Declared))
        );
        let packages: Vec<_> = cargo_packages(&manifests)
            .into_iter()
            .map(|p| (p.directory, p.crate_name))
            .collect();
        assert_eq!(
            packages,
            [
                ("".into(), "root".into()),
                ("crates/m".into(), "m_er".into()),
                ("crates/n".to_owned(), "nn".to_owned()),
            ]
        );
    }

    #[test]
    fn an_upgrade_keeps_the_entity() {
        let manifest = [file(
            "Cargo.toml",
            "[package]\nname='r'\n[dependencies]\na='1'\n",
        )];
        let at = |version: &str| {
            let lock = format!("[[package]]\nname='a'\nversion='{version}'\n");
            let out = extract_manifests(&manifest, Some(&lock), &ctx());
            let entity = out.batch.entities.into_iter().find(|e| e.name == "a");
            entity.expect("dependency")
        };
        let (old, new) = (at("1.0.0"), at("1.1.0"));
        assert_eq!(old.key, new.key);
        assert_ne!(old.symbol, new.symbol);
        assert_eq!(new.symbol, Some(SymbolId("pkg:cargo/a@1.1.0".into())));
    }

    #[test]
    fn paths_cannot_leave_the_project() {
        assert_eq!(join("a/b", "../c").as_deref(), Some("a/c"));
        assert_eq!(join("a", "../../c"), None);
    }
}
