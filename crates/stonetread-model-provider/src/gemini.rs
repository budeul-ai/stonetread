//! Native Gemini Developer API. Requests contain the selected history and
//! never depend on mutable conversation state at the provider.
mod history;
mod request;
mod stream;

use std::collections::HashMap;
use std::fmt;

use futures::future::BoxFuture;
use reqwest::header::HeaderValue;
use sha2::{Digest, Sha256};
use stonetread_core::model::{
    ModelError, ModelProvider, ModelRequest, ModelSpec, ModelStream, ModelToolContext,
};

use crate::transport;

const BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Create the native Gemini provider using `GEMINI_API_KEY`.
/// Select it with `gemini:<model-id>`.
pub fn gemini() -> Result<Gemini, ModelError> {
    Gemini::new(crate::api_key("GEMINI_API_KEY")?)
}

/// Streams native `generateContent` parts. Use [`Gemini::new`] for the Google
/// service or [`Gemini::with_base_url`] for an explicitly trusted gateway.
#[derive(Clone)]
pub struct Gemini {
    http: reqwest::Client,
    endpoint: reqwest::Url,
    key: HeaderValue,
    models: HashMap<String, ModelSpec>,
    max_retries: u32,
}

impl fmt::Debug for Gemini {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gemini")
            .field("max_retries", &self.max_retries)
            .finish_non_exhaustive()
    }
}

fn config(message: &str) -> ModelError {
    ModelError::Config(message.to_owned())
}

fn protocol(message: &str) -> ModelError {
    ModelError::Protocol(message.to_owned())
}

impl Gemini {
    /// Use the Gemini Developer API with an explicit key.
    pub fn new(api_key: impl AsRef<str>) -> Result<Self, ModelError> {
        Self::with_base_url(BASE, api_key)
    }

    /// Set the base URL including the API version. Only loopback tests may
    /// use plain HTTP. Never follow redirects with a provider credential.
    pub fn with_base_url(base_url: &str, api_key: impl AsRef<str>) -> Result<Self, ModelError> {
        let endpoint = reqwest::Url::parse(base_url.trim_end_matches('/'))
            .map_err(|_| config("invalid Gemini base URL"))?;
        let loopback = matches!(
            endpoint.host_str(),
            Some("127.0.0.1" | "[::1]" | "localhost")
        );
        if !(endpoint.scheme() == "https" || (endpoint.scheme() == "http" && loopback))
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(config(
                "Gemini requires an HTTPS base URL without credentials, query or fragment",
            ));
        }
        let key = api_key.as_ref().trim();
        if key.is_empty() {
            return Err(config("Gemini requires an API key"));
        }
        let mut key = HeaderValue::from_str(key).map_err(|_| config("invalid Gemini API key"))?;
        key.set_sensitive(true);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(transport::CONNECT_TIMEOUT)
            .read_timeout(transport::READ_TIMEOUT)
            .build()
            .map_err(|e| config(&e.to_string()))?;
        Ok(Self {
            http,
            endpoint,
            key,
            models: HashMap::new(),
            max_retries: 2,
        })
    }

    /// Provide per-model defaults and a context window.
    #[must_use]
    pub fn model(mut self, name: impl Into<String>, spec: ModelSpec) -> Self {
        self.models.insert(name.into(), spec);
        self
    }

    /// Bound retries before the first streamed output. Defaults to two.
    #[must_use]
    pub const fn max_retries(mut self, count: u32) -> Self {
        self.max_retries = count;
        self
    }

    fn url(&self, model: &str) -> Result<String, ModelError> {
        let name = model.strip_prefix("models/").unwrap_or(model);
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(config("invalid Gemini model ID"));
        }
        Ok(format!(
            "{}/models/{name}:streamGenerateContent?alt=sse",
            self.endpoint.as_str().trim_end_matches('/')
        ))
    }
}

impl ModelProvider for Gemini {
    fn supports_files(&self, _: &str) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "gemini"
    }

    fn inference_operation(&self) -> &'static str {
        "generate_content"
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.models.get(model).cloned()
    }

    fn uses_tool_history(&self, _: &str) -> bool {
        true
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::new())
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        mut context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            let url = self.url(&request.model)?;
            // A key can rotate. Private signatures cannot move to a different
            // model or gateway that happens to register the same provider name.
            let endpoint = hex::encode(Sha256::digest(url.as_bytes()));
            context
                .history
                .retain(|_, turn| turn["endpoint"] == endpoint);
            let params = transport::params(&request, self.models.get(&request.model));
            crate::files::validate_inputs(&request, &context)?;
            let (body, parallel) = request::encode(&request, params, &context).await?;
            let images = ["responseModalities", "response_modalities"]
                .iter()
                .any(|key| {
                    body["generationConfig"][*key]
                        .as_array()
                        .is_some_and(|modes| modes.iter().any(|m| m == "IMAGE"))
                });
            let files = images || !context.parts.is_empty();
            if images {
                context.guard_file_output().await?;
            }
            let post = self
                .http
                .post(url)
                .header("x-goog-api-key", self.key.clone())
                .header("accept", "text/event-stream")
                .json(&body);
            let reader = stream::Reader::new(context, parallel, endpoint);
            transport::send(self.name(), post, self.max_retries, reader, files).await
        })
    }
}
