//! Whoever changes what is found must raise a number, or old results would go on answering
//! (ADR 0021, section 4).

use cie_core::{ProjectId, RevisionId, Stage, TenantId, TenantScope};
use cie_indexing::{Embedding, checked, words_of_text};
use cie_semantic::resolve;
use cie_sync::{CheckInput, Project, check, numbers};
use std::collections::BTreeMap;

const FILES: [(&str, &str); 9] = [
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
    ("broken/Cargo.toml", "[package"),
    ("broken/src/lib.rs", "fn half( {}\npub fn whole() {}\n"),
];

/// The numbers, and the hash of everything found with them. If only the hash is new, raise the
/// number of the part you changed: `PARSER_NUMBER`, `MANIFEST_NUMBER`, `READER_NUMBER`,
/// `RESOLVER_NUMBER`, `CHUNKER_VERSION`, `SPLITTER_NUMBER`, `NORMALISER_NUMBER`, `SET_FORMAT`,
/// `VECTOR_NUMBER`, or `GRAPH_MODEL_VERSION` for all facts. Then **add** both at the end. Never
/// change or remove an old line: results with these numbers are stored on computers of others.
const RECORDED: [(&str, &str); 15] = [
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
    (
        "graph=4 parser=3 manifests=1 normaliser=1 sets=3 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "d21639cdad775f9f3f6d77bf1b34f4df0de91ad960aba9f6dce02527eeb3bf4b",
    ),
    (
        "graph=4 parser=3 manifests=1 normaliser=1 sets=3 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "c534eaa93c1674cca6f742a2a4b6d5750da99caf2139723201c8c1f838fdbaea",
    ),
    (
        "vectors=1",
        "32f5bcdef1b5aacdbe1a98eaee98f5edb63ab50c98e5d8fc27df2bbdf7823f3f",
    ),
    (
        "graph=4 parser=3 manifests=2 normaliser=1 sets=3 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "49f044c298d0b14c52c9ea8c6e211831cf27225f4ed195c05bcfaed6c167a71a",
    ),
    (
        "graph=4 parser=3 manifests=2 normaliser=1 sets=3 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "bcf589d4740134a65955f32fef730ea867094cac0486233c832159949270482d",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=1 sets=3 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "122054018363e9f9e8545ad88d39917236162dc5a8375acee3ff9f285d5a2bcc",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=1 sets=3 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "bcf589d4740134a65955f32fef730ea867094cac0486233c832159949270482d",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=1 sets=4 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "b5397d2fc34ed48c81bbbb75abf3f471ece6f1d066fb35572c0fe43be4dac351",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=1 sets=4 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "6cc83c787d00e50b0970d2e01a9b237356ed8146bfe309a2c58965adc3d95791",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=2 sets=4 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "b5397d2fc34ed48c81bbbb75abf3f471ece6f1d066fb35572c0fe43be4dac351",
    ),
    (
        "graph=4 parser=4 manifests=2 normaliser=2 sets=4 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "6cc83c787d00e50b0970d2e01a9b237356ed8146bfe309a2c58965adc3d95791",
    ),
    (
        "graph=4 parser=5 manifests=2 normaliser=3 sets=4 documents=2 chunker=1 splitter=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "65ac33c43fe20e8154e0ffc000623cd24cf508d91ff337b6b71e332e908028ac",
    ),
    (
        "graph=4 parser=5 manifests=2 normaliser=3 sets=4 resolver=1 \
         bytes=8388608 milliseconds=2000 nodes=200000 depth=256",
        "6cc83c787d00e50b0970d2e01a9b237356ed8146bfe309a2c58965adc3d95791",
    ),
];

/// What is wrong with the records, or with what was found now.
fn fault(records: &[(&str, &str)], found: &[(String, String)]) -> Option<String> {
    let mut hashes = BTreeMap::new();
    for (numbers, hash) in records {
        if hashes
            .insert(*numbers, *hash)
            .is_some_and(|old| old != *hash)
        {
            return Some(format!("two different results have the numbers {numbers}"));
        }
    }
    let missing = found.iter().find(|(numbers, hash)| {
        let recorded = hashes.get(numbers.as_str());
        recorded != Some(&hash.as_str())
    })?;
    Some(format!("not recorded: {missing:#?}"))
}

#[test]
fn one_number_never_stands_for_two_results() {
    let found = |hash: &str| [("parser=1".to_owned(), hash.to_owned())];
    assert_eq!(fault(&[("parser=1", "a")], &found("a")), None);
    assert!(fault(&[("parser=1", "a")], &found("b")).is_some());
    // Adding the second result under the old numbers does not help.
    let both = [("parser=1", "a"), ("parser=1", "b")];
    assert!(fault(&both, &found("b")).is_some());
    let raised = [("parser=0", "a"), ("parser=1", "b")];
    assert_eq!(fault(&raised, &found("b")), None);
}

/// The model is asked nothing here: only what CIE does with its answer counts.
fn vectors() -> String {
    let embedding = |vector: &[f32]| Embedding {
        vector: vector.to_vec(),
        truncated: false,
    };
    let given = [[3.0, 4.0, 0.0], [0.1, -0.7, 1e-3]];
    let given = given.iter().map(|vector| embedding(vector)).collect();
    let made = checked(given, 2, 3).unwrap();
    let bytes = made.iter().flat_map(|e| &e.vector);
    let bytes: Vec<u8> = bytes.flat_map(|number| number.to_le_bytes()).collect();
    cie_ingestion::content_hash(&bytes)
}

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
    let gaps = project.gaps.iter().map(|gap| (&gap.path[..], gap.reason));
    let gaps: Vec<_> = gaps.collect();
    assert_eq!(gaps.len(), 2, "{gaps:?}");

    let documents = &project.documents;
    let mut syntax = project.batch.clone();
    syntax.entities.extend(documents.entities.clone());
    syntax.relationships.extend(documents.relationships.clone());
    syntax.evidence.extend(documents.evidence.clone());
    let entities = syntax.entities.iter();
    let known: BTreeMap<_, _> = entities.map(|e| (e.key.clone(), e.clone())).collect();
    // Without rust-analyzer, so that its version does not matter: guesses only.
    let nobody = cie_core::ProducerRef::new("nobody", "1");
    let semantic = project.with_input(|input| resolve(input, &[], &nobody).batch);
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
            permissions: &cie_evidence::Permissions::standard(),
            signers: &cie_sync::signers(stage, None),
        });
        let facts = facts.unwrap();
        let mut hashes: Vec<String> = facts.sets().keys().cloned().collect();
        let words = facts.texts().values().map(|text| words_of_text(text));
        hashes.extend(words.map(|words| format!("{words:?}")));
        // Without the messages, which come from other libraries.
        hashes.push(format!("{gaps:?}"));
        let hash = cie_ingestion::content_hash(hashes.join("\n").as_bytes());
        found.push((numbers(stage), hash));
    }
    found.push((numbers(Stage::Vectors), vectors()));
    assert_eq!(fault(&RECORDED, &found), None, "{found:#?}");
}
