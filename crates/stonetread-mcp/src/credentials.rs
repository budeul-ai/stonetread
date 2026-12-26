//! What the application's credential function is asked (api.md "toolset", `.credentials(f)`).

use std::sync::Arc;

use futures::future::BoxFuture;
use stonetread_core::{AgentKey, Author, ToolError};

/// One question to the application's credential function: which token to send for this
/// agent, on behalf of this person, for this purpose.
///
/// The framework stores no token (skills-and-toolsets.md "규칙", "인증 정보는 앱이 호출마다
/// 준다"); the function is asked again for every listing and every call.
#[derive(Debug, Clone, PartialEq)]
pub struct CredentialRequest {
    agent: AgentKey,
    requested_by: Option<Author>,
    purpose: CredentialPurpose,
    refused: bool,
}

/// What the token is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialPurpose {
    /// Reading a catalog for the owner or preparing an agent's tools for a run.
    ListTools,
    /// Sending one call of this tool (its bare name).
    Call {
        /// The tool's name on the server, without the toolset's prefix.
        tool: String,
    },
}

impl CredentialRequest {
    pub(crate) fn new(
        agent: AgentKey,
        requested_by: Option<Author>,
        purpose: CredentialPurpose,
    ) -> Self {
        Self {
            agent,
            requested_by,
            purpose,
            refused: false,
        }
    }

    /// The same question, asked again because the server refused the token given before.
    pub(crate) fn after_refusal(&self) -> Self {
        Self {
            refused: true,
            ..self.clone()
        }
    }

    /// The agent the token is for.
    #[must_use]
    pub fn agent(&self) -> &AgentKey {
        &self.agent
    }

    /// The owner inspecting a catalog, or the requester of a run. `None` for a run
    /// nobody asked for by name.
    #[must_use]
    pub fn requested_by(&self) -> Option<&Author> {
        self.requested_by.as_ref()
    }

    /// What the token is for.
    #[must_use]
    pub fn purpose(&self) -> &CredentialPurpose {
        &self.purpose
    }

    /// True when the server answered 401 to the token this function gave a moment ago: give a
    /// refreshed one, not the same.
    #[must_use]
    pub fn refused(&self) -> bool {
        self.refused
    }
}

/// The application's credential function, boxed.
pub(crate) type CredentialFn = Arc<
    dyn Fn(CredentialRequest) -> BoxFuture<'static, Result<Option<String>, ToolError>>
        + Send
        + Sync,
>;
