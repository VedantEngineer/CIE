//! Search in the project file.

mod common;

use cie_core::{
    CandidateSource, EmbeddingUse, EntityKind, EvidenceGrade, InclusionReason, RelationshipKind,
    RevisionId, RuntimeMode, SemanticCoverage, Stage, TenantScope,
};
use cie_graph::{Direction, NameMatch};
use cie_indexing::{Embedding, EmbeddingProvider, HashingEmbedding, IndexingError};
use cie_retrieval::{
    ContextRequest, NeighborhoodRequest, RetrievalError, Retriever, SubjectRequest,
};
use cie_sqlite_store::SqliteStore;
use cie_sync::{EmbeddingOutcome, IndexReport, Indexer, SyncStore};
use common::file::{Guesses, accept, scope, workspace, write};
use sqlx::{Connection, SqliteConnection};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Setup {
    folder: tempfile::TempDir,
    store: SqliteStore,
    retriever: Retriever,
}

impl Setup {
    fn new() -> Result<Self, std::io::Error> {
        let folder = tempfile::tempdir()?;
        let store = SqliteStore::new(folder.path());
        let retriever = Retriever {
            snapshots: Arc::new(store.clone()),
            embedder: Some(Arc::new(HashingEmbedding)),
        };
        Ok(Self {
            folder,
            store,
            retriever,
        })
    }

    /// The same files, opened by a program that has just started.
    async fn restart(&mut self) {
        self.store.close().await;
        self.store = SqliteStore::new(self.folder.path());
        self.retriever.snapshots = Arc::new(self.store.clone());
    }

    fn file(&self, s: &TenantScope) -> PathBuf {
        let folder = self.folder.path().join(s.tenant_id.as_str());
        folder.join(format!("{}.db", s.project_id))
    }

    /// Indexes the files.
    async fn index(
        &self,
        s: &TenantScope,
        files: &[(&str, &str)],
    ) -> Result<(RevisionId, IndexReport), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        write(root.path(), files)?;
        let (revision, _) = accept(&self.store, s, root.path()).await?;
        let indexer = Indexer {
            store: &self.store,
            provider: &Guesses::default(),
            embedder: self.retriever.embedder.as_deref(),
        };
        let report = indexer.index(s, &revision).await?;
        assert_eq!(self.store.check(s).await?, Vec::<String>::new());
        Ok((revision, report))
    }

    async fn chunks(
        &self,
        s: &TenantScope,
        revision: &RevisionId,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        let snapshot = self.store.snapshot(s, revision).await?;
        Ok(snapshot.ok_or("not indexed")?.chunks().await?.len())
    }
}

fn complete(embedded: usize) -> EmbeddingOutcome {
    EmbeddingOutcome::Complete {
        embedded,
        truncated: 0,
    }
}

const USED: EmbeddingUse = EmbeddingUse::Used {
    question_truncated: false,
};

fn unavailable(bundle: &cie_core::ContextBundle, part: &str) -> bool {
    matches!(&bundle.embedding, EmbeddingUse::Unavailable { reason } if reason.contains(part))
}

/// The stub under another name, which can stop working.
struct Fragile {
    name: &'static str,
    /// Texts it still embeds before every call fails.
    left: Mutex<usize>,
    /// Longer texts are cut off.
    reads: usize,
}

impl Fragile {
    fn new(name: &'static str, left: usize) -> Arc<Self> {
        let left = Mutex::new(left);
        Arc::new(Self {
            name,
            left,
            reads: 200,
        })
    }

    fn take(&self, texts: usize) -> Result<(), IndexingError> {
        let mut left = self.left.lock().expect("lock");
        let rest = left.checked_sub(texts);
        *left = rest.ok_or_else(|| IndexingError::Embedding("the model broke".into()))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for Fragile {
    fn model(&self) -> &str {
        self.name
    }
    fn dimension(&self) -> usize {
        HashingEmbedding.dimension()
    }
    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Embedding>, IndexingError> {
        self.take(texts.len())?;
        let mut out = HashingEmbedding.embed_documents(texts).await?;
        for (embedding, text) in out.iter_mut().zip(texts) {
            embedding.truncated = text.len() > self.reads;
        }
        Ok(out)
    }
    async fn embed_query(&self, text: &str) -> Result<Embedding, IndexingError> {
        self.take(1)?;
        let mut out = HashingEmbedding.embed_query(text).await?;
        out.truncated = text.len() > self.reads;
        Ok(out)
    }
}

const MANIFEST: &str = "[package]\nname='k'\nversion='0.1.0'\n[dependencies]\nserde='1'\n";
const LIB: &str = "//! Counts sheep.\n\npub mod farm;\n\n/// Opens the gate for the flock.\n\
                   pub fn open_gate() { let x = 1; }\n\npub struct Dog;\n\nimpl Dog {\n    \
                   /// Uses [`open_gate`].\n    pub fn bark(&self) -> u8 { 7 }\n}\n";
const FARM: &str = "pub fn shear_wool() -> u8 { 3 }\n";
const GUIDE: &str = "# Guide\n\nHow to feed llamas. See `farm::shear_wool`.\n";

#[tokio::test]
async fn answers_come_from_the_requested_revision_and_say_why() -> TestResult {
    let setup = Setup::new()?;
    let r = &setup.retriever;
    let s = scope("search");
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", LIB),
        ("src/farm.rs", FARM),
        ("docs/guide.md", GUIDE),
    ];
    let (first, report) = setup.index(&s, &files).await?;
    let all = setup.chunks(&s, &first).await?;
    assert!(all >= 6, "{all}");
    assert_eq!(report.vectors, complete(all));
    let ask = |text: &str| {
        let mut request = ContextRequest::new(text);
        request.sources.sparse = true;
        request.sources.name = true;
        request
    };
    let names = |bundle: &cie_core::ContextBundle| -> Vec<String> {
        let names = bundle.items.iter().map(|i| i.qualified_name.clone());
        names.collect()
    };

    // The text is the chunk, with its comment, and the span says where it stands.
    let found = r
        .context_for_task(&s, &workspace(), &ask("open the gate"))
        .await?;
    let first = &found.items[0];
    assert_eq!(first.qualified_name, "k::open_gate");
    assert_eq!(first.path.as_deref(), Some("src/lib.rs"));
    assert!(
        first.text.starts_with("/// Opens the gate"),
        "{}",
        first.text
    );
    let span = first.span.as_ref().expect("span");
    assert_eq!(
        &LIB[span.start_byte as usize..span.end_byte as usize],
        first.text
    );
    assert_eq!((span.start_line, span.start_col, span.end_line), (5, 1, 6));
    let sparse = InclusionReason::Match {
        source: CandidateSource::Sparse,
        rank: 1,
    };
    assert!(first.reasons.contains(&sparse), "{:?}", first.reasons);
    // The graph takes part only when asked to.
    assert_eq!(found.coverage, SemanticCoverage::NotNeeded);

    // Only the graph knows that the guide leads to this function.
    let mut llamas = ask("feed llamas");
    llamas.sources.graph = true;
    let found = r.context_for_task(&s, &workspace(), &llamas).await?;
    assert_eq!(found.items[0].qualified_name, "docs/guide.md#Guide");
    // The stand-in indexes no file, and the answer says so.
    let nothing = SemanticCoverage::Partial {
        unindexed_files: 2,
        unresolved_calls: 0,
    };
    assert_eq!(found.coverage, nothing);
    let wool = found
        .items
        .iter()
        .find(|i| i.qualified_name == "k::farm::shear_wool");
    let wool = wool.expect("reached through the graph");
    assert!(wool.reasons.iter().any(|reason| matches!(
        reason,
        InclusionReason::Path {
            kind: RelationshipKind::Documents,
            outgoing: true,
            grade: Some(EvidenceGrade::Declared),
            depth: 1,
            ..
        }
    )));
    assert_eq!(wool.text, FARM.trim_end());
    llamas.sources.graph = false;
    llamas.sources.dense = false;
    let found = r.context_for_task(&s, &workspace(), &llamas).await?;
    assert_eq!(names(&found), ["docs/guide.md#Guide"]);
    assert_eq!(found.coverage, SemanticCoverage::NotNeeded);

    // Limits are reported.
    let mut small = ask("open the gate");
    small.max_items = 1;
    let found = r.context_for_task(&s, &workspace(), &small).await?;
    assert!(found.truncated && found.items.len() == 1);
    small.max_items = 9;
    small.max_bytes = 10;
    let found = r.context_for_task(&s, &workspace(), &small).await?;
    assert!(found.truncated && found.items.is_empty());

    // A new revision: one function is renamed. Only new text is embedded.
    let new_farm = "pub fn comb_wool() -> u8 { 3 }\n";
    let mut files = files;
    files[2].1 = new_farm;
    let (second, report) = setup.index(&s, &files).await?;
    assert_eq!(report.vectors, complete(1));
    let found = r
        .context_for_task(&s, &workspace(), &ask("shear comb wool"))
        .await?;
    assert_eq!(found.revision, second);
    let found = names(&found);
    let has = |name: &str| found.iter().any(|found| found == name);
    assert!(has("k::farm::comb_wool") && !has("k::farm::shear_wool"));

    // Another project sees nothing of this one, and an index is never assumed.
    let other = scope("search-other");
    let error = r.context_for_task(&other, &workspace(), &ask("gate")).await;
    assert!(matches!(error, Err(RetrievalError::UnknownRevision(_))));
    let root = tempfile::tempdir()?;
    write(root.path(), &[("src/lib.rs", "fn b() {}")])?;
    accept(&setup.store, &other, root.path()).await?;
    let error = r.context_for_task(&other, &workspace(), &ask("gate")).await;
    let stage = Stage::Syntax;
    assert!(matches!(error, Err(RetrievalError::NotReady { stage: s, .. }) if s == stage));
    let (_, report) = setup.index(&other, &[("src/lib.rs", "fn a() {}")]).await?;
    assert_eq!(report.vectors, complete(1));
    let found = r
        .context_for_task(&other, &workspace(), &ask("gate wool a"))
        .await?;
    assert_eq!(names(&found), ["root::a"]);
    Ok(())
}

#[tokio::test]
async fn a_missing_or_failing_model_leaves_the_other_searches_working() -> TestResult {
    let mut setup = Setup::new()?;
    let s = scope("fragile");
    let at = workspace();
    let files = [("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)];
    let ask = ContextRequest::new("open the gate");

    // No model.
    setup.retriever.embedder = None;
    let (first, report) = setup.index(&s, &files).await?;
    let all = setup.chunks(&s, &first).await?;
    assert!(all > 0 && report.vectors == EmbeddingOutcome::NoModel);
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.items[0].qualified_name, "k::open_gate");
    assert!(unavailable(&found, "no embedding model"));

    // It fails while indexing.
    let model = Fragile::new("fragile", 0);
    setup.retriever.embedder = Some(model.clone());
    let (_, report) = setup.index(&s, &files).await?;
    let EmbeddingOutcome::Failed { embedded, reason } = &report.vectors else {
        panic!("{report:?}");
    };
    assert!(*embedded == 0 && reason.contains("the model broke"));
    *model.left.lock().expect("lock") = 1;
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.items[0].qualified_name, "k::open_gate");
    assert!(unavailable(&found, "vectors"));

    // It works again, and then fails on a question.
    *model.left.lock().expect("lock") = all + 1;
    let (_, report) = setup.index(&s, &files).await?;
    assert_eq!(report.vectors, complete(all));
    let r = &setup.retriever;
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.embedding, USED);
    let only_dense = |reason: &InclusionReason| {
        let source = CandidateSource::Dense;
        matches!(reason, InclusionReason::Match { source: s, .. } if *s == source)
    };
    let mut reasons = found.items.iter().flat_map(|item| &item.reasons);
    assert!(reasons.all(only_dense));
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.items[0].qualified_name, "k::open_gate");
    assert!(unavailable(&found, "the model broke"));

    // While the newest revision has no vectors, the one before answers by meaning.
    let changed = [
        files[0],
        ("src/lib.rs", "/// Opens a door.\nfn open_door() {}\n"),
    ];
    let (second, report) = setup.index(&s, &changed).await?;
    assert!(matches!(report.vectors, EmbeddingOutcome::Failed { .. }));
    *model.left.lock().expect("lock") = 1;
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!((found.revision, found.embedding), (first, USED));
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.revision, second, "words need no vectors");

    // Names and the graph never needed it.
    setup.index(&s, &files).await?;
    let gate = r.symbol_lookup(&s, &at, "open_gate", 1).await?.found;
    let request = SubjectRequest::new(gate[0].1.key.clone());
    let found = r.impact_of(&s, &at, &request).await?;
    assert_eq!(found.embedding, EmbeddingUse::NotRequested);
    Ok(())
}

#[tokio::test]
async fn indexing_goes_on_where_the_model_stopped() -> TestResult {
    let mut setup = Setup::new()?;
    let s = scope("resume");
    let code: String = (0..100).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let files = [("src/lib.rs", code.as_str())];
    let model = Fragile::new("fragile", 70);
    setup.retriever.embedder = Some(model.clone());
    let (revision, report) = setup.index(&s, &files).await?;
    let EmbeddingOutcome::Failed { embedded, .. } = report.vectors else {
        panic!("{report:?}");
    };
    let all = setup.chunks(&s, &revision).await?;
    assert!(embedded > 0 && embedded < all);
    *model.left.lock().expect("lock") = 1_000;
    let (_, again) = setup.index(&s, &files).await?;
    assert_eq!(again.vectors, complete(all - embedded));
    Ok(())
}

#[tokio::test]
async fn cut_off_texts_are_reported_and_vectors_outlive_the_program() -> TestResult {
    let mut setup = Setup::new()?;
    let s = scope("observable");
    let at = workspace();
    let ask = ContextRequest::new("open the gate");
    let long = format!(
        "fn open_gate() {{ {} }}\nfn b() {{}}\n",
        "step(); ".repeat(40)
    );
    let files = [("src/lib.rs", long.as_str())];
    let model = Fragile::new("fragile", 1_000);
    setup.retriever.embedder = Some(model.clone());

    // The report says it, and says it again when nothing new was embedded.
    let mut revision = None;
    for expected in [2, 0] {
        let (id, report) = setup.index(&s, &files).await?;
        let complete = EmbeddingOutcome::Complete {
            embedded: expected,
            truncated: 1,
        };
        assert_eq!(report.vectors, complete);
        revision = Some(id);
    }
    let revision = revision.expect("indexed");
    let r = &setup.retriever;
    let store = &setup.store;
    let cut = store
        .truncated_chunks(&s, &revision, &model.space())
        .await?;
    let mut chunks = store.snapshot(&s, &revision).await?.expect("indexed");
    let mut chunks = chunks.chunks().await?;
    chunks.retain(|chunk| cut.contains(&chunk.id));
    assert!(chunks.len() == 1 && chunks[0].end_byte > 200, "{chunks:?}");
    assert_eq!(store.models(&s).await?[0].truncated_chunks, 1);
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.embedding, USED);
    let long_question = ContextRequest::new("open the gate ".repeat(40));
    let found = r.context_for_task(&s, &at, &long_question).await?;
    let question_truncated = true;
    assert_eq!(found.embedding, EmbeddingUse::Used { question_truncated });

    // Nothing is computed again after a restart.
    let before = setup.retriever.context_for_task(&s, &at, &ask).await?;
    setup.restart().await;
    *model.left.lock().expect("lock") = 1;
    let mut after = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert_eq!(after.embedding, USED);
    // Only the age of the answer goes on.
    after.standing.age_ms = before.standing.age_ms;
    assert_eq!(after, before);
    let (_, report) = setup.index(&s, &files).await?;
    assert!(matches!(
        report.vectors,
        EmbeddingOutcome::Complete { embedded: 0, .. }
    ));
    Ok(())
}

#[tokio::test]
async fn a_model_is_changed_only_on_purpose() -> TestResult {
    let mut setup = Setup::new()?;
    let s = scope("change");
    let at = workspace();
    let ask = ContextRequest::new("open the gate");
    let mut files = [("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)];
    let old = Fragile::new("old", 1_000);
    let new = Fragile::new("new", 1_000);
    setup.retriever.embedder = Some(old.clone());
    setup.index(&s, &files).await?;

    // Another model in the settings embeds nothing by itself.
    files[1].1 = "/// Opens the gate.\npub fn open_gate() {}\n";
    setup.retriever.embedder = Some(new.clone());
    let (_, report) = setup.index(&s, &files).await?;
    assert!(
        matches!(&report.vectors, EmbeddingOutcome::Failed { reason, .. }
            if reason.contains("not enabled"))
    );
    assert_eq!(*new.left.lock().expect("lock"), 1_000);
    let store = &setup.store;
    let error = store.activate_model(&s, &new.space()).await;
    assert!(error.is_err());
    let spaces = store.models(&s).await?;
    assert!(spaces.len() == 1 && spaces[0].active);
    assert_eq!(
        (spaces[0].embedded_revisions, spaces[0].searchable_revisions),
        (1, 2)
    );

    // Once enabled it fills its own space, while the old one still answers.
    store.enable_model(&s, new.as_ref()).await?;
    let (_, report) = setup.index(&s, &files).await?;
    assert!(matches!(report.vectors, EmbeddingOutcome::Complete { embedded, .. } if embedded > 0));
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert!(unavailable(&found, "not active"));
    assert_eq!(found.items[0].qualified_name, "k::open_gate");
    setup.retriever.embedder = Some(old.clone());
    setup.index(&s, &files).await?;
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.embedding, USED);

    store.activate_model(&s, &new.space()).await?;
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert!(unavailable(&found, "not active"));
    setup.retriever.embedder = Some(new.clone());
    let found = setup.retriever.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.embedding, USED);

    // The status shows the revision that was left behind.
    let spaces = store.models(&s).await?;
    let status = spaces.iter().find(|status| status.active).expect("active");
    assert_eq!(status.space, new.space());
    assert_eq!(
        (status.embedded_revisions, status.searchable_revisions),
        (1, 2)
    );
    Ok(())
}

#[tokio::test]
async fn names_paths_and_connections_are_looked_up() -> TestResult {
    let setup = Setup::new()?;
    let r = &setup.retriever;
    let s = scope("lookup");
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", LIB),
        ("src/farm.rs", FARM),
        ("src/a_b.rs", ""),
        ("src/axb.rs", ""),
    ];
    setup.index(&s, &files).await?;
    let at = workspace();

    for (query, expected) in [
        ("k::Dog::bark", vec![(NameMatch::Exact, "k::Dog::bark")]),
        ("Dog::bark", vec![(NameMatch::End, "k::Dog::bark")]),
        ("bark", vec![(NameMatch::End, "k::Dog::bark")]),
        ("k::bark", vec![(NameMatch::Parts, "k::Dog::bark")]),
        ("Cat::bark", vec![]),
        ("'; DROP TABLE entity; --", vec![]),
        (
            "k::farm::shear_wol",
            vec![(NameMatch::Similar, "k::farm::shear_wool")],
        ),
    ] {
        let found = r.symbol_lookup(&s, &at, query, 1).await?.found;
        let found: Vec<_> = found
            .iter()
            .map(|(rank, info)| (*rank, info.qualified_name.as_str()))
            .filter(|found| !expected.is_empty() || found.0 != NameMatch::Similar)
            .collect();
        assert_eq!(found, expected, "{query}");
    }

    for (query, expected) in [
        ("lib.rs", vec!["src/lib.rs"]),
        ("a_b", vec!["src/a_b.rs"]),
        (
            "src/",
            vec!["src/a_b.rs", "src/axb.rs", "src/lib.rs", "src/farm.rs"],
        ),
        ("%", vec![]),
        ("nowhere", vec![]),
        ("' OR 1=1 --", vec![]),
    ] {
        let found = r.path_lookup(&s, &at, query, 9).await?.found;
        let found: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(found, expected, "{query}");
    }

    // The package `serde` is needed by the declaration, and that by `k`.
    let serde = r.symbol_lookup(&s, &at, "pkg:cargo/serde", 1).await?.found;
    let serde = &serde[0].1;
    assert_eq!(serde.kind, EntityKind::Package);
    let request = SubjectRequest::new(serde.key.clone());
    let found = r.dependents_of(&s, &at, &request).await?;
    let names: Vec<_> = found
        .items
        .iter()
        .map(|i| i.qualified_name.as_str())
        .collect();
    assert_eq!(
        names,
        ["pkg:cargo/serde", "Cargo.toml#dependencies.serde", "k"]
    );
    assert_eq!(found.items[0].reasons, [InclusionReason::Subject]);
    assert!(!found.truncated);
    assert_eq!(found.coverage, SemanticCoverage::NotNeeded);
    let found = r.impact_of(&s, &at, &request).await?;
    assert_eq!(found.items.len(), 3);

    let dog = &r.symbol_lookup(&s, &at, "Dog", 1).await?.found[0].1;
    let mut request = NeighborhoodRequest {
        subject: SubjectRequest::new(dog.key.clone()),
        direction: Direction::Outgoing,
        kinds: vec![RelationshipKind::Contains],
        runtime: RuntimeMode::Exclude,
    };
    let found = r.neighborhood(&s, &at, &request).await?;
    assert_eq!(found.items[1].text, "pub fn bark(&self) -> u8 { 7 }");
    request.subject.subject = cie_core::EntityKey::from_raw("unknown");
    let unknown = r.neighborhood(&s, &at, &request).await;
    assert!(matches!(unknown, Err(RetrievalError::UnknownEntity(_))));
    Ok(())
}

/// An empty text would look like an entity without code.
#[tokio::test]
async fn a_missing_content_is_an_error() -> TestResult {
    let setup = Setup::new()?;
    let s = scope("damaged");
    setup.index(&s, &[("src/lib.rs", LIB)]).await?;
    let r = &setup.retriever;
    let gate = r
        .symbol_lookup(&s, &workspace(), "open_gate", 1)
        .await?
        .found;
    let file = setup.file(&s);
    let mut other = SqliteConnection::connect(&format!("sqlite:{}", file.display())).await?;
    sqlx::query("DELETE FROM content")
        .execute(&mut other)
        .await?;
    let ask = ContextRequest::new("open the gate");
    let error = r.context_for_task(&s, &workspace(), &ask).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("lost its content"), "{error}");
    let request = SubjectRequest::new(gate[0].1.key.clone());
    assert!(r.impact_of(&s, &workspace(), &request).await.is_err());
    Ok(())
}

#[tokio::test]
async fn the_check_names_damaged_facts_words_and_vectors() -> TestResult {
    for (damage, named) in [
        (
            "DELETE FROM set_chunk WHERE chunk_id = (SELECT min(chunk_id) FROM set_chunk)",
            "facts",
        ),
        ("DELETE FROM set_entity", "chunks belong to an entity"),
        ("DELETE FROM text", "chunks have no text"),
        (
            "DELETE FROM text_word WHERE text_no = 1",
            "texts lack words",
        ),
        (
            "DELETE FROM term WHERE term_no = 1",
            "words of texts are unknown",
        ),
        (
            "DELETE FROM text_vector WHERE text_no = 1",
            "have no vector",
        ),
        ("UPDATE text_vector SET vector = x'00'", "the wrong size"),
        ("DELETE FROM embedding_space", "an unknown model"),
        (
            "UPDATE result SET texts = zeroblob(32) WHERE stage = 2",
            "do not fit",
        ),
        (
            "UPDATE result SET code = zeroblob(32) WHERE stage = 1",
            "do not fit",
        ),
    ] {
        let setup = Setup::new()?;
        let s = scope("damages");
        setup.index(&s, &[("src/lib.rs", LIB)]).await?;
        let address = format!("sqlite:{}", setup.file(&s).display());
        let mut other = SqliteConnection::connect(&address).await?;
        sqlx::raw_sql("PRAGMA foreign_keys = OFF")
            .execute(&mut other)
            .await?;
        sqlx::raw_sql(damage).execute(&mut other).await?;
        let found = setup.store.check(&s).await?;
        assert!(
            found.iter().any(|text| text.contains(named)),
            "{damage}: {found:?}"
        );
    }
    Ok(())
}
