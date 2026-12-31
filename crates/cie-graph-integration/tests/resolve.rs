//! Resolver invariants, checked with indexes written by hand so that they hold
//! without rust-analyzer.

mod common;

use cie_core::{EvidenceGrade, ProducerRef};
use cie_evidence::Permissions;
use cie_relationships::{ValidationOptions, validate_batch};
use cie_semantic::scip::{Document, Index, Occurrence};
use cie_semantic::{SemanticOutput, index_coverage, resolve};
use common::{all_signers, edges, new_project};
use std::collections::BTreeMap;

const PATH: &str = "src/lib.rs";
use EvidenceGrade::{Inferred, Verified};

fn indexer() -> ProducerRef {
    ProducerRef::new("rust-analyzer", "1")
}

/// The `nth` whole-word `name` in `text`.
fn occurrence(text: &str, name: &str, nth: usize, symbol: &str, definition: bool) -> Occurrence {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let at = text
        .match_indices(name)
        .map(|(i, _)| i)
        .filter(|i| {
            !word(text[..*i].chars().last()) && !word(text[i + name.len()..].chars().next())
        })
        .nth(nth)
        .unwrap_or_else(|| panic!("no {name} #{nth}"));
    let line = text[..at].matches('\n').count() as i32;
    let start = (at - text[..at].rfind('\n').map_or(0, |i| i + 1)) as i32;
    Occurrence {
        range: vec![line, start, start + name.len() as i32],
        symbol: symbol.into(),
        symbol_roles: definition.into(),
    }
}

fn index(occurrences: Vec<Occurrence>) -> Index {
    Index {
        documents: vec![Document {
            relative_path: PATH.into(),
            occurrences,
            position_encoding: 1,
        }],
    }
}

fn run(source: &str, index: &Index) -> SemanticOutput {
    run_targets(source, std::slice::from_ref(index))
}

fn run_targets(source: &str, indexes: &[Index]) -> SemanticOutput {
    let project = new_project(vec![(PATH.into(), source.as_bytes().to_vec())]);
    let mut out = project.with_input(|input| resolve(input, indexes, &indexer()));
    let combined = project.combined(&out);
    let known = BTreeMap::new();
    let (standard, signers) = (Permissions::standard(), all_signers(&indexer()));
    let options = ValidationOptions::new(&project.revision, &known, &standard, &signers);
    validate_batch(&combined, &options).expect("output must be valid");
    // The tests ask for names.
    out.batch.entities = combined.entities;
    out
}

fn found(out: &SemanticOutput) -> Vec<(String, String, String, EvidenceGrade)> {
    edges(&out.batch)
        .into_iter()
        .filter(|(kind, ..)| kind != "DEFINES")
        .collect()
}

fn edge(
    kind: &str,
    source: &str,
    target: &str,
    grade: EvidenceGrade,
) -> (String, String, String, EvidenceGrade) {
    (kind.into(), source.into(), target.into(), grade)
}

#[test]
fn calls_and_references_are_told_apart() {
    let src =
        "fn callee() {}\nfn caller() { callee(); callee(); }\nfn user() { let f = callee; }\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "callee", 0, "s callee().", true),
            occurrence(src, "callee", 1, "s callee().", false),
            occurrence(src, "callee", 2, "s callee().", false),
            occurrence(src, "callee", 3, "s callee().", false),
        ]),
    );
    assert_eq!(
        found(&out),
        [
            edge("CALLS", "root::caller", "root::callee", Verified),
            edge("REFERENCES", "root::user", "root::callee", Verified),
        ]
    );
    let call = out.batch.relationships.iter();
    let call = call.filter(|r| r.kind.as_str() == "CALLS");
    assert_eq!(call.map(|r| r.evidence.len()).collect::<Vec<_>>(), [2]);
    let callee = out.batch.entities.iter().find(|e| e.name == "callee");
    let symbol = callee.and_then(|e| e.symbol.as_ref()).expect("symbol");
    assert_eq!(symbol.0, "s callee().");
}

#[test]
fn unresolved_calls_are_never_verified() {
    // The index knows nothing about code disabled by `cfg`.
    let src = "struct A;\nimpl A { fn go(&self) {} }\nstruct B;\nimpl B { fn go(&self) {} }\nfn go() {}\n\
               fn f(a: A) { a.go(); go(); A::go(&a); a.nothing(); }\n";
    let out = run(src, &index(vec![]));
    assert_eq!(
        found(&out),
        [
            edge("CALLS", "root::f", "root::A::go", Inferred),
            edge("CALLS", "root::f", "root::B::go", Inferred),
            edge("CALLS", "root::f", "root::go", Inferred),
        ]
    );
    assert_eq!(out.stats.unresolved_calls, 4);
    assert_eq!(out.stats.calls_without_candidates, 1);
    for call in &out.batch.relationships {
        assert_eq!(call.attrs.get("ambiguous"), Some(&true.into()));
    }
}

#[test]
fn a_verified_call_suggests_the_alternatives_of_its_target() {
    let src = "#[cfg(unix)]\nfn num() {}\n#[cfg(windows)]\nfn num() {}\nfn f() { num(); }\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "num", 1, "s num().", true),
            occurrence(src, "num", 2, "s num().", false),
        ]),
    );
    assert_eq!(
        found(&out),
        [
            edge("CALLS", "root::f", "root::num::unix", Inferred),
            edge("CALLS", "root::f", "root::num::windows", Verified),
        ]
    );
}

#[test]
fn a_proven_call_is_not_marked_as_a_guess() {
    // The second call is unknown to the index, as in code disabled by `cfg`.
    let src = "fn go() {}\nfn f() { go(); go(); }\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "go", 0, "s go().", true),
            occurrence(src, "go", 1, "s go().", false),
        ]),
    );
    assert_eq!(
        found(&out),
        [edge("CALLS", "root::f", "root::go", Verified)]
    );
    let call = out.batch.relationships.iter();
    let call = call.filter(|r| r.kind.as_str() == "CALLS");
    let call = call.collect::<Vec<_>>();
    assert_eq!(call[0].evidence.len(), 2);
    assert!(call[0].attrs.is_empty());
}

#[test]
fn coverage_shows_a_package_that_was_not_indexed() {
    let text = |text: &str| text.as_bytes().to_vec();
    let project = new_project(vec![
        ("src/lib.rs".into(), text("mod a;")),
        ("src/a.rs".into(), text("")),
        ("sub/src/lib.rs".into(), text("")),
        ("sub-two/src/lib.rs".into(), text("")),
    ]);
    let document = |path: &str| Document {
        relative_path: path.into(),
        ..Default::default()
    };
    let index = Index {
        documents: vec![document("src/lib.rs"), document("src/a.rs")],
    };
    let directories = ["".to_owned(), "sub".to_owned()];
    let found = project.with_input(|input| {
        let out = resolve(input, &[index], &indexer());
        index_coverage(
            input,
            &out.stats,
            &directories,
            &["sub/src/bad.rs".to_owned()],
        )
    });
    assert_eq!(
        found.unindexed_files,
        ["sub-two/src/lib.rs", "sub/src/bad.rs", "sub/src/lib.rs"]
    );
    let found: Vec<_> = found
        .packages
        .iter()
        .map(|c| (c.directory.as_str(), c.files, c.indexed_files))
        .collect();
    // `sub-two` has no manifest, so it counts for the root.
    assert_eq!(found, [("", 3, 2), ("sub", 2, 0)]);
}

#[test]
fn guesses_stay_within_the_crate_and_its_dependencies() {
    let manifest = |name: &str, deps: &str| {
        format!("[package]\nname='{name}'\n[dependencies]\n{deps}").into_bytes()
    };
    let body = |text: &str| text.as_bytes().to_vec();
    let project = new_project(vec![
        (
            "app/Cargo.toml".into(),
            manifest("app", "my-lib={path='../lib'}"),
        ),
        ("app/src/lib.rs".into(), body("fn f(x: X) { x.go(); }")),
        ("lib/Cargo.toml".into(), manifest("my-lib", "")),
        (
            "lib/src/lib.rs".into(),
            body("pub struct L; impl L { pub fn go(&self) {} }"),
        ),
        ("other/Cargo.toml".into(), manifest("other", "")),
        (
            "other/src/lib.rs".into(),
            body("pub struct O; impl O { pub fn go(&self) {} }"),
        ),
    ]);
    let mut out = project.with_input(|input| resolve(input, &[index(vec![])], &indexer()));
    out.batch.entities = project.combined(&out).entities;
    assert_eq!(
        found(&out),
        [edge("CALLS", "app::f", "my_lib::L::go", Inferred)]
    );
    assert_eq!(
        out.stats.unindexed_files,
        ["app/src/lib.rs", "lib/src/lib.rs", "other/src/lib.rs"]
    );
    assert_eq!(out.stats.unresolved_calls_in_unindexed_files, 1);
}

#[test]
fn every_target_adds_proof_and_none_leaves_a_guess() {
    // Both alternatives have the same symbol; each target sees one of them.
    let src = "#[cfg(unix)]\nfn num() { only_unix(); }\n#[cfg(windows)]\nfn num() {}\n\
               fn only_unix() {}\nfn f() { num(); }\n";
    let shared = || {
        vec![
            occurrence(src, "only_unix", 1, "s only_unix().", true),
            occurrence(src, "num", 2, "s num().", false),
        ]
    };
    let mut unix = shared();
    unix.push(occurrence(src, "num", 0, "s num().", true));
    unix.push(occurrence(src, "only_unix", 0, "s only_unix().", false));
    let mut windows = shared();
    windows.push(occurrence(src, "num", 1, "s num().", true));
    let expected = [
        edge("CALLS", "root::f", "root::num::unix", Verified),
        edge("CALLS", "root::f", "root::num::windows", Verified),
        edge("CALLS", "root::num::unix", "root::only_unix", Verified),
    ];
    let (unix, windows) = (index(unix), index(windows));
    for order in [[unix.clone(), windows.clone()], [windows, unix]] {
        let out = run_targets(src, &order);
        assert_eq!(found(&out), expected);
        assert_eq!(out.stats.unresolved_calls, 0);
        assert_eq!(out.stats.ambiguous_symbols, 0);
        assert!(out.batch.relationships.iter().all(|r| r.attrs.is_empty()));
    }
}

#[test]
fn a_call_into_a_file_shared_by_test_programs_is_kept_as_a_guess() {
    let src = "fn helper() {}\nfn f() { helper(); other(); }\nfn other() {}\n";
    let out = run(
        src,
        &index(vec![
            occurrence(
                src,
                "helper",
                0,
                "ra cargo p 1 test/a/common/helper().",
                true,
            ),
            occurrence(
                src,
                "helper",
                1,
                "ra cargo p 1 test/b/common/helper().",
                false,
            ),
            // Unknown to the index in every form, such as generated code.
            occurrence(src, "other", 0, "ra cargo p 1 test/b/other().", false),
        ]),
    );
    assert_eq!(
        found(&out),
        [edge("CALLS", "root::f", "root::helper", Inferred)]
    );
}

#[test]
fn a_symbol_with_two_definitions_does_not_verify_a_call() {
    let src = "#[cfg(unix)]\nfn dup() {}\n#[cfg(windows)]\nfn dup() {}\nfn f() { dup(); }\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "dup", 0, "s dup().", true),
            occurrence(src, "dup", 1, "s dup().", true),
            occurrence(src, "dup", 2, "s dup().", false),
        ]),
    );
    assert_eq!(out.stats.ambiguous_symbols, 1);
    let calls = found(&out);
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|(kind, _, _, g)| kind == "CALLS" && *g == Inferred)
    );
}

#[test]
fn traits_give_implements_overrides_and_extends() {
    let src = "trait Base { fn a(&self); }\ntrait Sub: Base { fn b(&self) {} }\nstruct T;\n\
               impl Base for T { fn a(&self) { fn a() {} } }\nimpl Sub for T {}\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "Base", 0, "s Base#", true),
            occurrence(src, "a", 0, "s Base#a().", true),
            occurrence(src, "Sub", 0, "s Sub#", true),
            occurrence(src, "Base", 1, "s Base#", false),
            occurrence(src, "T", 0, "s T#", true),
            occurrence(src, "Base", 2, "s Base#", false),
            occurrence(src, "T", 1, "s T#", false),
            occurrence(src, "a", 1, "s impl#[T][Base]a().", true),
            occurrence(src, "Sub", 1, "s Sub#", false),
            occurrence(src, "T", 2, "s T#", false),
        ]),
    );
    let got: Vec<_> = found(&out)
        .into_iter()
        .filter(|(kind, ..)| kind != "REFERENCES")
        .collect();
    assert_eq!(
        got,
        [
            edge("EXTENDS", "root::Sub", "root::Base", Verified),
            edge("IMPLEMENTS", "root::T", "root::Base", Verified),
            edge("IMPLEMENTS", "root::T", "root::Sub", Verified),
            edge("OVERRIDES", "root::T::<Base>::a", "root::Base::a", Verified),
        ]
    );
}

#[test]
fn tests_are_linked_by_call_and_by_name() {
    let src = "struct W;\nimpl W { fn new() {} }\nfn max_open() {}\nfn go() {}\n\
               #[test]\nfn small_max_open() { W::new(); }\n#[test]\nfn go_fast() {}\n";
    let out = run(
        src,
        &index(vec![
            occurrence(src, "W", 0, "s W#", true),
            occurrence(src, "new", 0, "s W#new().", true),
            occurrence(src, "new", 1, "s W#new().", false),
        ]),
    );
    let tests: Vec<_> = found(&out)
        .into_iter()
        .filter(|(kind, ..)| kind == "TESTS")
        .collect();
    assert_eq!(
        tests,
        [
            edge("TESTS", "root::small_max_open", "root::W", Inferred),
            edge("TESTS", "root::small_max_open", "root::W::new", Inferred),
            edge("TESTS", "root::small_max_open", "root::max_open", Inferred),
        ]
    );
}

#[test]
fn hostile_or_foreign_documents_are_ignored() {
    let src = "fn é() {}\n";
    let bad = |range: Vec<i32>| Occurrence {
        range,
        symbol: "s x().".into(),
        symbol_roles: 1,
    };
    let mut index = index(vec![
        bad(vec![]),
        bad(vec![0, 4, 5]), // inside a character
        bad(vec![-1, 0, 1]),
        bad(vec![0, 9, 1]),
        bad(vec![i32::MAX, i32::MAX, i32::MAX]),
        bad(vec![0, 0, 9, i32::MAX]),
    ]);
    let mut utf16 = index.documents[0].clone();
    utf16.position_encoding = 2;
    let mut foreign = index.documents[0].clone();
    foreign.relative_path = "../elsewhere.rs".into();
    index.documents.extend([utf16, foreign]);
    let out = run(src, &index);
    assert_eq!(out.stats.skipped_documents, 2);
    assert_eq!(out.stats.mapped_entities, 0);
    assert!(out.batch.relationships.is_empty());
}
