//! Connects `use` declarations to the modules and packages they name. That needs every file
//! of the revision, so it runs after all of them were read.

use crate::ExtractionContext;
use cie_core::ids::{derive_entity_key, derive_relationship_id};
use cie_core::{
    Attributes, Entity, EntityKey, EntityKind, EvidenceId, Relationship, RelationshipId,
    RelationshipKind, RevisionRange,
};
use std::collections::{BTreeMap, BTreeSet};

/// One path that a `use` declaration names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Project-relative path of the file.
    pub file: String,
    /// The importing module.
    pub module: Vec<String>,
    /// As written, without braces, `*` and `as`.
    pub path: String,
    pub evidence: EvidenceId,
}

/// What the first name of a path stands for, if it is another crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Crate {
    /// A package of the project, by the name of its root module.
    Member(String),
    /// Any other package.
    External(EntityKey),
}

/// The crates that each package may name, by package directory and by the name used in Rust
/// paths. `None` if a name stands for different crates, for example on different platforms.
pub type Crates = BTreeMap<String, BTreeMap<String, Option<Crate>>>;

enum Target {
    Module(Vec<String>),
    Package(EntityKey),
}

/// The relationships between modules, and from modules to external packages. An import that
/// names nothing known, such as `std`, gives none.
pub fn connect(
    imports: &[Import],
    entities: &[Entity],
    crates: &Crates,
    ctx: &ExtractionContext,
) -> Vec<Relationship> {
    let is_module = |entity: &&Entity| entity.kind == EntityKind::Module;
    let names = entities.iter().filter(is_module);
    let modules: BTreeSet<&str> = names.map(|e| e.qualified_name.as_str()).collect();
    let key =
        |name: &str| derive_entity_key(&ctx.scope.project_id, EntityKind::Module.as_str(), name);
    let mut out: BTreeMap<RelationshipId, Relationship> = BTreeMap::new();
    for import in imports {
        let importer = import.module.join("::");
        // A file that was not read to its end can lack it.
        if !modules.contains(importer.as_str()) {
            continue;
        }
        let target = match resolve(import, &modules, crates, ctx) {
            None => continue,
            Some(Target::Package(package)) => package,
            Some(Target::Module(path)) => match containing_module(&path, &modules) {
                // Importing an item of the module itself is not a dependency.
                Some(module) if module != importer => key(&module),
                _ => continue,
            },
        };
        let (kind, source) = (RelationshipKind::Imports, key(&importer));
        let id = derive_relationship_id(kind.as_str(), &source, &target, None);
        let relationship = out.entry(id.clone()).or_insert(Relationship {
            id,
            kind,
            source,
            target,
            attrs: Attributes::new(),
            valid: RevisionRange::open_from(ctx.valid_from),
            evidence: Vec::new(),
        });
        if !relationship.evidence.contains(&import.evidence) {
            relationship.evidence.push(import.evidence.clone());
        }
    }
    out.into_values().collect()
}

/// The absolute path of what is imported.
fn resolve(
    import: &Import,
    modules: &BTreeSet<&str>,
    crates: &Crates,
    ctx: &ExtractionContext,
) -> Option<Target> {
    let (relative, crate_name) = ctx.package_for(&import.file);
    let segments: Vec<&str> = import.path.split("::").filter(|s| !s.is_empty()).collect();
    let (first, mut rest) = segments.split_first()?;
    let mut base = match *first {
        "crate" => crate_root(relative, crate_name)?,
        "self" => import.module.clone(),
        "super" => {
            rest = &segments;
            import.module.clone()
        }
        name => {
            let child = format!("{}::{name}", import.module.join("::"));
            if !import.path.starts_with("::") && modules.contains(child.as_str()) {
                [&import.module[..], &[name.to_owned()]].concat()
            } else {
                let directory = import.file.strip_suffix(relative).unwrap_or("");
                let known = crates.get(directory.trim_end_matches('/'));
                match known.and_then(|known| known.get(name)) {
                    Some(None) => return None,
                    Some(Some(Crate::External(package))) => {
                        return Some(Target::Package(package.clone()));
                    }
                    Some(Some(Crate::Member(root))) => vec![root.clone()],
                    // Tests, examples and programs name the library beside them.
                    None if name == crate_name => vec![name.to_owned()],
                    None => return None,
                }
            }
        }
    };
    while let Some((&"super", tail)) = rest.split_first() {
        base.pop();
        if base.is_empty() {
            return None;
        }
        rest = tail;
    }
    base.extend(rest.iter().map(|s| (*s).to_owned()));
    Some(Target::Module(base))
}

/// What `crate` stands for. Every file directly in `tests`, `examples` or `benches` is a crate
/// of its own, and its modules are named by that directory. `None` where the file does not
/// show which crate it belongs to.
fn crate_root(relative: &str, crate_name: &str) -> Option<Vec<String>> {
    let mut root = vec![crate_name.to_owned()];
    match relative.split('/').collect::<Vec<_>>()[..] {
        ["src", "bin", ..] => return None,
        ["src", _, ..] => {}
        [directory @ ("tests" | "examples" | "benches"), _, ..] => root.push(directory.to_owned()),
        _ => return None,
    }
    Some(root)
}

/// The module at `path`, or the one with the item at `path`, or with the type whose variant or
/// constant it is. A name in lower case that is not known could be a module that CIE did not
/// see, so what is inside it counts for nobody.
fn containing_module(path: &[String], modules: &BTreeSet<&str>) -> Option<String> {
    for length in (1..=path.len()).rev() {
        let (module, rest) = path.split_at(length);
        let is_type = |name: &String| name.starts_with(char::is_uppercase);
        let module = module.join("::");
        if modules.contains(module.as_str()) {
            return (rest.len() < 2 || is_type(&rest[0])).then_some(module);
        }
    }
    None
}
