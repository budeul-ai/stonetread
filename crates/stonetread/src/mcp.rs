//! Remote tools over Streamable HTTP (feature `mcp`).
//!
//! [`McpToolsetBuilder::for_account`] binds an account to its owner and credential source.
//! [`McpToolsetBuilder::discover_once`] lists the tools for an owner without a run.
//! [`McpToolsetBuilder::call_once`] consumes a [`CallAccount`] for one authorized operation.
//! All configurations default to [`ProtocolRevision::V2026_07_28`]. Explicitly select
//! [`ProtocolRevision::Auto`] for negotiation or [`ProtocolRevision::V2025_11_25`] for
//! stateless initialization. For [`McpToolsetBuilder::isolated_http_session`] or
//! [`McpToolsetBuilder::for_account_without_bearer`] in an agent, bind the owner,
//! select tools and set a gate. Each listing and call is private to the owner.
//! See [`McpToolset::call_raw`] to use an existing toolset's gate.

pub use stonetread_mcp::{
    CallAccount, CredentialPurpose, CredentialRequest, McpToolCatalog, McpToolset,
    McpToolsetBuilder, McpToolsetConfig, ProtocolRevision,
};
