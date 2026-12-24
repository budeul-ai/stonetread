//! Remote tools over Streamable HTTP (feature `mcp`).
//!
//! [`McpToolsetBuilder::for_account`] binds an account to its owner and credential source.
//! [`McpToolsetBuilder::call_once`] consumes a [`CallAccount`] for one authorized operation.
//! All configurations default to [`ProtocolRevision::V2026_07_28`]. Explicitly select
//! [`ProtocolRevision::Auto`] for negotiation or [`ProtocolRevision::V2025_11_25`] for
//! stateless initialization. See [`McpToolset::call_raw`] to use an existing toolset's gate.

pub use stonetread_mcp::{
    CallAccount, CredentialPurpose, CredentialRequest, McpToolset, McpToolsetBuilder,
    McpToolsetConfig, ProtocolRevision,
};
