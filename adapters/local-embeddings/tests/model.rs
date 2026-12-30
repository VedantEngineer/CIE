//! `CIE_EMBEDDING_MODEL` is the folder of the model; without it these are skipped.
//! The benchmark takes minutes unless it is run with `--release`.

#[path = "../../../crates/cie-graph-integration/tests/common/mod.rs"]
mod common;

use cie_indexing::{EmbeddingProvider, checked};
use cie_local_embeddings::{BGE_QUERY_PREFIX, LocalEmbedding};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn load() -> Result<Option<LocalEmbedding>, Box<dyn std::error::Error>> {
    let Some(folder) = std::env::var_os("CIE_EMBEDDING_MODEL") else {
        println!("skipped: CIE_EMBEDDING_MODEL is not set");
        return Ok(None);
    };
    let started = Instant::now();
    let before = common::benchmark::memory();
    let model = LocalEmbedding::load(&PathBuf::from(folder), BGE_QUERY_PREFIX)?;
    println!(
        "loaded in {:.1?}, memory before {before:?} and after {:?} MB",
        started.elapsed(),
        common::benchmark::memory()
    );
    Ok(Some(model))
}

fn similarity(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

#[tokio::test]
async fn vectors_carry_meaning_and_do_not_depend_on_the_batch() -> TestResult {
    let Some(model) = load()? else {
        return Ok(());
    };
    let long = "fn walk() { visit(); }\n".repeat(400);
    let texts = [
        "Sets the largest number of folders that are open at once.",
        "A recipe for tomato soup with basil.",
        "",
        &long,
    ];
    let size = model.dimension();
    let together = checked(model.embed_documents(&texts).await?, texts.len(), size)?;
    for (text, embedding) in texts.iter().zip(&together) {
        assert_eq!(embedding.truncated, *text == long, "{text:.40}");
        let alone = checked(model.embed_documents(&[text]).await?, 1, size)?;
        let same = similarity(&embedding.vector, &alone[0].vector);
        assert!(same > 0.999, "{text:.40}");
    }
    let question = model.embed_query("limit open directory handles").await?;
    let question = &checked(vec![question], 1, size)?[0];
    assert!(!question.truncated);
    let (right, wrong) = (
        similarity(&question.vector, &together[0].vector),
        similarity(&question.vector, &together[1].vector),
    );
    println!("right {right:.3}, wrong {wrong:.3}");
    assert!(right > wrong + 0.1);
    Ok(())
}

#[test]
fn a_missing_model_is_an_error() {
    let folder = tempfile::tempdir().expect("folder");
    let error = LocalEmbedding::load(folder.path(), "")
        .err()
        .expect("error");
    assert!(error.to_string().contains("config.json"), "{error}");
}

#[tokio::test]
async fn search_quality() -> TestResult {
    let Some(model) = load()? else {
        return Ok(());
    };
    let about = model.about();
    common::benchmark::search_quality(Arc::new(model), about).await
}
