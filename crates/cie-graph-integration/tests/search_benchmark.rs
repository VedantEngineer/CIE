//! Search quality with the test stub in place of a model (ADR 0020).

mod common;

use cie_indexing::HashingEmbedding;
use std::sync::Arc;

#[tokio::test]
async fn search_quality() -> Result<(), Box<dyn std::error::Error>> {
    common::benchmark::search_quality(Arc::new(HashingEmbedding), "test stub".into()).await
}
