//! Measures search on walkdir (ADR 0020). `CIE_SEARCH_PROJECT=<folder>` measures
//! another Rust project instead, with its documentation as the questions.
//! Needs rust-analyzer; skipped without it unless `CIE_REQUIRE_RUST_ANALYZER` is set.

mod common;

use cie_core::{ContextBundle, EntityKind, EvidenceGrade, RelationshipKind, RevisionRef};
use cie_core::{RuntimeMode, TenantScope};
use cie_graph::{Direction, GraphStore, PostgresGraphStore};
use cie_indexing::{HashingEmbedding, MemoryVectorStore, PostgresChunkStore, index_chunks};
use cie_retrieval::{
    ContextRequest, NeighborhoodRequest, Retriever, RevisionFilter, SearchSources, SubjectRequest,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use common::db::{EphemeralPg, TestBlobStore, ingest_into, scope};
use common::{Project, registrations};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Labels {
    queries: Vec<Label>,
}

#[derive(Deserialize)]
struct Label {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    query: String,
    min_grade: Option<String>,
    anchor: Option<String>,
    relevant_entities: Vec<String>,
}

struct Question {
    text: String,
    min_grade: EvidenceGrade,
    relevant: BTreeSet<String>,
}

const NONE: SearchSources = SearchSources {
    dense: false,
    sparse: false,
    name: false,
    graph: false,
};

/// Recall at 5 and 10, precision at 5, and the mean of 1 / rank of the first hit.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Scores {
    recall_5: f64,
    recall_10: f64,
    precision_5: f64,
    first: f64,
}

fn score(found: &[String], relevant: &BTreeSet<String>) -> Scores {
    let hits = |k: usize| {
        let top: BTreeSet<_> = found.iter().take(k).collect();
        relevant.iter().filter(|name| top.contains(name)).count() as f64
    };
    let first = found.iter().position(|name| relevant.contains(name));
    Scores {
        recall_5: hits(5) / relevant.len() as f64,
        recall_10: hits(10) / relevant.len() as f64,
        precision_5: hits(5) / 5.0,
        first: first.map_or(0.0, |at| 1.0 / (at + 1) as f64),
    }
}

fn names(bundle: &ContextBundle) -> Vec<String> {
    let names = bundle.items.iter().map(|i| i.qualified_name.clone());
    names.collect()
}

struct Bench {
    retriever: Retriever,
    scope: TenantScope,
    at: RevisionRef,
    project: Project,
}

impl Bench {
    /// `docs: false` leaves documentation out of chunks and graph.
    async fn new(
        db: &EphemeralPg,
        provider: &RustAnalyzerProvider,
        root: &Path,
        blobs: &TestBlobStore,
        docs: [bool; 2],
    ) -> AnyResult<Vec<Self>> {
        let mut out = Vec::new();
        let mut semantic = None;
        for docs in docs {
            let s = scope(&format!("search-benchmark-{docs}"));
            let (revision, files) = ingest_into(db, &s, root, blobs).await?;
            let mut project = Project::at(s.clone(), revision.clone(), files);
            if !docs {
                project.documents = Default::default();
            }
            if semantic.is_none() {
                semantic = Some(provider.index(&project.project_files())?);
            }
            let indexes = semantic.as_deref().unwrap_or_default();
            let resolved =
                project.with_input(|input| cie_semantic::resolve(input, indexes, &provider.id()));
            let batch = project.combined(&resolved.batch);
            let pool = || db.pool.clone();
            let graph = PostgresGraphStore::with_producers(pool(), registrations(provider.id()));
            graph.commit_extraction(&s, &revision, &batch).await?;
            let coverage = project.coverage(&resolved.stats);
            graph.commit_coverage(&s, &revision, &coverage).await?;
            let retriever = Retriever {
                graph: Arc::new(graph),
                chunks: Arc::new(PostgresChunkStore::new(pool())),
                vectors: Arc::new(MemoryVectorStore::default()),
                embedder: Arc::new(HashingEmbedding),
                content: Arc::new(blobs.clone()),
            };
            let chunks = project.chunks(docs);
            index_chunks(
                &retriever.chunks,
                retriever.vectors.as_ref(),
                retriever.embedder.as_ref(),
                &s,
                &revision,
                &chunks,
                Some("main"),
            )
            .await?;
            println!(
                "docs={docs} files={} chunks={}",
                project.files.len(),
                chunks.len()
            );
            out.push(Self {
                retriever,
                scope: s,
                at: RevisionRef::Workspace {
                    id: "project".into(),
                },
                project,
            });
        }
        Ok(out)
    }

    async fn ask(
        &self,
        question: &Question,
        sources: SearchSources,
        filter: RevisionFilter,
    ) -> AnyResult<Vec<String>> {
        let mut request = ContextRequest::new(&question.text);
        request.min_grade = question.min_grade;
        request.sources = sources;
        request.filter = filter;
        let found = self
            .retriever
            .context_for_task(&self.scope, &self.at, &request)
            .await?;
        Ok(names(&found))
    }

    async fn measure(&self, title: &str, questions: &[Question]) -> AnyResult<Vec<Scores>> {
        println!("--- {title}: {} questions", questions.len());
        println!("sources                     R@5   R@10  P@5   MRR   better/worse than no graph");
        let on = |list: &str| SearchSources {
            dense: list.contains('d'),
            sparse: list.contains('s'),
            name: list.contains('n'),
            graph: list.contains('g'),
        };
        let mut out = Vec::new();
        let mut last: Vec<Scores> = Vec::new();
        for (label, list) in [
            ("words", "s"),
            ("words, graph", "sg"),
            ("words, names", "sn"),
            ("words, names, graph", "sng"),
            ("test vectors", "d"),
            ("all without graph", "dsn"),
            ("all", "dsng"),
            ("all without words", "dng"),
        ] {
            let mut each = Vec::new();
            for question in questions {
                let found = self.ask(question, on(list), RevisionFilter::default());
                each.push(score(&found.await?, &question.relevant));
            }
            let mean =
                |f: fn(&Scores) -> f64| each.iter().map(f).sum::<f64>() / each.len().max(1) as f64;
            let mean = Scores {
                recall_5: mean(|s| s.recall_5),
                recall_10: mean(|s| s.recall_10),
                precision_5: mean(|s| s.precision_5),
                first: mean(|s| s.first),
            };
            let mut note = String::new();
            if list.contains('g') && list.contains('s') {
                let count = |better: bool| {
                    let pairs = each.iter().zip(&last);
                    pairs
                        .filter(|(new, old)| {
                            let change = new.recall_10 - old.recall_10;
                            if better {
                                change > 1e-9
                            } else {
                                change < -1e-9
                            }
                        })
                        .count()
                };
                note = format!("{}/{}", count(true), count(false));
            }
            println!(
                "{label:<25} {:>5.3} {:>5.3} {:>5.3} {:>5.3}   {note}",
                mean.recall_5, mean.recall_10, mean.precision_5, mean.first
            );
            last = each;
            out.push(mean);
        }
        Ok(out)
    }

    /// The first sentence about each function, with that function as the answer.
    fn documentation_questions(&self) -> Vec<Question> {
        let mut out = Vec::new();
        for (_, _, text, syntax) in &self.project.sources {
            for doc in &syntax.docs {
                let entity = self
                    .project
                    .batch
                    .entities
                    .iter()
                    .find(|e| e.key == doc.entity);
                let Some(entity) = entity.filter(|e| e.kind == EntityKind::Function) else {
                    continue;
                };
                let lines = text[doc.start_byte as usize..doc.end_byte as usize].lines();
                let lines = lines.map(|line| line.trim().trim_start_matches("///").trim());
                let first: Vec<&str> = lines.take_while(|line| !line.is_empty()).collect();
                let first = first.join(" ");
                let sentence = first.split(". ").next().unwrap_or_default();
                if sentence.split_whitespace().count() >= 5 {
                    out.push(Question {
                        text: sentence.to_owned(),
                        min_grade: EvidenceGrade::QUERY_DEFAULT,
                        relevant: [entity.qualified_name.clone()].into(),
                    });
                }
            }
        }
        out
    }
}

fn grade(name: Option<&str>) -> EvidenceGrade {
    match name {
        Some("Inferred") => EvidenceGrade::Inferred,
        Some("Declared") => EvidenceGrade::Declared,
        None | Some("Structural") => EvidenceGrade::Structural,
        Some(other) => panic!("unknown grade {other}"),
    }
}

/// The labels name sections by hand (see `semantic.rs`).
fn relevant(label: &Label) -> BTreeSet<String> {
    let names = label
        .relevant_entities
        .iter()
        .map(|name| match name.as_str() {
            "walkdir::docs::crate_overview" => "walkdir#docs",
            "walkdir::docs::into_iter_section" => "walkdir::IntoIter#docs",
            name => name,
        });
    names.map(str::to_owned).collect()
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

#[tokio::test]
async fn search_quality() -> AnyResult<()> {
    let program = std::env::var("CIE_RUST_ANALYZER").unwrap_or_else(|_| "rust-analyzer".into());
    let provider = match RustAnalyzerProvider::detect(program, ProcessLimits::default()) {
        Ok(provider) => provider,
        Err(error) => {
            let required = std::env::var_os("CIE_REQUIRE_RUST_ANALYZER").is_some();
            assert!(!required, "rust-analyzer is required: {error}");
            println!("skipped: rust-analyzer is not available ({error})");
            return Ok(());
        }
    };
    let db = EphemeralPg::start().await?;
    let blobs = tempfile::tempdir()?;
    let blobs = TestBlobStore::new(blobs.path());
    if let Some(folder) = std::env::var_os("CIE_SEARCH_PROJECT") {
        let folder = PathBuf::from(folder);
        let bench = Bench::new(&db, &provider, &folder, &blobs, [false; 2]).await?;
        let bench = &bench[1];
        bench
            .measure("documentation", &bench.documentation_questions())
            .await?;
        return Ok(());
    }

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let root = tempfile::tempdir()?;
    for part in ["src", "walkdir-list", "Cargo.toml", "README.md"] {
        copy(&fixture.join(part), &root.path().join(part))?;
    }
    let bench = Bench::new(&db, &provider, root.path(), &blobs, [true, false]).await?;
    let (full, plain) = (&bench[0], &bench[1]);

    let mut questions = Vec::new();
    for file in ["queries.json", "search_queries.json"] {
        let text = std::fs::read_to_string(fixture.join("ground_truth").join(file))?;
        for label in serde_json::from_str::<Labels>(&text)?.queries {
            let relevant = relevant(&label);
            let min_grade = grade(label.min_grade.as_deref());
            let r = &full.retriever;
            let (s, at) = (&full.scope, &full.at);
            let found = match label.kind.as_str() {
                "ContextForTask" | "TestLookup" => {
                    questions.push(Question {
                        text: label.query,
                        min_grade,
                        relevant,
                    });
                    continue;
                }
                "SymbolLookup" => {
                    let found = r.symbol_lookup(s, at, &label.query, 10).await?;
                    found
                        .into_iter()
                        .map(|(_, info)| info.qualified_name)
                        .collect()
                }
                "ImpactOf" => {
                    let anchor = label.anchor.as_deref().unwrap_or_default();
                    let subject = r.symbol_lookup(s, at, anchor, 1).await?;
                    let mut request = SubjectRequest::new(subject[0].1.key.clone());
                    request.min_grade = min_grade;
                    names(&r.impact_of(s, at, &request).await?)
                }
                "DependencyLookup" => {
                    let package = r.symbol_lookup(s, at, "walkdir", 10).await?;
                    let package = package.iter().find(|(_, e)| e.kind == EntityKind::Package);
                    let mut subject = SubjectRequest::new(package.expect("package").1.key.clone());
                    subject.min_grade = min_grade;
                    let request = NeighborhoodRequest {
                        subject,
                        direction: Direction::Outgoing,
                        kinds: vec![RelationshipKind::DependsOn],
                        runtime: RuntimeMode::Exclude,
                    };
                    names(&r.neighborhood(s, at, &request).await?)
                }
                "RenameLookup" => {
                    println!("{} not possible before Phase 5: {}", label.id, label.query);
                    continue;
                }
                other => panic!("unknown query type {other}"),
            };
            let result = score(&found, &relevant);
            println!(
                "{} {} R@5={:.2} R@10={:.2} P@5={:.2}  {}",
                label.id,
                label.kind,
                result.recall_5,
                result.recall_10,
                result.precision_5,
                label.query
            );
        }
    }
    let labelled = full.measure("labelled tasks", &questions).await?;
    let documentation = plain.documentation_questions();
    plain.measure("documentation", &documentation).await?;

    if std::env::var_os("CIE_DUMP").is_some() {
        for question in &questions {
            let words = SearchSources {
                sparse: true,
                ..NONE
            };
            let with = SearchSources {
                graph: true,
                ..words
            };
            println!("? {}", question.text);
            for (label, sources) in [("words", words), ("graph", with)] {
                let found = full
                    .ask(question, sources, RevisionFilter::default())
                    .await?;
                let mark = |name: &String| {
                    let hit = question.relevant.contains(name);
                    format!("{}{name}", if hit { "*" } else { "" })
                };
                let found: Vec<_> = found.iter().take(10).map(mark).collect();
                println!("  {label}: {}", found.join(", "));
            }
        }
    }

    // Both ways to stay within a revision must agree.
    for filter in [
        RevisionFilter::OverFetch,
        RevisionFilter::Head("main".into()),
    ] {
        let started = Instant::now();
        for question in &questions {
            full.ask(question, SearchSources::default(), filter.clone())
                .await?;
        }
        println!(
            "{filter:?}: {:.1?} for each question",
            started.elapsed() / questions.len() as u32
        );
    }
    for question in &questions {
        let all = SearchSources::default();
        let one = full.ask(question, all, RevisionFilter::OverFetch).await?;
        let other = full
            .ask(question, all, RevisionFilter::Head("main".into()))
            .await?;
        assert_eq!(one, other, "{}", question.text);
    }
    // The first baseline was 0.351; word search has no reason to get worse.
    assert!(labelled[0].recall_10 > 0.34, "{:?}", labelled[0]);
    Ok(())
}
