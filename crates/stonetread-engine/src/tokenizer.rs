//! Optional per-model token counts. A snapshot keeps the identities, never the vocabulary.

use std::fmt;

use stonetread_core::{
    AgentSnapshot, Compaction, Error, ModelRegistry, ModelRequest, Result, Usage,
};

use crate::EngineSettings;

/// Estimates content tokens when a provider has not reported actual usage. Message framing
/// and tool-call overheads are accounted for separately. The default counts UTF-8 bytes
/// divided by three, rounding up. Clones share the loaded vocabulary.
#[derive(Clone, Default)]
pub struct TokenCounter(Encoding);

#[derive(Clone, Default)]
enum Encoding {
    #[default]
    Bytes,
    #[cfg(feature = "tiktoken")]
    Tiktoken(&'static str, &'static tiktoken_rs::CoreBPE),
    #[cfg(feature = "huggingface")]
    HuggingFace(String, std::sync::Arc<tokenizers::Tokenizer>),
}

impl fmt::Debug for TokenCounter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TokenCounter")
            .field(&self.identity())
            .finish()
    }
}

fn byte_estimate(bytes: usize) -> u64 {
    u64::try_from(bytes.div_ceil(3)).unwrap_or(u64::MAX)
}

impl TokenCounter {
    /// An embedded vocabulary shared across runtimes. Requires the `tiktoken` feature.
    #[cfg(feature = "tiktoken")]
    #[must_use]
    pub fn cl100k_base() -> Self {
        Self(Encoding::Tiktoken(
            "cl100k_base",
            tiktoken_rs::cl100k_base_singleton(),
        ))
    }

    /// An embedded vocabulary shared across runtimes. Requires the `tiktoken` feature.
    #[cfg(feature = "tiktoken")]
    #[must_use]
    pub fn o200k_base() -> Self {
        Self(Encoding::Tiktoken(
            "o200k_base",
            tiktoken_rs::o200k_base_singleton(),
        ))
    }

    /// Load a local Hugging Face `tokenizer.json` once, before building the runtime. Counts
    /// full text without truncation, padding, or automatic special tokens. Workers taking over
    /// a run use the same JSON bytes. Requires the `huggingface` feature.
    #[cfg(feature = "huggingface")]
    pub fn hugging_face(json: &[u8]) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let invalid = |error| Error::invalid_argument(format!("invalid tokenizer.json: {error}"));
        let mut tokenizer = tokenizers::Tokenizer::from_bytes(json).map_err(invalid)?;
        if let tokenizers::models::ModelWrapper::BPE(bpe) = tokenizer.get_model()
            && bpe.dropout.is_some_and(|rate| rate > 0.0)
        {
            return Err(Error::invalid_argument(
                "BPE dropout must be off for deterministic token counts",
            ));
        }
        tokenizer
            .with_truncation(None)
            .map_err(invalid)?
            .with_padding(None);
        let id = format!("hf:{}", hex::encode(Sha256::digest(json)));
        Ok(Self(Encoding::HuggingFace(
            id,
            std::sync::Arc::new(tokenizer),
        )))
    }

    /// Stable profile name or fingerprint of the tokenizer JSON. No paths or text are stored.
    #[must_use]
    pub fn identity(&self) -> &str {
        match &self.0 {
            Encoding::Bytes => "bytes/3",
            #[cfg(feature = "tiktoken")]
            Encoding::Tiktoken(name, _) => name,
            #[cfg(feature = "huggingface")]
            Encoding::HuggingFace(id, _) => id,
        }
    }

    /// Count text as plain content. If a vocabulary cannot represent the input, fall back
    /// to the default estimate for this fragment.
    #[must_use]
    pub fn count(&self, text: &str) -> u64 {
        if text.is_empty() {
            return 0;
        }
        match &self.0 {
            Encoding::Bytes => byte_estimate(text.len()),
            #[cfg(feature = "tiktoken")]
            Encoding::Tiktoken(_, bpe) => {
                u64::try_from(bpe.count_ordinary(text)).unwrap_or(u64::MAX)
            }
            #[cfg(feature = "huggingface")]
            Encoding::HuggingFace(_, tokenizer) => {
                if let Ok(encoding) = tokenizer.encode_fast(text, false) {
                    u64::try_from(encoding.len()).unwrap_or(u64::MAX)
                } else {
                    tracing::warn!(
                        tokenizer = self.identity(),
                        "tokenization failed, estimating by byte length"
                    );
                    byte_estimate(text.len())
                }
            }
        }
    }

    /// Keep vocabulary work off Tokio workers. Move the input into the job and
    /// return it when needed, so long requests and outputs don't need a copy.
    pub(crate) async fn measure<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Result<T> {
        if matches!(self.0, Encoding::Bytes) {
            return Ok(job(self));
        }
        let counter = self.clone();
        tokio::task::spawn_blocking(move || job(&counter))
            .await
            .map_err(|error| Error::internal(format!("token counting failed: {error}")))
    }

    pub(crate) async fn preflight(&self, request: ModelRequest) -> Result<(ModelRequest, u64)> {
        self.measure(move |counter| {
            let tokens = crate::context::token_count(&request, counter);
            (request, tokens)
        })
        .await
    }

    /// Count distinct fields separately with vocabulary tokenizers. Legacy estimates
    /// rounded up once per group (e.g. all output fields together).
    pub(crate) fn fields<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> u64 {
        if matches!(self.0, Encoding::Bytes) {
            let bytes: usize = texts.into_iter().map(str::len).sum();
            byte_estimate(bytes)
        } else {
            texts.into_iter().map(|text| self.count(text)).sum()
        }
    }

    pub(crate) fn usage<'a>(
        &self,
        input: u64,
        content: impl IntoIterator<Item = &'a str>,
        reasoning: impl IntoIterator<Item = &'a str>,
    ) -> Usage {
        let reasoning = self.fields(reasoning);
        Usage::new(input, self.fields(content) + reasoning)
            .reasoning_tokens(reasoning)
            .estimated()
    }
}

impl EngineSettings {
    fn counter(&self, model: &str) -> Option<&TokenCounter> {
        self.tokenizers
            .get(model)
            .or_else(|| {
                let (_, short) = model.split_once(':')?;
                self.tokenizers.get(short)
            })
            .filter(|counter| !matches!(counter.0, Encoding::Bytes))
    }

    pub(crate) fn pin_tokenizers(&self, snapshot: &mut AgentSnapshot, models: &ModelRegistry) {
        let policy = &mut snapshot.context_policy;
        policy.tokenizers.clear();
        if self.tokenizers.is_empty() {
            return;
        }
        if let Some(counter) = self.counter(&snapshot.model) {
            policy
                .tokenizers
                .insert(snapshot.model.clone(), counter.identity().to_owned());
        }
        if let Compaction::Auto {
            summary_model: Some(name),
            ..
        } = &policy.compaction
            && let Ok(model) = models.resolve(name)
        {
            let key = format!("{}:{}", model.provider.name(), model.model);
            if let Some(counter) = self.counter(&key) {
                policy.tokenizers.insert(key, counter.identity().to_owned());
            }
        }
    }

    pub(crate) fn pinned_counter(
        &self,
        snapshot: &AgentSnapshot,
        model: &str,
    ) -> Result<TokenCounter> {
        // Old snapshots and models without a registered encoder always keep the byte estimate.
        let Some(id) = snapshot.context_policy.tokenizers.get(model) else {
            return Ok(TokenCounter::default());
        };
        self.counter(model)
            .filter(|counter| counter.identity() == id)
            .cloned()
            .ok_or_else(|| {
                Error::invalid_argument(format!(
                    "model {model} requires tokenizer {id} from the agent snapshot"
                ))
            })
    }
}
