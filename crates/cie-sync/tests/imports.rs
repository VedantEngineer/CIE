//! Imports across files, between the packages of a workspace, and of external packages.

use cie_core::{ProjectId, RelationshipKind, RevisionId, TenantId, TenantScope};
use cie_sync::Project;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn imports(files: Vec<(String, Vec<u8>)>) -> BTreeSet<(String, String)> {
    let scope = TenantScope::new(TenantId::from_raw("t"), ProjectId::from_raw("p"));
    let project = Project::at(scope, RevisionId::from_raw("r"), files);
    let entities = project.batch.entities.iter();
    let names: BTreeMap<_, _> = entities.map(|e| (&e.key, &e.qualified_name)).collect();
    let name = |key| (*names[key]).clone();
    let relationships = project.batch.relationships.iter();
    relationships
        .filter(|r| r.kind == RelationshipKind::Imports)
        .map(|r| (name(&r.source), name(&r.target)))
        .collect()
}

fn check(files: &[(&str, &str)], expected: &[(&str, &str)]) {
    let owned = |(path, text): &(&str, &str)| ((*path).to_owned(), text.as_bytes().to_vec());
    let found = imports(files.iter().map(owned).collect());
    let found: Vec<_> = found
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(found, expected);
}

const DEMO: &str = "[package]\nname = \"demo\"\n[dependencies]\nserde-json = \"1\"\n\
                    short = { package = \"long-name\", version = \"1\" }\n";

#[test]
fn a_use_leads_to_the_module_in_another_file() {
    check(
        &[
            ("Cargo.toml", DEMO),
            (
                "src/lib.rs",
                "mod a;\nmod b;\npub use a::f;\nuse std::fmt;\n",
            ),
            (
                "src/a.rs",
                "use crate::b::{self, Kind::One};\npub fn f() {}\n",
            ),
            (
                "src/b.rs",
                "pub enum Kind { One }\nmod tests { use super::*; }\n",
            ),
        ],
        &[
            ("demo", "demo::a"),
            ("demo::a", "demo::b"),
            ("demo::b::tests", "demo::b"),
        ],
    );
}

#[test]
fn a_use_leads_to_the_package_it_names() {
    check(
        &[
            ("Cargo.toml", DEMO),
            (
                "src/lib.rs",
                "mod serde_json_like;\nuse serde_json::Value;\nuse short::x::Y;\n\
                 use long_name::Z;\nuse unknown::Q;\n",
            ),
        ],
        &[
            ("demo", "pkg:cargo/long-name"),
            ("demo", "pkg:cargo/serde-json"),
        ],
    );
}

/// A module beside the `use` wins over a crate, unless the path starts with `::`.
#[test]
fn a_local_module_hides_a_crate_of_the_same_name() {
    let short = ("src/short.rs", "pub struct Y;\n");
    let lib = |using: &'static str| ("src/lib.rs", using);
    check(
        &[
            ("Cargo.toml", DEMO),
            lib("mod short;\nuse short::Y;\n"),
            short,
        ],
        &[("demo", "demo::short")],
    );
    check(
        &[
            ("Cargo.toml", DEMO),
            lib("mod short;\nuse ::short::Y;\n"),
            short,
        ],
        &[("demo", "pkg:cargo/long-name")],
    );
}

#[test]
fn packages_of_a_workspace_import_each_other() {
    let one = "[package]\nname = \"my-one\"\n[lib]\nname = \"one\"\n";
    let two = "[package]\nname = \"two\"\n[dependencies]\nmy-one = { path = \"../one\" }\n\
               again = { package = \"my-one\", path = \"../one\" }\n";
    check(
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"one\", \"two\"]\n"),
            ("one/Cargo.toml", one),
            ("one/src/lib.rs", "pub mod deep;\n"),
            ("one/src/deep.rs", "pub struct S;\nuse two::T;\n"),
            ("two/Cargo.toml", two),
            ("two/src/lib.rs", "mod x;\nuse one::deep::S;\n"),
            ("two/src/x.rs", "use again::Anything;\n"),
        ],
        // `one` does not declare `two`, so it cannot mean that package.
        &[("two", "one::deep"), ("two::x", "one")],
    );
}

/// In `tests/` and in programs, `crate` is not the library.
#[test]
fn a_test_program_is_a_crate_of_its_own() {
    check(
        &[
            ("Cargo.toml", DEMO),
            ("src/lib.rs", "pub mod common;\n"),
            ("src/common.rs", "pub fn f() {}\n"),
            ("src/bin/tool.rs", "use crate::common::f;\n"),
            (
                "tests/it.rs",
                "mod common;\nuse common::g;\nuse demo::common::f;\n",
            ),
            ("tests/common/mod.rs", "mod more;\npub fn g() {}\n"),
            ("tests/common/more.rs", "use crate::common::g;\n"),
        ],
        &[
            ("demo::tests::common::more", "demo::tests::common"),
            ("demo::tests::it", "demo::common"),
            ("demo::tests::it", "demo::tests::it::common"),
        ],
    );
}

/// A module that CIE did not see is not replaced by the one around it.
#[test]
fn an_unknown_module_gives_no_import() {
    check(
        &[
            ("Cargo.toml", DEMO),
            ("src/lib.rs", "mod a;\ninclude!(\"generated.rs\");\n"),
            ("src/a.rs", "use crate::generated::Thing;\n"),
        ],
        &[],
    );
}

#[test]
fn both_labelled_imports_of_walkdir_are_found() {
    fn read(root: &Path, at: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap();
            let name = name.to_str().unwrap().replace('\\', "/");
            if path.is_dir() {
                read(root, &path, out);
            } else if name == "Cargo.toml" || name.starts_with("src/") {
                out.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let mut files = Vec::new();
    read(&root, &root, &mut files);
    files.sort();
    let found = imports(files);
    let labels = std::fs::read(root.join("ground_truth/relationships.json")).unwrap();
    let labels: serde_json::Value = serde_json::from_slice(&labels).unwrap();
    let mut checked = 0;
    for label in labels["relationships"].as_array().unwrap() {
        if label["kind"] == "IMPORTS" {
            let end = |name: &str| label[name].as_str().unwrap().to_owned();
            let edge = (end("source"), end("target"));
            assert!(found.contains(&edge), "{edge:?} is not in {found:#?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 2);
    eprintln!("{found:#?}");
}
