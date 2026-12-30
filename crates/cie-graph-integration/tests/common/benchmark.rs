//! Measures search on walkdir (ADR 0020). `CIE_SEARCH_PROJECT=<folder>` measures
//! another Rust project instead, with its documentation as the questions.
//! Needs rust-analyzer; skipped without it unless `CIE_REQUIRE_RUST_ANALYZER` is set.

use super::db::{EphemeralPg, TestBlobStore, ingest_into, scope};
use super::{Project, registrations};
use cie_core::{
    ContextBundle, EmbeddingUse, EntityKind, EvidenceGrade, RelationshipKind, RevisionRef,
};
use cie_core::{RuntimeMode, TenantScope};
use cie_graph::{Direction, GraphStore, PostgresGraphStore};
use cie_indexing::{
    CHUNKER_VERSION, EmbeddingOutcome, EmbeddingProvider, MAX_CHUNK_BYTES, MemoryVectorStore,
    PostgresChunkStore, index_chunks,
};
use cie_ingestion::content_hash;
use cie_retrieval::{
    ContextRequest, NeighborhoodRequest, Retriever, RevisionFilter, SearchSources, SubjectRequest,
};
use cie_semantic::process::ProcessLimits;
use cie_semantic::{RustAnalyzerProvider, SemanticProvider};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

const WITHOUT_GRAPH: SearchSources = SearchSources {
    dense: true,
    sparse: true,
    name: true,
    graph: false,
};

const NONE: SearchSources = SearchSources {
    dense: false,
    sparse: false,
    name: false,
    graph: false,
};

/// Dense vectors, sparse words, names and graph.
const CONFIGURATIONS: [(&str, &str); 8] = [
    ("words", "s"),
    ("words, names", "sn"),
    ("vectors", "d"),
    ("words, names, vectors", "dsn"),
    ("words, graph", "sg"),
    ("words, names, graph", "sng"),
    ("all", "dsng"),
    ("all without words", "dng"),
];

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

/// Memory of this process in MB: now, and the highest so far.
pub fn memory() -> Option<(u64, u64)> {
    if cfg!(windows) {
        let command = format!(
            "$p = Get-Process -Id {}; \"$($p.WorkingSet64) $($p.PeakWorkingSet64)\"",
            std::process::id()
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &command])
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let mut sizes = text.split_whitespace().map(str::parse::<u64>);
        let mut next = || Some(sizes.next()?.ok()? / 1_000_000);
        return Some((next()?, next()?));
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let size = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
        Some(kilobytes * 1_024 / 1_000_000)
    };
    Some((size("VmRSS:")?, size("VmHWM:")?))
}

struct Bench {
    retriever: Retriever,
    scope: TenantScope,
    at: RevisionRef,
    project: Project,
    /// Chunks, how many the model did not read to the end, and seconds to index them.
    indexed: (usize, usize, f64),
}

/// What the numbers depend on. Written to the file `CIE_BENCH_RECORD`.
fn record(model: &Value, dataset: Value, provider: &str, sets: Vec<Value>) -> AnyResult<()> {
    let run = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program).args(args).output();
        let text = output
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        text.unwrap_or_default()
    };
    let processor = if cfg!(windows) {
        let command = "(Get-CimInstance Win32_Processor).Name";
        run("powershell", &["-NoProfile", "-Command", command])
    } else {
        run(
            "sh",
            &["-c", "grep -m1 'model name' /proc/cpuinfo | cut -d: -f2"],
        )
    };
    let changed = run("git", &["status", "--porcelain", "--untracked-files=no"]);
    let (now, highest) = memory().unwrap_or_default();
    let record = json!({
        "model": model,
        "chunking": { "version": CHUNKER_VERSION, "max_chunk_bytes": MAX_CHUNK_BYTES },
        "code": {
            "commit": run("git", &["rev-parse", "HEAD"]),
            "changed_files": changed.lines().count(),
            "optimised": !cfg!(debug_assertions),
        },
        "hardware": {
            "processor": processor,
            "threads": std::thread::available_parallelism().map_or(0, |n| n.get()),
            "system": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        },
        "indexer": provider,
        "dataset": dataset,
        "memory_mb": { "at_end": now, "highest": highest },
        "results": sets,
    });
    println!("memory: {now} MB now, {highest} MB at most");
    if let Some(path) = std::env::var_os("CIE_BENCH_RECORD") {
        std::fs::write(path, serde_json::to_string_pretty(&record)? + "\n")?;
    }
    Ok(())
}

impl Bench {
    /// `docs: false` leaves documentation out of chunks and graph.
    async fn new(
        db: &EphemeralPg,
        provider: &RustAnalyzerProvider,
        root: &Path,
        blobs: &TestBlobStore,
        docs: &[bool],
        embedder: &Arc<dyn EmbeddingProvider>,
    ) -> AnyResult<Vec<Self>> {
        let mut out = Vec::new();
        let mut semantic = None;
        for &docs in docs {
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
                embedder: Some(embedder.clone()),
                content: Arc::new(blobs.clone()),
            };
            let chunks = project.chunks(docs);
            if !docs {
                // No question may stand in the index, wherever it would be found.
                for question in project.documentation_questions() {
                    let text = &question.text;
                    let found = chunks.iter().filter(|c| c.indexed_text.contains(text));
                    let found: Vec<_> = found.map(|c| c.entity.as_str()).collect();
                    if !found.is_empty() {
                        println!("in the index: {text} {found:?}");
                    }
                }
            }
            let started = Instant::now();
            let report = index_chunks(
                &retriever.chunks,
                retriever.vectors.as_ref(),
                retriever.embedder.as_deref(),
                &s,
                &revision,
                &chunks,
                Some("main"),
            )
            .await?;
            let EmbeddingOutcome::Complete { truncated, .. } = report.embedding else {
                panic!("{report:?}");
            };
            let indexed = (chunks.len(), truncated, started.elapsed().as_secs_f64());
            println!(
                "docs={docs} files={} chunks={} truncated={truncated} indexed in {:.1?}",
                project.files.len(),
                chunks.len(),
                started.elapsed()
            );
            out.push(Self {
                retriever,
                scope: s,
                at: RevisionRef::Workspace {
                    id: "project".into(),
                },
                project,
                indexed,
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
        // Otherwise words would answer in place of the model that is measured.
        assert_eq!(
            sources.dense,
            matches!(found.embedding, EmbeddingUse::Used { .. })
        );
        Ok(names(&found))
    }

    /// One result for each entry of `CONFIGURATIONS`. The configurations take turns on
    /// each question, so that a slow moment of the computer does not hit only one.
    async fn measure(
        &self,
        title: &str,
        questions: &[Question],
    ) -> AnyResult<(Vec<Scores>, Value)> {
        println!("--- {title}: {} questions", questions.len());
        println!(
            "sources                    R@5   R@10  P@5   MRR   better/worse than words, names   \
             median and 95th percentile"
        );
        let on = |list: &str| SearchSources {
            dense: list.contains('d'),
            sparse: list.contains('s'),
            name: list.contains('n'),
            graph: list.contains('g'),
        };
        let mut each = vec![Vec::new(); CONFIGURATIONS.len()];
        let mut times: Vec<Vec<Duration>> = vec![Vec::new(); CONFIGURATIONS.len()];
        if let Some(first) = questions.first() {
            self.ask(first, on("dsng"), RevisionFilter::default())
                .await?;
        }
        for question in questions {
            for (at, (_, list)) in CONFIGURATIONS.iter().enumerate() {
                let started = Instant::now();
                let found = self
                    .ask(question, on(list), RevisionFilter::default())
                    .await?;
                times[at].push(started.elapsed());
                each[at].push(score(&found, &question.relevant));
            }
        }
        let base = CONFIGURATIONS.iter().position(|(_, list)| *list == "sn");
        let base = each[base.expect("listed")].clone();
        let mut out = Vec::new();
        let mut rows = Vec::new();
        for (((label, _), each), times) in CONFIGURATIONS.iter().zip(&each).zip(&mut times) {
            let mean =
                |f: fn(&Scores) -> f64| each.iter().map(f).sum::<f64>() / each.len().max(1) as f64;
            let mean = Scores {
                recall_5: mean(|s| s.recall_5),
                recall_10: mean(|s| s.recall_10),
                precision_5: mean(|s| s.precision_5),
                first: mean(|s| s.first),
            };
            let changes = || {
                each.iter()
                    .zip(&base)
                    .map(|(a, b)| a.recall_10 - b.recall_10)
            };
            let better = changes().filter(|change| *change > 1e-9).count();
            let worse = changes().filter(|change| *change < -1e-9).count();
            times.sort();
            let time = |part: f64| {
                let at = (times.len() as f64 * part) as usize;
                times.get(at).copied().unwrap_or_default().as_secs_f64() * 1_000.0
            };
            println!(
                "{label:<25} {:>5.3} {:>5.3} {:>5.3} {:>5.3}   {better}/{worse}   \
                 {:.1} ms {:.1} ms",
                mean.recall_5,
                mean.recall_10,
                mean.precision_5,
                mean.first,
                time(0.5),
                time(0.95)
            );
            rows.push(json!({
                "sources": label,
                "recall_5": mean.recall_5,
                "recall_10": mean.recall_10,
                "precision_5": mean.precision_5,
                "mrr": mean.first,
                "better": better,
                "worse": worse,
                "median_ms": time(0.5),
                "p95_ms": time(0.95),
            }));
            out.push(mean);
        }
        let texts: Vec<String> = questions
            .iter()
            .map(|q| format!("{} {:?}", q.text, q.relevant))
            .collect();
        let set = json!({
            "questions": title,
            "count": questions.len(),
            "questions_and_answers_hash": content_hash(texts.join("\n").as_bytes()),
            "chunks": self.indexed.0,
            "truncated_chunks": self.indexed.1,
            "indexing_seconds": self.indexed.2,
            "scores": rows,
        });
        Ok((out, set))
    }
}

impl Project {
    /// The first sentence about each function, with that function as the answer.
    fn documentation_questions(&self) -> Vec<Question> {
        let mut out = Vec::new();
        for (_, _, text, syntax) in &self.sources {
            for doc in &syntax.docs {
                let entity = self.batch.entities.iter().find(|e| e.key == doc.entity);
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

/// Hash of the paths and contents of a project.
fn revision_of(project: &Project) -> String {
    let mut files: Vec<String> = project
        .files
        .iter()
        .map(|(path, bytes)| format!("{path} {}", content_hash(bytes)))
        .collect();
    files.sort();
    content_hash(files.join("\n").as_bytes())
}

/// Measures search with this model; `about` describes its files and settings.
pub async fn search_quality(embedder: Arc<dyn EmbeddingProvider>, about: Value) -> AnyResult<()> {
    let model = json!({
        "space": embedder.space().0,
        "dimension": embedder.dimension(),
        "about": about,
    });
    println!("model: {}", embedder.space().0);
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
        let bench = Bench::new(&db, &provider, &folder, &blobs, &[false], &embedder).await?;
        let bench = &bench[0];
        let questions = bench.project.documentation_questions();
        let (_, set) = bench.measure("documentation", &questions).await?;
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        let dataset = json!({
            "project": name,
            "content_hash": revision_of(&bench.project),
        });
        return record(&model, dataset, &provider.id().to_string(), vec![set]);
    }

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let root = tempfile::tempdir()?;
    for part in ["src", "walkdir-list", "Cargo.toml", "README.md"] {
        copy(&fixture.join(part), &root.path().join(part))?;
    }
    let bench = Bench::new(
        &db,
        &provider,
        root.path(),
        &blobs,
        &[true, false],
        &embedder,
    )
    .await?;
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
    let (labelled, tasks) = full.measure("labelled tasks", &questions).await?;
    let documentation = plain.project.documentation_questions();
    let (_, documentation) = plain.measure("documentation", &documentation).await?;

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
            full.ask(question, WITHOUT_GRAPH, filter.clone()).await?;
        }
        println!(
            "{filter:?}: {:.1?} for each question",
            started.elapsed() / questions.len() as u32
        );
    }
    for question in &questions {
        let all = WITHOUT_GRAPH;
        let one = full.ask(question, all, RevisionFilter::OverFetch).await?;
        let other = full
            .ask(question, all, RevisionFilter::Head("main".into()))
            .await?;
        assert_eq!(one, other, "{}", question.text);
    }
    let dataset = json!({
        "project": "walkdir",
        "content_hash": revision_of(&full.project),
    });
    let provider = provider.id().to_string();
    record(&model, dataset, &provider, vec![tasks, documentation])?;
    // The first baseline was 0.351; word search has no reason to get worse.
    assert!(labelled[0].recall_10 > 0.34, "{:?}", labelled[0]);
    Ok(())
}
