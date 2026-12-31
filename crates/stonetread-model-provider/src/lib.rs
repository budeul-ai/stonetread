//! Model providers for StoneTread.
//!
//! [`Gemini`] streams native Gemini content and replays signed function calls.
//! [`gemini()`] reads `GEMINI_API_KEY`.
//! One provider covers every service that speaks the `OpenAI` chat completions API:
//! [`OpenAiCompatible`]. [`openai()`] and [`qwen_cloud`] configure it for OpenAI and Qwen Cloud.
//! Enable the `openai-responses` feature to use `openai_responses()` or select
//! `OpenAiCompatible::responses()` for a custom endpoint. All three adapters process
//! one JSON object per SSE data line. [`ChatOptions`] also allows a complete JSON
//! reply from selected Chat Completions models. Invalid UTF-8 or an SSE line longer than
//! [`stonetread_core::limits::MAX_PAYLOAD_BYTES`] fails the request.
//!
//! Host-authorized PDF, PNG, JPEG and WebP inputs are opened only for the
//! selected messages in [`stonetread_core::model::ModelToolContext`]. Tool images
//! require Responses or Gemini 3 and later. Chat Completions accepts files
//! only on user messages. File inputs and explicit image generation requests
//! disable automatic retries. Generated images and Responses file citations
//! become [`stonetread_core::ModelEvent::File`] only after a successful finish
//! and a private save or import through [`stonetread_core::files::FileStore`].
//!
//! ```no_run
//! # async fn example() -> Result<(), stonetread_core::model::ModelError> {
//! use futures::StreamExt;
//! use stonetread_core::model::{ChatMessage, ModelEvent, ModelParams, ModelProvider, ModelRequest};
//!
//! let qwen = stonetread_model_provider::qwen_cloud()?;
//! let mut response = qwen
//!     .stream(
//!         ModelRequest::new("qwen3.7-plus", [ChatMessage::user("대한민국의 수도는?")])
//!             .params(ModelParams::new().thinking(false)),
//!     )
//!     .await?;
//! while let Some(event) = response.next().await {
//!     if let ModelEvent::Text(piece) = event? {
//!         print!("{piece}");
//!     }
//! }
//! # Ok(())
//! # }
//! ```

mod files;
mod gemini;
mod openai;
mod transport;
pub use gemini::{Gemini, gemini};
use stonetread_core::model::ModelError;
pub mod scripted;
mod sse;

#[cfg(feature = "openai-responses")]
pub use openai::openai_responses;
pub use openai::{
    ChatContent, ChatOptions, OpenAiCompatible, OpenAiUsage, ToolCapabilities, ToolEncoding,
    ToolLoading, ToolPolicy, openai, qwen_cloud,
};

/// The environment variable that holds the Qwen Cloud key.
pub(crate) const QWEN_API_KEY: &str = "QWEN_API_KEY";
/// The environment variable that holds the Qwen Cloud base URL.
pub(crate) const QWEN_BASE_URL: &str = "QWEN_BASE_URL";

fn api_key(variable: &str) -> Result<String, ModelError> {
    std::env::var(variable)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| ModelError::Config(format!("{variable} is not set")))
}
