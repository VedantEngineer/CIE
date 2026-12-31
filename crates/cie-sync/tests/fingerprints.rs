//! Two inputs may be taken for the same only if they are (ADR 0024, section 1).

use cie_core::{Content, Fingerprint, Known, RevisionId, Sorted};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{Computer, LockedPackage, SemanticInput, Tool};
use cie_sync::{BuiltOnTexts, SyntaxInput, VectorInput};
use std::collections::BTreeSet;
use std::time::Duration;

fn package(name: &str) -> LockedPackage {
    LockedPackage {
        name: name.into(),
        version: "1.0.2".into(),
        source: "registry".into(),
    }
}

fn files(files: &[(&str, &str)]) -> Sorted<String, Content> {
    let file = |(path, text): &(&str, &str)| ((*path).into(), Content(text.as_bytes().to_vec()));
    Sorted::new(files.iter().map(file)).unwrap()
}

fn semantic() -> SemanticInput {
    SemanticInput {
        files: files(&[("Cargo.toml", "a"), ("src/lib.rs", "b")]),
        indexer: Tool {
            name: "rust-analyzer".into(),
            version: "rust-analyzer 1.0.0 (abc 2026-01-01)".into(),
        },
        platforms: vec!["linux".into(), "windows".into()],
        limits: ProcessLimits {
            cpu_seconds: 1,
            memory_bytes: 2,
            wall_timeout: Duration::from_secs(3),
            max_output_bytes: 4,
        },
        computer: Computer {
            toolchain: Known::Value("stable".into()),
            rust: Known::Value("rustc 1.94.0".into()),
            standard_library: Known::Value(true),
            cargo_config_toml: Known::Value("c".into()),
            cargo_config: Known::Absent,
            packages: Sorted::new([(package("serde"), true), (package("toml"), false)]).unwrap(),
        },
        forced_runs: 0,
    }
}

fn texts(texts: &[&str]) -> BTreeSet<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

/// If one of these changes, results on computers of others are computed again. Raise the version
/// of the scheme if that is meant.
#[test]
fn the_fingerprints_are_recorded() {
    let syntax = SyntaxInput {
        revision: RevisionId::from_raw("r"),
    };
    let vectors = VectorInput {
        texts: texts(&["a", "b"]),
        model: "m:2".into(),
    };
    let built_on = BuiltOnTexts {
        texts: texts(&["a", "b"]),
    };
    let found = [
        syntax.fingerprint(),
        semantic().fingerprint(),
        vectors.fingerprint(),
        built_on.fingerprint(),
    ];
    assert_eq!(
        found,
        [
            "25c49c2a4628e02d9c0bc3504a25d2dd5075b258252026c10c971e2595250ff7",
            "1968b4ffddcb358df0b4cc581e9c76d09da3d5766f88a26f7de44713c00aa6b3",
            "6910faafc5de063f80ed503840ac812a357978668f582c2245a18f6c9e32a170",
            "d379b8a1a9037003ca6458541d60bc1eefc9c9640df90c33941533b7ec9ea1c1",
        ]
    );
}

#[test]
fn every_field_of_the_semantic_input_counts() {
    type Change = fn(&mut SemanticInput);
    let changes: [(&str, Change); 21] = [
        ("content", |i| {
            i.files = files(&[("Cargo.toml", "a"), ("src/lib.rs", "c")])
        }),
        ("path", |i| {
            i.files = files(&[("Cargo.toml", "a"), ("src/main.rs", "b")])
        }),
        ("no file", |i| i.files = files(&[("Cargo.toml", "a")])),
        ("indexer", |i| i.indexer.name = "other".into()),
        // Two nightly builds with one number.
        ("version", |i| {
            i.indexer.version = "rust-analyzer 1.0.0 (abd 2026-01-02)".into()
        }),
        ("order of platforms", |i| i.platforms.reverse()),
        ("no platform", |i| i.platforms.clear()),
        ("processor", |i| i.limits.cpu_seconds = 9),
        ("memory", |i| i.limits.memory_bytes = 9),
        ("time", |i| {
            i.limits.wall_timeout = Duration::from_millis(3001)
        }),
        ("output", |i| i.limits.max_output_bytes = 9),
        ("toolchain", |i| i.computer.toolchain = Known::Absent),
        ("empty", |i| {
            i.computer.toolchain = Known::Value(String::new())
        }),
        ("unknown", |i| i.computer.toolchain = Known::Unknown),
        ("rust", |i| {
            i.computer.rust = Known::Value("rustc 1.95.0".into())
        }),
        ("library", |i| {
            i.computer.standard_library = Known::Value(false)
        }),
        ("settings", |i| {
            i.computer.cargo_config_toml = Known::Value("d".into())
        }),
        ("moved settings", |i| {
            let computer = &mut i.computer;
            std::mem::swap(&mut computer.cargo_config_toml, &mut computer.cargo_config);
        }),
        ("download", |i| {
            let packages = [(package("serde"), true), (package("toml"), true)];
            i.computer.packages = Sorted::new(packages).unwrap();
        }),
        ("no package", |i| i.computer.packages = Sorted::default()),
        ("forced", |i| i.forced_runs = 1),
    ];
    let mut seen = BTreeSet::from([semantic().fingerprint()]);
    for (name, change) in changes {
        let mut input = semantic();
        change(&mut input);
        assert!(seen.insert(input.fingerprint()), "{name} changes nothing");
    }
    // The order in which files were found says nothing.
    let mut input = semantic();
    input.files = files(&[("src/lib.rs", "b"), ("Cargo.toml", "a")]);
    assert_eq!(input.fingerprint(), semantic().fingerprint());
}

#[test]
fn texts_and_model_count_for_the_vectors() {
    let input = |list: &[&str], model: &str| {
        VectorInput {
            texts: texts(list),
            model: model.into(),
        }
        .fingerprint()
    };
    let all = [
        input(&["a", "b"], "m"),
        input(&["a"], "m"),
        input(&[], "m"),
        input(&["a", "b"], "n"),
    ];
    assert_eq!(BTreeSet::from(all).len(), 4);
    assert_eq!(input(&["b", "a"], "m"), input(&["a", "b"], "m"));
}
