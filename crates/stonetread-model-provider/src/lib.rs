//! Model providers for StoneTread.
//!
//! One provider covers every service that speaks the `OpenAI` chat completions API:
//! [`OpenAiCompatible`]. [`qwen_cloud`] builds it for Qwen Cloud from the environment.
//!
//! ```no_run
//! # async fn example() -> Result<(), stonetread_core::model::ModelError> {
//! use futures::StreamExt;
//! use stonetread_core::model::{ChatMessage, ModelEvent, ModelParams, ModelProvider, ModelRequest};
//!
//! let qwen = stonetread_model_provider::qwen_cloud()?;
//! let mut response = qwen
//!     .stream(ModelRequest {
//!         model: "qwen3.7-plus".into(),
//!         messages: vec![ChatMessage::user("대한민국의 수도는?")],
//!         tools: Vec::new(),
//!         params: ModelParams { thinking: Some(false), ..ModelParams::default() },
//!     })
//!     .await?;
//! while let Some(event) = response.next().await {
//!     if let ModelEvent::Text(piece) = event? {
//!         print!("{piece}");
//!     }
//! }
//! # Ok(())
//! # }
//! ```

mod openai;
pub mod scripted;
mod sse;

pub use openai::{OpenAiCompatible, qwen_cloud};

/// The environment variable that holds the Qwen Cloud key.
pub const QWEN_API_KEY: &str = "QWEN_API_KEY";
/// The environment variable that holds the Qwen Cloud base URL.
pub const QWEN_BASE_URL: &str = "QWEN_BASE_URL";
