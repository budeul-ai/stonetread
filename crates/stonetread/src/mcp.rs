//! Remote tools over Streamable HTTP (feature `mcp`).
//!
//! [`McpToolsetBuilder::for_account`] binds an account to its owner and credential source.
//! [`McpToolsetBuilder::call_once`] binds one owner-authorized operation. Both default to
//! [`ProtocolRevision::Auto`]. The original [`McpToolset`] builder defaults to
//! [`ProtocolRevision::V2026_07_28`]. Select [`ProtocolRevision::V2025_11_25`] for stateless
//! initialization. See [`McpToolset::call_raw`] to use an existing toolset's gate.

pub use stonetread_mcp::{
    CredentialPurpose, CredentialRequest, McpToolset, McpToolsetBuilder, McpToolsetConfig,
    ProtocolRevision,
};
