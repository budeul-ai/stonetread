//! `McpToolset`: the tools of an MCP server, reached over Streamable HTTP, as a StoneTread
//! toolset (api.md "toolset"; skills-and-toolsets.md "toolset", "규칙", "MCP에서 쓰는 것").
//!
//! Uses MCP 2026-07-28 over Streamable HTTP. The framework fixes the tool list for each run
//! and passes calls through the gates before this crate sends them. The application supplies
//! credentials for each listing and call.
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
//! - Clients and tool lists are process-wide. Every `McpToolset` with the same address, fixed
//!   headers, account label and credential shares them; the credential counts as a keyed
//!   fingerprint that exists only in this process. A token refreshed every hour means a new
//!   start and a new list read every hour. `.credentials(f)` needs `.account(label)`.
//! - Concurrent requests for a missing list share a read when credential, chosen tools
//!   and timeout agree. Every caller still obtains its own credentials. A zero-TTL
//!   response is never reused. Tool calls and forced refreshes always go to the server.
//! - `.timeout(d)` bounds each call of the credential function, the whole start of a
//!   connection, each page of a listing, and each call.
//! - One listing reads at most 1000 tools and 8 MiB of tool definitions (as JSON), over at most
//!   100 pages; beyond that the list is unreadable (`TOOLSET_UNAVAILABLE`). Only what the
//!   toolset offers is kept: the tools of `.tools([..])` the server lists, or its first 64.
//! - The last list a credential read stands in only when the server did not answer. At most
//!   1000 fresh lists and 1000 last lists are kept (the oldest and the one used longest ago go
//!   first), and a last list older than a day is dropped.
//! - A client idle for 10 minutes is dropped, checked every minute; a failed start answers for
//!   2 seconds for the calls queued behind it.
//! - TLS checks certificates against the system's CA certificates. Without them (a slim Linux
//!   image) `https://` servers are not reached, logged once, and `http://` servers work.
//! - Everything is logged under the target `stonetread_mcp`; failures in detail at `debug`.

mod config;
mod connect;
mod credentials;
mod outcome;
mod registry;
mod render;
mod toolset;

pub use config::McpToolsetConfig;
pub use credentials::{CredentialPurpose, CredentialRequest};
pub use toolset::{McpToolset, McpToolsetBuilder};
