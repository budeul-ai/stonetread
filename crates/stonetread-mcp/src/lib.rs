//! `McpToolset`: the tools of an MCP server, reached over Streamable HTTP, as a StoneTread
//! toolset (api.md "toolset"; skills-and-toolsets.md "toolset", "규칙", "MCP에서 쓰는 것").
//!
//! For per-request access to several servers, use [`McpServer::provider`] with
//! [`McpBinding`]. For asynchronous access checks before dispatch and disclosure,
//! see [`McpToolsetBuilder::recheck`]. A task can forbid resending selected writes
//! with [`McpToolsetBuilder::observe_only_on_unknown`].
//!
//! To bind a user account, start with [`McpToolsetBuilder::for_account`]. For an operation
//! authorized by the requesting account owner, pass a [`CallAccount`] to
//! [`McpToolsetBuilder::call_once`] with a runtime context or
//! [`McpToolsetBuilder::call_once_for`] with a verified requester and local
//! request ID. Only the runtime manages approval questions, grants and
//! resumption. To inspect the available tools first, use
//! [`McpToolsetBuilder::discover_once`] or [`McpToolset::discover`] without starting a run.
//!
//! All builders default to MCP 2026-07-28. Select [`ProtocolRevision::V2025_11_25`] for
//! stateless initialization or [`ProtocolRevision::Auto`] to negotiate with a verified legacy
//! server before the first listing. The framework fixes the tool list for each run
//! and checks its gates before dispatch. The application supplies credentials for each
//! listing and call. [`McpToolset::call_raw`] runs one application-approved operation
//! with a fresh listing, the same gate and a final application check.
//!
//! If a 2025-11-25 server assigns a session ID, explicitly enable
//! [`McpToolsetBuilder::isolated_http_session`]. Each listing and each call owns
//! a separate session until cleanup. Use [`CallAccount::without_bearer`] or
//! [`McpToolsetBuilder::for_account_without_bearer`] only for servers configured
//! without a bearer token. Both options support agent runs with a bound owner,
//! explicit tools and a gate. Only that owner may request and approve a call.
//! The engine never retries an unknown result from either mode.
//!
//! Duplicate JSON object keys invalidate an MCP reply before it is decoded,
//! including errors and SSE messages. After dispatch, the toolset reports
//! an unknown result and calls [`ToolContext::forbid_unknown_retry`](stonetread_core::ToolContext::forbid_unknown_retry)
//! for that attempt. A new model call has its own ID. Applications still
//! need to reconcile uncertain effects with the original service.
//!
//! A runtime with a [file store](stonetread_core::files::FileStore) saves supported
//! PNG, JPEG and WebP blocks privately after the result check. Their references
//! are for the model only. Unsupported, oversized or invalid binary content
//! fails the result without replay. Without a store, the text includes the
//! existing omission notice. Raw calls still return the server's response.
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use stonetread_core::{Author, PermissionDecision};
//! use stonetread_mcp::McpToolset;
//!
//! let notion = McpToolset::http("notion", "https://mcp.example.com/mcp")
//!     // The application keeps the token of the account and gives it for every request.
//!     .credentials(|cx| async move {
//!         let _agent = cx.agent();
//!         Ok(Some("token-of-the-account".to_owned()))
//!     })
//!     .account("jiyoung@example.com")
//!     .account_owner(Author::user("jiyoung"))
//!     .tools(["search", "fetch", "create_page"])
//!     .gate(|tool, _args, _cx| match tool.name() {
//!         "search" | "fetch" => PermissionDecision::Open,
//!         _ => PermissionDecision::approval(format!("Run {} in Notion?", tool.name())).remember("notion.write"),
//!     })
//!     .idempotent(["search", "fetch"])
//!     .timeout(Duration::from_secs(30))
//!     .build()?;
//! # Ok::<(), stonetread_core::Error>(())
//! ```
//!
//! # What is shared, and the limits
//!
//! - Isolated HTTP sessions and explicit bearer-free accounts bypass the client and
//!   list registries entirely, including stale lists. For other agent runs the
//!   registries are process-wide. Reuse depends on the
//!   address, fixed headers, client identity, protocol, trust root and retry settings.
//!   The account and credential distinguish clients and private lists. A credential has a keyed
//!   fingerprint that exists only in this process. A token refreshed every hour means a new
//!   start and a new list read every hour. `.credentials(f)` needs `.account(label)`.
//! - Concurrent requests for a missing list share a read when credential, chosen tools
//!   and timeout agree. Every caller still obtains its own credentials. A zero-TTL
//!   response is never reused. Tool calls and forced refreshes always go to the server.
//! - `.timeout(d)` bounds each call of the credential function, the whole start of a
//!   connection, each page of a listing, and each call.
//! - One listing reads at most 1000 tools and 8 MiB of tool definitions (as JSON), over at most
//!   100 pages; beyond that the list is unreadable (`TOOLSET_UNAVAILABLE`). Only what the
//!   toolset offers is kept for a run: the tools of `.tools([..])` the server lists, or its
//!   first 64. [`McpToolCatalog`] reads all tools by default and never uses the registry.
//! - With fixed revisions the last list may stand in when the server does not answer. At most
//!   1000 fresh lists and 1000 last lists are kept (the oldest and the one used longest ago go
//!   first), and a last list older than a day is dropped.
//! - A client idle for 10 minutes is dropped, checked every minute; a failed start answers for
//!   2 seconds for the calls queued behind it.
//! - By default TLS uses the system root certificates. [`McpToolsetBuilder::tls_ca_pem`]
//!   replaces them with a single root for a fixed HTTPS endpoint.
//! - [`McpToolsetBuilder::retry_calls`] controls credential refresh and header negotiation.
//!   Auto never retries a tool call. Its listings are private and use the negotiated revision.
//!   Raw calls make one attempt and keep credentials out of the shared registries.
//! - Avoid logging wire payloads. In particular, rmcp trace events may include tool data.

mod config;
mod connect;
mod credentials;
mod outcome;
mod registry;
mod render;
mod toolset;
mod wire;

pub use config::McpToolsetConfig;
pub use connect::ProtocolRevision;
pub use credentials::{CredentialPurpose, CredentialRequest};
pub use toolset::{
    CallAccount, McpBinding, McpCallCheck, McpCheckPhase, McpServer, McpToolCatalog, McpToolset,
    McpToolsetBuilder,
};
