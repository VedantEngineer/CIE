//! Whoever changes what is found must raise a number, or old results would go on answering
//! (ADR 0021, section 4).

use cie_core::{ProjectId, RevisionId, Stage, TenantId, TenantScope};
use cie_indexing::words_of_text;
use cie_semantic::resolve;
use cie_sync::{CheckInput, Project, check, numbers};
use std::collections::BTreeMap;

const FILES: [(&str, &str); 7] = [
    (
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n\
         helper = { path = \"helper\" }\n[workspace]\nmembers = [\"helper\"]\n",
    ),
    (
        "Cargo.lock",
        "version = 4\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\n\
         dependencies = [\"serde\", \"helper\"]\n[[package]]\nname = \"helper\"\n\
         version = \"0.1.0\"\n[[package]]\nname = \"serde\"\nversion = \"1.0.2\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    ),
    (
        "helper/Cargo.toml",
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
    ),
    ("helper/src/lib.rs", "pub fn help() {}\n"),
    (
        "src/lib.rs",
        "//! Shapes, see `Shape`.\nmod shape;\nuse helper::help;\nuse serde::Serialize;\n\
         use shape::{Shape, Square};\n\n/// Measures with [`Shape::area`].\n\
         pub fn measure<T: Shape>(shape: &T) -> u32\nwhere\n    T: Copy,\n{\n    help();\n    \
         shape.area()\n}\n\n#[cfg(unix)]\nfn os() {}\n#[cfg(windows)]\nfn os() {}\n\n\
         #[test]\nfn measures() {\n    measure(&Square(2));\n}\n",
    ),
    (
        "src/shape.rs",
        "pub trait Shape {\n    type Unit;\n    fn area(&self) -> u32;\n}\n\n\
         #[derive(Clone, Copy)]\npub struct Square(pub u32);\n\nimpl Shape for Square {\n    \
         type Unit = u32;\n    fn area(&self) -> u32 {\n        self.0 * self.0\n    }\n}\n\n\
         impl Square {\n    pub fn double(self) -> Self {\n        Self(self.0 * 2)\n    }\n}\n",
    ),
    (
        "README.md",
        "# Demo\n\nUse `demo::measure`, or [the shapes](src/shape.rs).\n\n## Limits\n\n\
         `os` depends on the system.\n",
    ),
];

/// The numbers, and the hash of everything found with them. If only the hash is new, raise the
/// number of the part you changed: `PARSER_NUMBER`, `MANIFEST_NUMBER`, `READER_NUMBER`,
/// `RESOLVER_NUMBER`, `CHUNKER_VERSION`, `SPLITTER_NUMBER`, or `GRAPH_MODEL_VERSION` for all of them. Then write both here.
const RECORDED: [(&str, &str); 2] = [
    (
        "graph=4 parser=3 manifests=1 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "d21639cdad775f9f3f6d77bf1b34f4df0de91ad960aba9f6dce02527eeb3bf4b",
    ),
    (
        "graph=4 parser=3 manifests=1 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "c534eaa93c1674cca6f742a2a4b6d5750da99caf2139723201c8c1f838fdbaea",
    ),
];

#[test]
fn other_facts_need_another_number() {
    let scope = TenantScope::new(TenantId::from_raw("t"), ProjectId::from_raw("p"));
    let files: Vec<(String, Vec<u8>)> = FILES
        .iter()
        .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec()))
        .collect();
    let id = |path: &str, bytes: &[u8]| {
        let hash = cie_ingestion::content_hash(bytes);
        cie_core::ids::derive_artifact_id(&scope.project_id, path, &hash)
    };
    let ids: BTreeMap<_, _> = files.iter().map(|(p, b)| (p.clone(), id(p, b))).collect();
    let project = Project::at(scope.clone(), RevisionId::from_raw("r"), files);
    let project = project.in_repository("demo");
    assert_eq!(project.problems, Vec::<String>::new());

    let documents = &project.documents;
    let mut syntax = project.batch.clone();
    syntax.entities.extend(documents.entities.clone());
    syntax.relationships.extend(documents.relationships.clone());
    syntax.evidence.extend(documents.evidence.clone());
    let entities = syntax.entities.iter();
    let known: BTreeMap<_, _> = entities.map(|e| (e.key.clone(), e.clone())).collect();
    // Without rust-analyzer, so that its version does not matter: guesses only.
    let nobody = cie_core::ProducerRef::new("nobody", "1");
    let mut semantic = project.with_input(|input| resolve(input, &[], &nobody).batch);
    semantic.entities.clear();
    assert!(!semantic.relationships.is_empty());

    let none = BTreeMap::new();
    let chunks = project.chunks(true);
    let stages = [
        (Stage::Syntax, &syntax, &none),
        (Stage::Semantic, &semantic, &known),
    ];
    let mut found = Vec::new();
    for (stage, batch, known) in stages {
        let facts = check(&CheckInput {
            scope: &scope,
            revision: &project.revision,
            stage,
            batch,
            symbols: Vec::new(),
            chunks: if stage == Stage::Syntax { &chunks } else { &[] },
            known,
            files: &ids,
            trusted: &[],
        });
        let facts = facts.unwrap();
        let mut hashes: Vec<String> = facts.sets().keys().cloned().collect();
        let words = facts.texts().values().map(|text| words_of_text(text));
        hashes.extend(words.map(|words| format!("{words:?}")));
        let hash = cie_ingestion::content_hash(hashes.join("\n").as_bytes());
        found.push((numbers(stage), hash));
    }
    for ((numbers, hash), recorded) in found.iter().zip(RECORDED) {
        assert_eq!((numbers.as_str(), hash.as_str()), recorded, "{found:#?}");
    }
}
