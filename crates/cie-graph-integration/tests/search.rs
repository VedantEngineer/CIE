//! Search over PostgreSQL and the vector store in memory.

mod common;

use cie_core::{
    CandidateSource, EntityKind, EvidenceGrade, InclusionReason, RelationshipKind, RevisionId,
    RevisionRef, RuntimeMode, SemanticCoverage, TenantScope,
};
use cie_graph::{Direction, GraphStore, NameMatch, PostgresGraphStore};
use cie_indexing::{
    EmbeddingProvider, HashingEmbedding, MemoryVectorStore, PostgresChunkStore, SpaceId,
    index_chunks,
};
use cie_retrieval::{
    ContextRequest, NeighborhoodRequest, RetrievalError, Retriever, RevisionFilter, SubjectRequest,
};
use common::Project;
use common::db::{EphemeralPg, TestBlobStore, ingest_into, scope};
use std::path::Path;
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HEAD: &str = "main";

struct Setup {
    db: EphemeralPg,
    blobs: TestBlobStore,
    _folder: tempfile::TempDir,
    retriever: Retriever,
}

impl Setup {
    async fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let db = EphemeralPg::start().await?;
        let folder = tempfile::tempdir()?;
        let blobs = TestBlobStore::new(folder.path());
        let retriever = Retriever {
            graph: Arc::new(PostgresGraphStore::new(db.pool.clone())),
            chunks: Arc::new(PostgresChunkStore::new(db.pool.clone())),
            vectors: Arc::new(MemoryVectorStore::default()),
            embedder: Some(Arc::new(HashingEmbedding)),
            content: Arc::new(blobs.clone()),
        };
        Ok(Self {
            db,
            blobs,
            _folder: folder,
            retriever,
        })
    }

    /// Indexes the files and returns the revision and how many chunks were embedded.
    async fn index(
        &self,
        s: &TenantScope,
        files: &[(&str, &str)],
    ) -> Result<(RevisionId, usize), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        for (path, text) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new("")))?;
            std::fs::write(path, text)?;
        }
        let (revision, files) = ingest_into(&self.db, s, root.path(), &self.blobs).await?;
        let project = Project::at(s.clone(), revision.clone(), files);
        let batch = project.combined(&project.batch);
        let r = &self.retriever;
        r.graph.commit_extraction(s, &revision, &batch).await?;
        let embedded = index_chunks(
            &r.chunks,
            r.vectors.as_ref(),
            r.embedder.as_deref(),
            s,
            &revision,
            &project.chunks(true),
            Some(HEAD),
        )
        .await?;
        Ok((revision, embedded))
    }
}

fn workspace() -> RevisionRef {
    RevisionRef::Workspace {
        id: "project".into(),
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
    let setup = Setup::new().await?;
    let r = &setup.retriever;
    let s = scope("search");
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", LIB),
        ("src/farm.rs", FARM),
        ("docs/guide.md", GUIDE),
    ];
    let (_, embedded) = setup.index(&s, &files).await?;
    assert!(embedded >= 6, "{embedded}");
    let ask = |text: &str| ContextRequest::new(text);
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
    // No coverage was stored for this revision, so the answer cannot claim to be whole.
    assert_eq!(found.coverage, SemanticCoverage::Unknown);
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
    let (second, embedded) = setup.index(&s, &files).await?;
    assert_eq!(embedded, 1);
    for filter in [RevisionFilter::OverFetch, RevisionFilter::Head(HEAD.into())] {
        let mut request = ask("shear comb wool");
        request.filter = filter;
        let found = r.context_for_task(&s, &workspace(), &request).await?;
        assert_eq!(found.revision, second);
        let names = names(&found);
        assert!(
            names.contains(&"k::farm::comb_wool".to_owned()),
            "{names:?}"
        );
        assert!(
            !names.contains(&"k::farm::shear_wool".to_owned()),
            "{names:?}"
        );
    }

    // Another project sees nothing of this one, and an index is never assumed.
    let other = scope("search-other");
    let error = r.context_for_task(&other, &workspace(), &ask("gate")).await;
    assert!(matches!(error, Err(RetrievalError::UnknownRevision(_))));
    let (_, embedded) = setup.index(&other, &[("src/lib.rs", "fn a() {}")]).await?;
    assert_eq!(embedded, 1);
    let found = r
        .context_for_task(&other, &workspace(), &ask("gate wool a"))
        .await?;
    assert_eq!(names(&found), ["root::a"]);
    sqlx::query("UPDATE revision SET readiness = 'syntax_ready' WHERE project_id = $1")
        .bind(other.project_id.as_str())
        .execute(&setup.db.pool)
        .await?;
    let error = r.context_for_task(&other, &workspace(), &ask("gate")).await;
    assert!(matches!(error, Err(RetrievalError::NotIndexed(_))));
    let space = r.chunks.active_space(&s).await?;
    assert_eq!(space, Some(HashingEmbedding.space()));
    assert_ne!(space, Some(SpaceId("other".into())));
    Ok(())
}

#[tokio::test]
async fn search_works_without_a_model() -> TestResult {
    let mut setup = Setup::new().await?;
    let s = scope("no-model");
    let files = [("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)];
    setup.index(&s, &files).await?;
    let ask = ContextRequest::new("open the gate");
    let at = workspace();
    let with = setup.retriever.context_for_task(&s, &at, &ask).await?;

    // An index made with a model does not answer for one without, and the other way round.
    setup.retriever.embedder = None;
    let error = setup.retriever.context_for_task(&s, &at, &ask).await;
    assert!(matches!(error, Err(RetrievalError::NotIndexed(_))));
    let (_, new) = setup.index(&s, &files).await?;
    assert!(new > 0);
    let r = &setup.retriever;
    let found = r.context_for_task(&s, &at, &ask).await?;
    assert_eq!(found.items[0].entity, with.items[0].entity);
    assert_eq!(found.items[0].reasons.len(), 1);
    assert_eq!(r.chunks.active_space(&s).await?, Some(SpaceId::of(None)));
    let (_, new) = setup.index(&s, &files).await?;
    assert_eq!(new, 0);
    Ok(())
}

#[tokio::test]
async fn names_paths_and_connections_are_looked_up() -> TestResult {
    let setup = Setup::new().await?;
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
        (
            "k::farm::shear_wol",
            vec![(NameMatch::Similar, "k::farm::shear_wool")],
        ),
    ] {
        let found = r.symbol_lookup(&s, &at, query, 1).await?;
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
    ] {
        let found = r.path_lookup(&s, &at, query, 9).await?;
        let found: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(found, expected, "{query}");
    }

    // The package `serde` is needed by the declaration, and that by `k`.
    let serde = r.symbol_lookup(&s, &at, "pkg:cargo/serde", 1).await?;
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

    let dog = &r.symbol_lookup(&s, &at, "Dog", 1).await?[0].1;
    let mut request = NeighborhoodRequest {
        subject: SubjectRequest::new(dog.key.clone()),
        direction: Direction::Outgoing,
        kinds: vec![RelationshipKind::Contains],
        runtime: RuntimeMode::Exclude,
    };
    let found = r.neighborhood(&s, &at, &request).await?;
    assert_eq!(found.items[1].text, "pub fn bark(&self) -> u8 { 7 }");
    request.subject.subject = cie_core::EntityKey::from_raw("unknown");
    assert!(r.neighborhood(&s, &at, &request).await?.items.is_empty());
    Ok(())
}
