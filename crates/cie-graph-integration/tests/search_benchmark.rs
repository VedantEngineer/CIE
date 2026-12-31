//! Search quality with the test stub in place of a model, and with a model (ADR 0020).
//! With a model it takes minutes unless it is run with `--release`.

mod common;

use cie_indexing::{EmbeddingProvider, HashingEmbedding};
use cie_local_embeddings::{BGE_QUERY_PREFIX, LocalEmbedding};
use common::benchmark::search_quality;
use common::memory::memory;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn search_quality_with_the_test_stub() -> TestResult {
    search_quality(Arc::new(HashingEmbedding), "test stub".into()).await
}

/// `CIE_EMBEDDING_MODEL` is the folder of the model; without it this is skipped.
#[tokio::test]
async fn search_quality_with_a_model() -> TestResult {
    let Some(folder) = std::env::var_os("CIE_EMBEDDING_MODEL") else {
        println!("skipped: CIE_EMBEDDING_MODEL is not set");
        return Ok(());
    };
    let started = Instant::now();
    let before = memory();
    let model = LocalEmbedding::load(&PathBuf::from(folder), BGE_QUERY_PREFIX)?;
    println!(
        "{} loaded in {:.1?}, memory before {before:?} and after {:?} MB",
        model.model(),
        started.elapsed(),
        memory()
    );
    let about = model.about();
    search_quality(Arc::new(model), about).await
}
