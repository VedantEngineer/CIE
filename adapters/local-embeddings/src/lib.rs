#![forbid(unsafe_code)]

//! Runs an embedding model of the BERT family on the processor of this computer. The
//! model is read from a folder, and nothing here uses the network (ADR 0020).

use async_trait::async_trait;
use candle_core::{DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use cie_indexing::{EmbeddingProvider, IndexingError, Result};
use std::path::Path;
use std::sync::Arc;
use tokenizers::{Encoding, Tokenizer, TruncationParams};
use tokio::sync::Semaphore;

/// What the BGE English models expect in front of a question, but not of a text.
pub const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

/// Texts that go through the model together. More take no less time, but more memory.
const BATCH: usize = 4;

/// The rest of a longer text is ignored; the model reads far less than this anyway.
const MAX_TEXT_BYTES: usize = 16_384;

fn failed(error: impl std::fmt::Display) -> IndexingError {
    IndexingError::Embedding(error.to_string())
}

struct Model {
    bert: BertModel,
    tokenizer: Tokenizer,
}

pub struct LocalEmbedding {
    model: Arc<Model>,
    name: String,
    dimension: usize,
    query_prefix: String,
    about: serde_json::Value,
    /// One batch at a time, in the order of asking, so that memory does not grow with the
    /// number of callers and a question waits for one batch only.
    turn: Semaphore,
}

impl LocalEmbedding {
    /// Reads `config.json`, `tokenizer.json` and `model.safetensors` from `folder`. The
    /// model must use the vector of the first token for the whole text.
    pub fn load(folder: &Path, query_prefix: &str) -> Result<Self> {
        let read = |name: &str| {
            let path = folder.join(name);
            std::fs::read(&path).map_err(|error| failed(format!("{}: {error}", path.display())))
        };
        let config_file = read("config.json")?;
        let tokenizer_file = read("tokenizer.json")?;
        let weights = read("model.safetensors")?;

        // Another file is another space, so that its vectors are never mixed with these.
        let mut hasher = blake3::Hasher::new();
        for part in [&config_file[..], &tokenizer_file, &weights] {
            hasher.update(blake3::hash(part).as_bytes());
        }
        hasher.update(query_prefix.as_bytes());
        let about = serde_json::json!({
            "config_blake3": blake3::hash(&config_file).to_hex().to_string(),
            "tokenizer_blake3": blake3::hash(&tokenizer_file).to_hex().to_string(),
            "weights_blake3": blake3::hash(&weights).to_hex().to_string(),
            "query_prefix": query_prefix,
            "batch": BATCH,
        });
        let folder_name = folder.file_name().unwrap_or_default().to_string_lossy();
        let name = format!("{folder_name}-{}", &hasher.finalize().to_hex()[..12]);

        let config: Config = serde_json::from_slice(&config_file).map_err(failed)?;
        let mut tokenizer = Tokenizer::from_bytes(tokenizer_file).map_err(failed)?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: config.max_position_embeddings,
                ..Default::default()
            }))
            .map_err(failed)?;
        let weights = VarBuilder::from_buffered_safetensors(weights, DType::F32, &Device::Cpu)
            .map_err(failed)?;
        let bert = BertModel::load(weights, &config).map_err(failed)?;
        Ok(Self {
            model: Arc::new(Model { bert, tokenizer }),
            name,
            dimension: config.hidden_size,
            query_prefix: query_prefix.to_owned(),
            about,
            turn: Semaphore::new(1),
        })
    }

    /// Files and settings, to be stored with a measurement.
    pub fn about(&self) -> &serde_json::Value {
        &self.about
    }

    async fn embed(&self, mut texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        for text in &mut texts {
            let mut end = text.len().min(MAX_TEXT_BYTES);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        let model = self.model.clone();
        let tokens = move || model.tokenizer.encode_batch(texts, true);
        let tokens = tokio::task::spawn_blocking(tokens).await.map_err(failed)?;
        // Texts of similar length go together, because all are filled up to the longest.
        let mut tokens: Vec<(usize, Encoding)> =
            tokens.map_err(failed)?.into_iter().enumerate().collect();
        tokens.sort_by_key(|(_, text)| text.len());
        let mut out = vec![Vec::new(); tokens.len()];
        while !tokens.is_empty() {
            let rest = tokens.split_off(tokens.len().min(BATCH));
            let part = std::mem::replace(&mut tokens, rest);
            let _turn = self.turn.acquire().await.map_err(failed)?;
            let model = self.model.clone();
            let work = tokio::task::spawn_blocking(move || model.embed(&part));
            for (at, vector) in work.await.map_err(failed)?.map_err(failed)? {
                out[at] = vector;
            }
        }
        Ok(out)
    }
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

impl Model {
    fn embed(
        &self,
        part: &[(usize, Encoding)],
    ) -> std::result::Result<Vec<(usize, Vec<f32>)>, Failure> {
        let longest = part.iter().map(|(_, text)| text.len()).max().unwrap_or(0);
        let mut ids = Vec::with_capacity(part.len() * longest);
        let mut mask = Vec::with_capacity(part.len() * longest);
        for (_, text) in part {
            let missing = longest - text.len();
            ids.extend(text.get_ids());
            ids.extend(std::iter::repeat_n(0u32, missing));
            mask.extend(std::iter::repeat_n(1u32, text.len()));
            mask.extend(std::iter::repeat_n(0u32, missing));
        }
        let shape = (part.len(), longest);
        let ids = Tensor::from_vec(ids, shape, &Device::Cpu)?;
        let mask = Tensor::from_vec(mask, shape, &Device::Cpu)?;
        let hidden = self.bert.forward(&ids, &ids.zeros_like()?, Some(&mask))?;
        let first = hidden.i((.., 0))?.to_vec2::<f32>()?;
        let mut out = Vec::with_capacity(part.len());
        for ((at, _), mut vector) in part.iter().zip(first) {
            let length = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
            if !length.is_normal() {
                return Err("the model returned a vector without a length".into());
            }
            vector.iter_mut().for_each(|v| *v /= length);
            out.push((*at, vector));
        }
        Ok(out)
    }
}

#[async_trait]
impl EmbeddingProvider for LocalEmbedding {
    fn model(&self) -> &str {
        &self.name
    }

    fn dimension(&self) -> usize {
        self.dimension
    }

    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.embed(texts.iter().map(|text| (*text).to_owned()).collect())
            .await
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let mut vectors = self
            .embed(vec![format!("{}{text}", self.query_prefix)])
            .await?;
        vectors.pop().ok_or_else(|| failed("no vector"))
    }
}
