//! Data saved by the application. Credential and policy callbacks stay in the builder.
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use http::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use stonetread_core::{Author, Error, Result, ToolsetPolicy, check_toolset_name, limits};

fn default_timeout() -> Duration {
    Duration::from_secs(30)
}

/// Header names `.header(..)` refuses. Secrets go through `.credentials(f)` ("규칙", "고정
/// 헤더"); the others belong to the transport.
const REFUSED_HEADERS: [&str; 8] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "accept",
    "content-type",
    "content-length",
    "host",
    "last-event-id",
];

/// Serializable, non-secret server settings. Durations are in milliseconds.
/// Supply a stable, verified connection ID as the account. The application
/// decides which server addresses and non-secret headers may be configured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolsetConfig {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_owner: Option<Author>,
    /// Fixed server destination, independent of the selected connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<stonetread_core::ToolTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub idempotent: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<ToolsetPolicy>,
    #[serde(
        default = "default_timeout",
        with = "stonetread_core::policy::duration_millis"
    )]
    pub timeout: Duration,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_info: Option<(String, String)>,
}

impl McpToolsetConfig {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            account: None,
            account_owner: None,
            target: None,
            tools: None,
            policy: None,
            idempotent: Vec::new(),
            client_info: None,
            headers: BTreeMap::new(),
            timeout: default_timeout(),
        }
    }

    /// Validate without connecting to the server or calling any credential source.
    pub fn validate(&self) -> Result<()> {
        self.checked_headers().map(|_| ())
    }

    pub(crate) fn checked_headers(&self) -> Result<HashMap<HeaderName, HeaderValue>> {
        // Core's rule, the one `Agent::build()` checks: `{toolset}__{tool}` must split back.
        check_toolset_name(&self.name)?;
        let url = reqwest::Url::parse(&self.url).map_err(|_| {
            Error::invalid_argument(format!(
                "toolset {}: the server address is not a URL",
                self.name
            ))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::invalid_argument(format!(
                "toolset {}: the server address must be http or https",
                self.name
            )));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Error::invalid_argument(
                "MCP URLs must not contain credentials",
            ));
        }
        let headers = check_headers(&self.name, &self.headers)?;
        if self
            .client_info
            .as_ref()
            .is_some_and(|(name, _)| name.trim().is_empty())
        {
            return Err(Error::invalid_argument(format!(
                "toolset {}: .client_info(name, version) needs a name",
                self.name
            )));
        }
        if self.timeout.is_zero() {
            return Err(Error::invalid_argument(format!(
                "toolset {}: .timeout(d) must be longer than zero",
                self.name
            )));
        }
        if let Some(label) = &self.account {
            if label.trim().is_empty() {
                return Err(Error::invalid_argument("a toolset account cannot be blank"));
            }
            limits::check_toolset_account(label)?;
        }
        if let Some(owner) = &self.account_owner {
            owner
                .validate()
                .map_err(|e| Error::invalid_argument(e.message()))?;
        }
        if let Some(policy) = &self.policy {
            policy.validate(&self.name, self.tools.as_deref())?;
        }
        Ok(headers)
    }
}

fn check_headers(
    toolset: &str,
    headers: &BTreeMap<String, String>,
) -> Result<HashMap<HeaderName, HeaderValue>> {
    let mut checked = HashMap::new();
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        let parsed = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            Error::invalid_argument(format!("toolset {toolset}: {name:?} is not a header name"))
        })?;
        if REFUSED_HEADERS.contains(&parsed.as_str()) || parsed.as_str().starts_with("mcp-") {
            return Err(Error::invalid_argument(format!(
                "toolset {toolset}: the header {name:?} cannot be fixed; credentials go through .credentials(f)"
            )));
        }
        let value = HeaderValue::from_str(value).map_err(|_| {
            Error::invalid_argument(format!(
                "toolset {toolset}: the value of {name:?} is not a header value"
            ))
        })?;
        if checked.insert(parsed, value).is_some() {
            return Err(Error::invalid_argument(format!(
                "toolset {toolset}: duplicate fixed header {name:?}"
            )));
        }
    }
    Ok(checked)
}
