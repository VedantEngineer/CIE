//! The memory for computing must not grow with the number of callers. In a file of its
//! own, because the highest memory use belongs to the whole process.
//! `CIE_EMBEDDING_MODEL` is the folder of the model; without it this is skipped.

#[path = "../../../crates/cie-graph-integration/tests/common/mod.rs"]
mod common;

use cie_indexing::EmbeddingProvider;
use cie_local_embeddings::{BGE_QUERY_PREFIX, LocalEmbedding};
use common::benchmark::memory;
use std::sync::Arc;

const CALLERS: usize = 16;

#[tokio::test(flavor = "multi_thread")]
async fn many_callers_need_no_more_memory_than_one() -> Result<(), Box<dyn std::error::Error>> {
    let Some(folder) = std::env::var_os("CIE_EMBEDDING_MODEL") else {
        println!("skipped: CIE_EMBEDDING_MODEL is not set");
        return Ok(());
    };
    let model = Arc::new(LocalEmbedding::load(folder.as_ref(), BGE_QUERY_PREFIX)?);
    // Every text fills the model, so each batch is as large as a batch can be.
    let text = "fn walk() { visit(); }\n".repeat(400);
    let ask = |model: Arc<LocalEmbedding>, text: String| async move {
        let texts = [text.as_str(); 4];
        model.embed_documents(&texts).await.map(|out| out.len())
    };
    assert_eq!(ask(model.clone(), text.clone()).await?, 4);
    let (_, one) = memory().ok_or("the memory use is unknown")?;
    let callers: Vec<_> = (0..CALLERS)
        .map(|_| tokio::spawn(ask(model.clone(), text.clone())))
        .collect();
    for caller in callers {
        assert_eq!(caller.await??, 4);
    }
    let (_, many) = memory().ok_or("the memory use is unknown")?;
    println!("one caller: {one} MB at most, {CALLERS} at once: {many} MB");
    assert!(many < one + one / 4, "{one} MB became {many} MB");
    Ok(())
}
