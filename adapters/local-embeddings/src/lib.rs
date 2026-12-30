#![forbid(unsafe_code)]

//! Runs an embedding model of the BERT family on the processor of this computer. The
//! model is read from a folder, and nothing here uses the network (ADR 0020).

use async_trait::async_trait;
use candle_core::{DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use cie_indexing::{Embedding, EmbeddingProvider, IndexingError, Result};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tokenizers::{Tokenizer, TruncationParams};
use tokio::sync::Semaphore;

/// What the BGE English models expect in front of a question, but not of a text.
pub const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

/// Texts that go through the model together. More take no less time, but more memory.
const BATCH: usize = 4;

/// The rest of a longer text is cut off; the model reads far less than this anyway.
const MAX_TEXT_BYTES: usize = 16_384;

/// Texts split into tokens together.
const TOKENIZED: usize = 64;

/// Raise it when this code computes other vectors from the same files and settings.
const VERSION: &str = "1";

/// One piece of work at a time in the whole process, in the order of asking. The memory
/// for computing thus does not grow with the number of callers or of loaded models, and a
/// question waits for one batch of each caller before it, not for all their texts.
static TURN: Semaphore = Semaphore::const_new(1);

/// The work keeps its turn until it is done, even if nobody waits for it any more.
async fn in_turn<T: Send + 'static>(
    turn: &'static Semaphore,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    let permit = turn.acquire().await.map_err(failed)?;
    let work = move || {
        let _permit = permit;
        work()
    };
    tokio::task::spawn_blocking(work).await.map_err(failed)
}

/// Everything that decides which vector a text gets.
type Identity = BTreeMap<&'static str, String>;

fn name(folder: &str, identity: &Identity) -> String {
    let mut hasher = blake3::Hasher::new();
    for (setting, value) in identity {
        // With their lengths, so that no two settings can run into each other.
        for part in [*setting, value] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
    }
    format!("{folder}-{}", &hasher.finalize().to_hex()[..12])
}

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
    identity: Identity,
}

struct Tokens {
    /// Place of the text in the request.
    at: usize,
    ids: Vec<u32>,
    truncated: bool,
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

        let config: Config = serde_json::from_slice(&config_file).map_err(failed)?;
        let hash = |file: &[u8]| blake3::hash(file).to_hex().to_string();
        let identity = Identity::from([
            ("adapter_version", VERSION.into()),
            ("config_blake3", hash(&config_file)),
            ("tokenizer_blake3", hash(&tokenizer_file)),
            ("weights_blake3", hash(&weights)),
            ("query_prefix", query_prefix.into()),
            ("document_prefix", String::new()),
            ("pooling", "first token".into()),
            ("max_tokens", config.max_position_embeddings.to_string()),
            ("max_text_bytes", MAX_TEXT_BYTES.to_string()),
            ("normalisation", "none, left to the caller".into()),
            ("precision", "f32".into()),
        ]);
        let folder_name = folder.file_name().unwrap_or_default().to_string_lossy();
        let name = name(&folder_name, &identity);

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
            identity,
        })
    }

    /// Files and settings, to be stored with a measurement.
    pub fn about(&self) -> serde_json::Value {
        serde_json::json!({ "identity": self.identity, "batch": BATCH })
    }

    async fn embed(&self, texts: Vec<String>) -> Result<Vec<Embedding>> {
        let mut out: Vec<Option<Embedding>> = vec![None; texts.len()];
        let mut texts = texts.into_iter().enumerate();
        loop {
            let part: Vec<(usize, String)> = texts.by_ref().take(TOKENIZED).collect();
            if part.is_empty() {
                break;
            }
            let model = self.model.clone();
            let tokens = in_turn(&TURN, move || model.tokenize(part));
            let mut tokens = tokens.await?.map_err(failed)?;
            // Texts of similar length go together, because all are filled up to the
            // longest.
            tokens.sort_by_key(|text| text.ids.len());
            while !tokens.is_empty() {
                let rest = tokens.split_off(tokens.len().min(BATCH));
                let part = std::mem::replace(&mut tokens, rest);
                let model = self.model.clone();
                let work = in_turn(&TURN, move || model.embed(&part));
                for (at, embedding) in work.await?.map_err(failed)? {
                    out[at] = Some(embedding);
                }
            }
        }
        let out: Option<Vec<Embedding>> = out.into_iter().collect();
        out.ok_or_else(|| failed("a text got no vector"))
    }
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

impl Model {
    fn tokenize(&self, texts: Vec<(usize, String)>) -> std::result::Result<Vec<Tokens>, Failure> {
        let starts: Vec<&str> = texts.iter().map(|(_, text)| start_of(text)).collect();
        let encoded = self.tokenizer.encode_batch(starts.clone(), true)?;
        let tokens = encoded.iter().zip(starts).zip(&texts);
        let tokens = tokens.map(|((encoded, start), (at, text))| Tokens {
            at: *at,
            ids: encoded.get_ids().to_vec(),
            truncated: start.len() < text.len() || !encoded.get_overflowing().is_empty(),
        });
        Ok(tokens.collect())
    }

    fn embed(&self, part: &[Tokens]) -> std::result::Result<Vec<(usize, Embedding)>, Failure> {
        let longest = part.iter().map(|text| text.ids.len()).max().unwrap_or(0);
        let mut ids = Vec::with_capacity(part.len() * longest);
        let mut mask = Vec::with_capacity(part.len() * longest);
        for text in part {
            let missing = longest - text.ids.len();
            ids.extend(&text.ids);
            ids.extend(std::iter::repeat_n(0u32, missing));
            mask.extend(std::iter::repeat_n(1u32, text.ids.len()));
            mask.extend(std::iter::repeat_n(0u32, missing));
        }
        let shape = (part.len(), longest);
        let ids = Tensor::from_vec(ids, shape, &Device::Cpu)?;
        let mask = Tensor::from_vec(mask, shape, &Device::Cpu)?;
        let hidden = self.bert.forward(&ids, &ids.zeros_like()?, Some(&mask))?;
        let first = hidden.i((.., 0))?.to_vec2::<f32>()?;
        let out = part.iter().zip(first).map(|(text, vector)| {
            let truncated = text.truncated;
            (text.at, Embedding { vector, truncated })
        });
        Ok(out.collect())
    }
}

/// At most `MAX_TEXT_BYTES` of the text.
fn start_of(text: &str) -> &str {
    let mut end = text.len().min(MAX_TEXT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[async_trait]
impl EmbeddingProvider for LocalEmbedding {
    fn model(&self) -> &str {
        &self.name
    }

    fn dimension(&self) -> usize {
        self.dimension
    }

    async fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Embedding>> {
        self.embed(texts.iter().map(|text| (*text).to_owned()).collect())
            .await
    }

    async fn embed_query(&self, text: &str) -> Result<Embedding> {
        let mut vectors = self
            .embed(vec![format!("{}{text}", self.query_prefix)])
            .await?;
        vectors.pop().ok_or_else(|| failed("no vector"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    #[test]
    fn every_setting_is_part_of_the_name() {
        let settings = ["a", "b", "c"].map(|setting| (setting, "1".to_owned()));
        let identity = Identity::from(settings);
        let first = name("m", &identity);
        assert_eq!(first, name("m", &identity.clone()));
        for setting in ["a", "b", "c"] {
            let mut other = identity.clone();
            other.insert(setting, "2".into());
            assert_ne!(first, name("m", &other), "{setting}");
        }
        let split = |a: &str, b: &str| Identity::from([("a", a.into()), ("b", b.into())]);
        assert_ne!(name("m", &split("1", "b2")), name("m", &split("1b", "2")));
    }

    #[test]
    fn a_long_text_is_cut_between_characters() {
        assert_eq!(start_of("short"), "short");
        let long = format!("a{}", "\u{e9}".repeat(MAX_TEXT_BYTES));
        assert_eq!(start_of(&long).len(), MAX_TEXT_BYTES - 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn work_never_runs_side_by_side() {
        static TURN: Semaphore = Semaphore::const_new(1);
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        static DONE: AtomicUsize = AtomicUsize::new(0);
        let work = || {
            MOST.fetch_max(RUNNING.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            RUNNING.fetch_sub(1, SeqCst);
            DONE.fetch_add(1, SeqCst);
        };
        let tasks: Vec<_> = (0..40)
            .map(|_| tokio::spawn(in_turn(&TURN, work)))
            .collect();
        // Callers that give up must not let others in while their work still runs.
        for task in tasks.iter().step_by(4) {
            tokio::time::sleep(Duration::from_millis(3)).await;
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
        in_turn(&TURN, work).await.expect("last");
        assert_eq!(MOST.load(SeqCst), 1);
        assert!(DONE.load(SeqCst) >= 31);
    }
}
