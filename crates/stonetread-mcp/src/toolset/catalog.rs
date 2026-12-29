//! Owner-authorized inspection outside a run. Never seeds the client or listing registry.

use std::collections::HashSet;
use std::fmt;

use stonetread_core::{AgentKey, Author, ToolsetCallError, ToolsetTool};

use super::{Channel, McpToolset, session::Session};
use crate::connect;
use crate::credentials::{CredentialPurpose, CredentialRequest};
use crate::outcome::Failure;

/// The result of [`crate::McpToolsetBuilder::discover_once`] or [`McpToolset::discover`].
///
/// Without [`crate::McpToolsetBuilder::tools`] a catalog includes every tool, even beyond the
/// first 64 offered to a run. With a selection it includes only selected tools that exist.
/// More than 1,000 tools, 100 pages or 8 MiB of definitions fails the entire operation.
/// The catalog is never served from cache and a failed page yields no partial result.
///
/// All server descriptions, schemas and hints are untrusted. Discovery neither grants
/// permission nor guarantees that a tool can be offered to a model. Before a call, compare
/// the live definition with the approved one in the toolset's gate.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct McpToolCatalog {
    /// Selected tools in server order, with bare names.
    pub tools: Vec<ToolsetTool>,
    /// The agreed MCP protocol version.
    pub revision: String,
    /// Total tools on all pages, including names outside the selection.
    pub server_tools: usize,
}

impl McpToolCatalog {
    /// Whether the configured selection excluded any tools on this server.
    #[must_use]
    pub fn is_filtered(&self) -> bool {
        self.tools.len() < self.server_tools
    }
}

impl fmt::Debug for McpToolCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Server-provided metadata can contain private data.
        f.debug_struct("McpToolCatalog")
            .field("tools", &self.tools.len())
            .field("revision", &self.revision)
            .field("server_tools", &self.server_tools)
            .finish()
    }
}

impl McpToolset {
    /// Inspect tools for an authenticated owner using this toolset's credential provider.
    ///
    /// Supply the intended agent and the authenticated requester. A bound account must
    /// have that requester as its owner. The provider receives one [`CredentialPurpose::ListTools`]
    /// request. A public server may be inspected without any account or credentials.
    /// For a single borrowed bearer token use [`crate::McpToolsetBuilder::discover_once`].
    pub async fn discover(
        &self,
        agent: &AgentKey,
        requested_by: &Author,
    ) -> Result<McpToolCatalog, ToolsetCallError> {
        self.owner_catalog(agent, requested_by, false).await
    }

    pub(super) async fn owner_catalog(
        &self,
        agent: &AgentKey,
        requested_by: &Author,
        for_run: bool,
    ) -> Result<McpToolCatalog, ToolsetCallError> {
        if agent.validate().is_err()
            || requested_by.validate().is_err()
            || ((self.account_key.account.is_some() || self.account_owner.is_some())
                && self.account_owner.as_ref() != Some(requested_by))
        {
            return Err(ToolsetCallError::NotSent(
                "invalid MCP discovery authorization".into(),
            ));
        }
        let request = CredentialRequest::new(
            agent.clone(),
            Some(requested_by.clone()),
            CredentialPurpose::ListTools,
        );
        let token = self
            .token(&request)
            .await
            .map_err(|error| discovery_error(&error))?;
        self.fresh_catalog(token.as_deref(), for_run).await
    }

    pub(super) async fn fresh_catalog(
        &self,
        token: Option<&str>,
        for_run: bool,
    ) -> Result<McpToolCatalog, ToolsetCallError> {
        if token.is_some_and(|t| t.is_empty() || !t.bytes().all(|b| b.is_ascii_graphic())) {
            return Err(ToolsetCallError::NotSent("invalid MCP credential".into()));
        }
        if self.isolated_http_session {
            let session = Box::pin(Session::open(self, token))
                .await
                .map_err(|error| discovery_error(&error))?;
            let result = self.catalog_on(Channel::Isolated(&session), for_run).await;
            session.close().await;
            return result;
        }
        let http = connect::direct_http(
            &self.account_key.url,
            self.account_key.transport.ca_pem.as_deref(),
        )
        .map_err(|_| ToolsetCallError::NotSent("invalid MCP discovery configuration".into()))?;
        let conn = self
            .start_client(&http, token, self.timeout, false)
            .await
            .map_err(|error| discovery_error(&error))?;
        self.catalog_on(Channel::Stateless(&conn), for_run).await
    }

    async fn catalog_on(
        &self,
        conn: Channel<'_>,
        for_run: bool,
    ) -> Result<McpToolCatalog, ToolsetCallError> {
        let pages = self
            .read_all_pages(conn, None)
            .await
            .map_err(|error| discovery_error(&error))?;
        let tools = if for_run {
            self.run_members(&pages.tools)
        } else {
            pages
                .tools
                .iter()
                .filter(|tool| self.selected(&tool.name))
                .collect()
        };
        let mut names = HashSet::new();
        if tools
            .iter()
            .any(|tool| tool.name.trim().is_empty() || !names.insert(tool.name.as_ref()))
        {
            return Err(ToolsetCallError::NotSent("ambiguous MCP tool names".into()));
        }
        Ok(McpToolCatalog {
            revision: conn.revision().version().to_string(),
            server_tools: pages.server_tools,
            tools: tools
                .into_iter()
                .map(|tool| self.toolset_tool(tool))
                .collect(),
        })
    }
}

fn discovery_error(error: &Failure) -> ToolsetCallError {
    match error {
        Failure::Unauthorized { .. } => {
            ToolsetCallError::Unauthorized("MCP credential refused".into())
        }
        _ => ToolsetCallError::NotSent("MCP discovery failed".into()),
    }
}
