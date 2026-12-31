//! Reads `Cargo.toml` and `Cargo.lock` into packages, their versions and dependency
//! declarations, connected at `Declared` grade (ADR 0018).

use crate::ExtractionContext;
use crate::imports::{Crate, Crates};
use cie_core::ids::{
    canonical_evidence_ref, derive_entity_key, derive_evidence_id, derive_relationship_id,
};
use cie_core::{
    ArtifactId, Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceMethod,
    EvidenceRef, ExtractionBatch, ProducerRef, Relationship, RelationshipKind,
};
use cie_core::{Gap, GapReason};
use std::collections::BTreeMap;
use toml::{Table, Value};

pub const CARGO_MANIFEST_PRODUCER: &str = "cie-cargo-manifest";
/// Manifests are small; anything larger is not worth parsing.
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub id: ArtifactId,
    /// Project-relative, `/`-separated.
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManifestOutput {
    pub batch: ExtractionBatch,
    /// Files or dependencies that could not be read, with the reason.
    pub errors: Vec<Gap>,
    /// What each package may name in its code.
    pub crates: Crates,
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
    ProducerRef::new(CARGO_MANIFEST_PRODUCER, crate::MANIFEST_NUMBER)
}

fn parse(path: &str, text: &str, failed: GapReason) -> Result<Table, Gap> {
    if text.len() > MAX_MANIFEST_BYTES {
        let message = format!("larger than {MAX_MANIFEST_BYTES} bytes");
        return Err(Gap::new(path, GapReason::SizeLimit, message));
    }
    text.parse::<Table>()
        .map_err(|e| Gap::new(path, failed, e.message()))
}

/// What a valid manifest says in a way that Cargo does not know, so that it is left out.
fn left_out(manifest: &Table) -> Vec<String> {
    let mut out = Vec::new();
    match manifest.get("package") {
        Some(package) if package.get("name").and_then(Value::as_str).is_none() => {
            out.push("the package has no name".to_owned());
        }
        None if manifest.get("workspace").is_none() => {
            out.push("neither a package nor a workspace".to_owned());
        }
        _ => {}
    }
    let mut look = |prefix: &str, table: &Table| {
        for section in SECTIONS {
            match table.get(section) {
                Some(Value::Table(entries)) => {
                    let unknown = entries.iter().filter(|(_, spec)| !is_dependency(spec));
                    let name = |(name, _)| format!("{prefix}{section}.{name} is no dependency");
                    out.extend(unknown.map(name));
                }
                Some(_) => out.push(format!("{prefix}{section} is no table")),
                None => {}
            }
        }
    };
    look("", manifest);
    let targets = manifest.get("target").and_then(Value::as_table);
    for (target, table) in targets.into_iter().flatten() {
        if let Some(table) = table.as_table() {
            look(&format!("target.'{target}'."), table);
        }
    }
    out
}

fn is_dependency(spec: &Value) -> bool {
    spec.is_str() || spec.is_table()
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
        .filter_map(|m| {
            package(
                &m.path,
                &parse(&m.path, &m.text, GapReason::ManifestParseFailed).ok()?,
            )
        })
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
            let entries = entries.iter().filter(|(_, spec)| is_dependency(spec));
            out.extend(entries.map(|(alias, spec)| Dependency {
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

/// Whether `directory` is `base` or inside it.
fn is_inside(directory: &str, base: &str) -> bool {
    let rest = directory.strip_prefix(base);
    base.is_empty() || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Directory of the workspace that the package in `directory` belongs to, found as
/// Cargo does; its own when it is in none. `manifests` is keyed by directory.
fn workspace_root<'a>(directory: &'a str, manifests: &BTreeMap<&'a str, &'a Table>) -> &'a str {
    let named = (manifests.get(directory))
        .and_then(|table| table.get("package")?.get("workspace")?.as_str())
        .and_then(|path| join(directory, path));
    if let Some((root, _)) = named.and_then(|root| manifests.get_key_value(root.as_str())) {
        return root;
    }
    let above = manifests
        .iter()
        .filter(|(root, _)| is_inside(directory, root))
        .filter_map(|(root, table)| Some((*root, table.get("workspace")?)))
        .max_by_key(|(root, _)| root.len());
    let Some((root, workspace)) = above else {
        return directory;
    };
    let lists = |key: &str| {
        let paths = workspace.get(key).and_then(Value::as_array);
        let mut paths = paths.into_iter().flatten().filter_map(Value::as_str);
        paths.any(|path| join(root, path).is_some_and(|path| is_inside(directory, &path)))
    };
    // A path listed in both is a member.
    if directory != root && lists("exclude") && !lists("members") {
        directory
    } else {
        root
    }
}

/// One `[[package]]` of a lockfile.
struct Locked {
    name: String,
    version: String,
    /// `None` for a package on disk.
    source: Option<String>,
    /// `name`, `name version` or `name version (source)`, as short as is unique.
    dependencies: Vec<String>,
}

impl Locked {
    /// Package URL with version and, unless it is crates.io, the source.
    fn purl(&self) -> String {
        let version = percent_encode(&self.version, "");
        let base = format!("pkg:cargo/{}@{version}", self.name);
        let Some(source) = &self.source else {
            return format!("{base}?source=path");
        };
        let (kind, url) = source.split_once('+').unwrap_or(("registry", source));
        let (url, commit) = match url.split_once('#') {
            Some((url, commit)) => (url, format!("@{commit}")),
            None => (url, String::new()),
        };
        let url = without_credentials(url.split('?').next().unwrap_or(url));
        if CRATES_IO.contains(&url.trim_end_matches('/')) {
            return base;
        }
        let (qualifier, value) = match kind {
            "git" => ("vcs_url", format!("git+{url}{commit}")),
            _ => ("repository_url", url),
        };
        format!("{base}?{qualifier}={}", percent_encode(&value, ":/"))
    }
}

const CRATES_IO: [&str; 2] = [
    "https://github.com/rust-lang/crates.io-index",
    "https://index.crates.io",
];

fn percent_encode(text: &str, keep: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let c = char::from(byte);
        if c.is_ascii_alphanumeric() || "-._~".contains(c) || (c.is_ascii() && keep.contains(c)) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A URL may hold a user name and a password, which must not be stored.
fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("{scheme}://{host}{path}")
}

struct Lock<'a> {
    file: &'a ManifestFile,
    packages: Vec<Locked>,
}

impl<'a> Lock<'a> {
    fn new(file: &'a ManifestFile, lock: &Table) -> Self {
        let packages = lock.get("package").and_then(Value::as_array);
        let read = |package: &Value| {
            let field = |key| package.get(key).and_then(Value::as_str).map(str::to_owned);
            let dependencies = package.get("dependencies").and_then(Value::as_array);
            Some(Locked {
                name: field("name")?,
                version: field("version")?,
                source: field("source"),
                dependencies: dependencies
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d.as_str().map(str::to_owned))
                    .collect(),
            })
        };
        Self {
            file,
            packages: packages.into_iter().flatten().filter_map(read).collect(),
        }
    }

    /// The package that `from`, a package of the project, uses for `to`. `None`
    /// unless the lockfile leaves exactly one possibility.
    fn resolve(&self, from: &str, to: &str, requirement: Option<&str>) -> Option<&Locked> {
        fn only<T>(mut found: impl Iterator<Item = T>) -> Option<T> {
            let first = found.next()?;
            found.next().is_none().then_some(first)
        }
        let is_owner = |p: &&Locked| p.name == from && p.source.is_none();
        let owner = only(self.packages.iter().filter(is_owner))?;
        let requirement = requirement.and_then(|r| semver::VersionReq::parse(r).ok());
        let used = |package: &&Locked| {
            owner.dependencies.iter().any(|dependency| {
                let mut words = dependency.splitn(3, ' ');
                let source = |s: &str| s.trim_matches(['(', ')']).to_owned();
                words.next() == Some(&package.name)
                    && words.next().is_none_or(|v| v == package.version)
                    && (words.next()).is_none_or(|s| Some(source(s)) == package.source)
            })
        };
        let fits = |package: &&Locked| {
            let Some(requirement) = &requirement else {
                return true;
            };
            semver::Version::parse(&package.version).is_ok_and(|v| requirement.matches(&v))
        };
        let named = self.packages.iter().filter(|p| p.name == to);
        only(named.filter(used).filter(fits))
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
            evidence: vec![evidence_id.clone()],
        });
        self.batch.evidence.push(Evidence {
            id: evidence_id,
            method: EvidenceMethod::Manifest,
            static_grade: Some(EvidenceGrade::Declared),
            confidence: None,
            producer,
            verifier: None,
            revision: self.ctx.revision_id.clone(),
            reference,
        });
    }
}

/// Extracts packages and their direct dependencies.
///
/// An external dependency becomes a declaration that leads to the locked version, or
/// to the logical package when the lockfile does not settle the version. Each package
/// uses the lockfile of its own workspace; `lockfiles` may hold any number of them.
pub fn extract_manifests(
    manifests: &[ManifestFile],
    lockfiles: &[ManifestFile],
    ctx: &ExtractionContext,
) -> ManifestOutput {
    let mut errors = Vec::new();
    let mut parsed: Vec<(&ManifestFile, Table)> = Vec::new();
    for file in manifests {
        match parse(&file.path, &file.text, GapReason::ManifestParseFailed) {
            Ok(table) => {
                let gap = |message| Gap::new(&file.path, GapReason::ManifestIncomplete, message);
                errors.extend(left_out(&table).into_iter().map(gap));
                parsed.push((file, table));
            }
            Err(error) => errors.push(error),
        }
    }
    parsed.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let mut locks: BTreeMap<&str, Lock> = BTreeMap::new();
    for file in lockfiles {
        match parse(&file.path, &file.text, GapReason::LockfileParseFailed) {
            Ok(table) => {
                locks.insert(directory(&file.path), Lock::new(file, &table));
            }
            Err(error) => errors.push(error),
        }
    }
    let packages: BTreeMap<String, CargoPackage> = parsed
        .iter()
        .filter_map(|(file, table)| package(&file.path, table))
        .map(|p| (p.directory.clone(), p))
        .collect();
    let by_directory: BTreeMap<&str, &Table> = parsed
        .iter()
        .map(|(file, table)| (directory(&file.path), table))
        .collect();

    let mut out = Output {
        ctx,
        batch: ExtractionBatch::new(),
    };
    let mut crates = Crates::new();
    for (file, table) in &parsed {
        let Some(package) = packages.get(directory(&file.path)) else {
            continue; // a virtual workspace manifest
        };
        let root = workspace_root(directory(&file.path), &by_directory);
        let lock = locks.get(root);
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
            // `workspace = true` takes the rest from the workspace root.
            let (base, spec) = if inherits {
                let shared = by_directory.get(root).and_then(|table| {
                    let shared = table.get("workspace")?.get("dependencies")?;
                    shared.get(dependency.alias)
                });
                match shared {
                    Some(found) => (root, found),
                    None => {
                        let message =
                            format!("{} is not declared by a workspace", dependency.alias);
                        let reason = GapReason::ManifestIncomplete;
                        errors.push(Gap::new(&file.path, reason, message));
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
            let requirement = spec.as_str().map(str::to_owned);
            let requirement = requirement.or_else(|| text(spec, "version"));
            let locked = lock.and_then(|lock| {
                let locked = lock.resolve(&package.name, &name, requirement.as_deref())?;
                Some((locked, lock.file))
            });
            let locator = format!("{}.{}", dependency.section, dependency.alias);

            let renamed = text(spec, "package").is_some();
            let found = match member {
                Some(member) => Crate::Member(member.crate_name.clone()),
                None => {
                    let purl = format!("pkg:cargo/{name}");
                    Crate::External(out.entity(EntityKind::Package, &purl, &name).key.clone())
                }
            };
            let used_as = match member {
                // Without another name, code uses the name of the library.
                Some(member) if !renamed => member.crate_name.clone(),
                _ => dependency.alias.replace('-', "_"),
            };
            crates
                .entry(package.directory.clone())
                .or_default()
                .entry(used_as)
                .and_modify(|known| {
                    if known.as_ref() != Some(&found) {
                        *known = None;
                    }
                })
                .or_insert(Some(found));

            let target = if let Some(member) = member {
                out.entity(EntityKind::Package, &member.name, &member.name)
                    .key
                    .clone()
            } else {
                let declared = format!("{}#{locator}", file.path);
                let declaration = out
                    .entity(EntityKind::ExternalDependency, &declared, dependency.alias)
                    .key
                    .clone();
                let purl = format!("pkg:cargo/{name}");
                let logical = out.entity(EntityKind::Package, &purl, &name).key.clone();
                let resolved = match locked {
                    Some((locked, lockfile)) => {
                        let version = out
                            .entity(EntityKind::PackageVersion, &locked.purl(), &name)
                            .key
                            .clone();
                        let evidence = (&lockfile.id, format!("package.{name}@{}", locked.version));
                        out.relationship(
                            RelationshipKind::Contains,
                            logical,
                            version.clone(),
                            Attributes::new(),
                            evidence.0,
                            evidence.1.clone(),
                        );
                        (version, evidence)
                    }
                    None => (logical, (&file.id, locator.clone())),
                };
                out.relationship(
                    RelationshipKind::DependsOn,
                    declaration.clone(),
                    resolved.0,
                    Attributes::from([("ecosystem".to_owned(), "cargo".into())]),
                    resolved.1.0,
                    resolved.1.1,
                );
                declaration
            };

            let mut attrs = Attributes::from([
                ("ecosystem".to_owned(), "cargo".into()),
                ("section".to_owned(), dependency.section.as_str().into()),
            ]);
            // A project package may be listed in several tables; keep each apart.
            if dependency.section != "dependencies" {
                attrs.insert("qualifier".into(), dependency.section.as_str().into());
            }
            if let Some(requirement) = requirement {
                attrs.insert("requirement".into(), requirement.into());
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
                locator,
            );
        }
    }
    out.batch.entities.sort_by(|a, b| a.key.cmp(&b.key));
    out.batch.relationships.sort_by(|a, b| a.id.cmp(&b.id));
    out.batch.evidence.sort_by(|a, b| a.id.cmp(&b.id));
    // Two declarations of one version state the same facts about it.
    out.batch.relationships.dedup();
    out.batch.evidence.dedup();
    ManifestOutput {
        batch: out.batch,
        errors,
        crates,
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

    /// `KIND source -> target`, sorted.
    fn edges(out: &ManifestOutput) -> Vec<String> {
        let name = |key: &EntityKey| {
            let entity = out.batch.entities.iter().find(|e| &e.key == key);
            entity.expect("endpoint").qualified_name.clone()
        };
        let edge =
            |r: &Relationship| format!("{} {} -> {}", r.kind, name(&r.source), name(&r.target));
        let mut edges: Vec<_> = out.batch.relationships.iter().map(edge).collect();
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
        let lock = file(
            "Cargo.lock",
            "[[package]]\nname='a'\nversion='1.0.1'\nsource='registry+https://github.com/rust-lang/crates.io-index'\n\
             [[package]]\nname='a'\nversion='0.9.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\n\
             [[package]]\nname='shared'\nversion='4.2.0'\nsource='sparse+https://index.crates.io/'\n\
             [[package]]\nname='m-er'\nversion='0.0.0'\ndependencies=['shared']\n\
             [[package]]\nname='root'\nversion='0.0.0'\ndependencies=['a 1.0.1']\n",
        );
        let out = extract_manifests(&manifests, &[lock], &ctx());
        assert_eq!(
            edges(&out),
            [
                "CONTAINS pkg:cargo/a -> pkg:cargo/a@1.0.1",
                "CONTAINS pkg:cargo/shared -> pkg:cargo/shared@4.2.0",
                "DEPENDS_ON Cargo.toml#dependencies.a -> pkg:cargo/a@1.0.1",
                // Not in the lockfile, so only the package is known.
                "DEPENDS_ON Cargo.toml#dependencies.renamed -> pkg:cargo/real-b",
                "DEPENDS_ON Cargo.toml#dev-dependencies.a -> pkg:cargo/a@1.0.1",
                "DEPENDS_ON Cargo.toml#target.'cfg(windows)'.dependencies.w -> pkg:cargo/w",
                "DEPENDS_ON crates/m/Cargo.toml#dependencies.shared -> pkg:cargo/shared@4.2.0",
                "DEPENDS_ON m-er -> crates/m/Cargo.toml#dependencies.shared",
                "DEPENDS_ON m-er -> n",
                "DEPENDS_ON m-er -> root",
                "DEPENDS_ON root -> Cargo.toml#dependencies.a",
                "DEPENDS_ON root -> Cargo.toml#dependencies.renamed",
                "DEPENDS_ON root -> Cargo.toml#dev-dependencies.a",
                "DEPENDS_ON root -> Cargo.toml#target.'cfg(windows)'.dependencies.w",
            ]
        );
        assert_eq!(out.errors.len(), 2, "{:?}", out.errors);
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

    /// The `DEPENDS_ON` targets of the declarations of a package `r`.
    fn resolved(dependencies: &str, lock: &str) -> Vec<String> {
        let manifest = format!("[package]\nname='r'\n[dependencies]\n{dependencies}");
        let lock = file("Cargo.lock", lock);
        let out = extract_manifests(&[file("Cargo.toml", &manifest)], &[lock], &ctx());
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        let from = "DEPENDS_ON Cargo.toml#dependencies.";
        let edges = edges(&out).into_iter();
        edges
            .filter_map(|e| Some(e.strip_prefix(from)?.to_owned()))
            .collect()
    }

    fn locked(name: &str, version: &str, source: &str) -> String {
        format!("[[package]]\nname='{name}'\nversion='{version}'\nsource='{source}'\n")
    }

    const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";

    #[test]
    fn what_a_manifest_says_wrongly_is_named() {
        for (text, expected) in [
            ("[package]\nversion='1'\n", "the package has no name"),
            ("[lib]\n", "neither a package nor a workspace"),
            (
                "[package]\nname='a'\n[dependencies]\nb=1\n",
                "dependencies.b is no dependency",
            ),
            (
                "dependencies=1\n[package]\nname='a'\n",
                "dependencies is no table",
            ),
            (
                "[package]\nname='a'\n[target.x.dependencies]\nb=true\n",
                "target.'x'.dependencies.b is no dependency",
            ),
        ] {
            let out = extract_manifests(&[file("Cargo.toml", text)], &[], &ctx());
            let gap = Gap::new("Cargo.toml", GapReason::ManifestIncomplete, expected);
            assert_eq!(out.errors, [gap]);
        }
    }

    #[test]
    fn an_upgrade_changes_only_the_version() {
        let at = |version: &str| {
            let owner = "[[package]]\nname='r'\nversion='0.0.0'\ndependencies=['a']\n";
            let lock = file("Cargo.lock", &(locked("a", version, REGISTRY) + owner));
            let manifest = "[package]\nname='r'\n[dependencies]\na='1'\n";
            let out = extract_manifests(&[file("Cargo.toml", manifest)], &[lock], &ctx());
            let names = out.batch.entities.into_iter().map(|e| e.qualified_name);
            names.collect::<Vec<_>>()
        };
        let (old, new) = (at("1.0.0"), at("1.1.0"));
        let gone: Vec<_> = old.iter().filter(|name| !new.contains(name)).collect();
        assert_eq!(gone, ["pkg:cargo/a@1.0.0"]);
        assert_eq!(old.len(), new.len());
        assert!(new.contains(&"pkg:cargo/a@1.1.0".to_owned()));
    }

    #[test]
    fn aliases_of_one_package_resolve_to_their_own_version() {
        let lock = locked("foo", "1.4.0", REGISTRY)
            + &locked("foo", "2.0.1", REGISTRY)
            + "[[package]]\nname='r'\nversion='0.0.0'\ndependencies=['foo 1.4.0','foo 2.0.1']\n";
        let aliases = "old={package='foo',version='1'}\nnew={package='foo',version='2'}\n";
        assert_eq!(
            resolved(aliases, &lock),
            ["new -> pkg:cargo/foo@2.0.1", "old -> pkg:cargo/foo@1.4.0"]
        );
        // Either version fits, or none does: the version is not guessed.
        let unclear = "any={package='foo',version='*'}\nnone={package='foo',version='3'}\n";
        assert_eq!(
            resolved(unclear, &lock),
            ["any -> pkg:cargo/foo", "none -> pkg:cargo/foo"]
        );
        // The lockfile does not know this package, so it says nothing about it.
        let other = locked("foo", "1.4.0", REGISTRY);
        assert_eq!(resolved("foo='1'\n", &other), ["foo -> pkg:cargo/foo"]);
    }

    #[test]
    fn each_workspace_uses_its_own_lockfile() {
        let package = |name: &str| format!("[package]\nname='{name}'\n[dependencies]\na='1'\n");
        let lock = |dir: &str, owners: &[&str], version: &str| {
            let owner = |n: &&str| {
                format!("[[package]]\nname='{n}'\nversion='0.0.0'\ndependencies=['a']\n")
            };
            let owners: String = owners.iter().map(owner).collect();
            let text = locked("a", version, REGISTRY) + &owners;
            file(&format!("{dir}Cargo.lock"), &text)
        };
        let workspace = "[workspace]\nmembers=['m','out/in']\nexclude=['out']\n";
        let manifests = [
            file("Cargo.toml", &(package("root") + workspace)),
            file("m/Cargo.toml", &package("m")),
            file("out/Cargo.toml", &package("out")),
            file("out/in/Cargo.toml", &package("in")),
            file("own/Cargo.toml", &(package("own") + "[workspace]\n")),
            file("own/sub/Cargo.toml", &package("sub")),
            file(
                "far/Cargo.toml",
                "[package]\nname='far'\nworkspace='../own'\n[dependencies]\na='1'\n",
            ),
        ];
        let locks = [
            lock("", &["root", "m", "in", "own"], "1.0.0"),
            lock("m/", &["m"], "1.6.6"), // Cargo ignores a member's lockfile
            lock("out/", &["out"], "1.1.0"),
            lock("own/", &["own", "sub", "far"], "1.2.0"),
        ];
        let out = extract_manifests(&manifests, &locks, &ctx());
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        let found: Vec<_> = edges(&out)
            .into_iter()
            .filter_map(|e| {
                let (from, to) = e.split_once(" -> pkg:cargo/a@")?;
                let from = from.strip_prefix("DEPENDS_ON ")?;
                Some(format!("{} {to}", from.split_once("Cargo.toml#")?.0))
            })
            .collect();
        assert_eq!(
            found,
            [
                " 1.0.0",
                "far/ 1.2.0",
                "m/ 1.0.0",
                "out/ 1.1.0",
                "out/in/ 1.0.0",
                "own/ 1.2.0",
                "own/sub/ 1.2.0"
            ]
        );
        // Without its own lockfile, a project does not fall back to another one.
        let out = extract_manifests(&manifests, &locks[..1], &ctx());
        let own = "DEPENDS_ON own/Cargo.toml#dependencies.a -> pkg:cargo/a";
        assert!(edges(&out).contains(&own.to_owned()));
    }

    #[test]
    fn the_source_is_part_of_a_version_and_holds_no_credentials() {
        let target = |source: &str| {
            let owner = "[[package]]\nname='r'\nversion='0.0.0'\ndependencies=['a']\n";
            resolved("a='1'\n", &(locked("a", "1.0.0+x", source) + owner)).remove(0)
        };
        assert_eq!(target(REGISTRY), "a -> pkg:cargo/a@1.0.0%2Bx");
        assert_eq!(
            target("git+https://user:secret@example.com/a.git?branch=b#abc"),
            "a -> pkg:cargo/a@1.0.0%2Bx?vcs_url=git%2Bhttps://example.com/a.git%40abc"
        );
        assert_eq!(
            target("sparse+https://example.com/index/"),
            "a -> pkg:cargo/a@1.0.0%2Bx?repository_url=https://example.com/index/"
        );
    }

    #[test]
    fn paths_cannot_leave_the_project() {
        assert_eq!(join("a/b", "../c").as_deref(), Some("a/c"));
        assert_eq!(join("a", "../../c"), None);
    }
}
