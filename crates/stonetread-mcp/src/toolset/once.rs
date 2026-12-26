//! Bind a credential to one operation without registering a new client or provider.

use std::future::ready;
use std::sync::Mutex;

use serde_json::Value;
use stonetread_core::{
    Author, PermissionDecision, ToolContext, ToolError, ToolsetCall, ToolsetCallError, limits,
};

use super::{McpToolCatalog, McpToolsetBuilder, call_credential};
use crate::credentials::CredentialRequest;

/// The verified connection, its owner and optional bearer token for [`McpToolsetBuilder::call_once`]
/// or [`McpToolsetBuilder::discover_once`].
/// The token is borrowed for one operation. The account is consumed and has no debug, cloning
/// or serialization implementation.
///
/// ```compile_fail,E0277
/// # use stonetread_mcp::CallAccount;
/// fn printable<T: std::fmt::Debug>() {}
/// printable::<CallAccount<'static>>();
/// ```
///
/// ```compile_fail,E0277
/// # use stonetread_mcp::CallAccount;
/// fn duplicable<T: Clone>() {}
/// duplicable::<CallAccount<'static>>();
/// ```
///
/// ```compile_fail,E0277
/// # use stonetread_mcp::CallAccount;
/// fn serializable<T: serde::Serialize>() {}
/// serializable::<CallAccount<'static>>();
/// ```
pub struct CallAccount<'a> {
    id: String,
    owner: Author,
    token: Option<&'a str>,
}

impl<'a> CallAccount<'a> {
    /// Bind an application-verified connection ID and owner to a token without a Bearer prefix.
    /// Validation happens before the operation is sent.
    #[must_use]
    pub fn new(id: impl Into<String>, owner: Author, token: &'a str) -> Self {
        Self {
            id: id.into(),
            owner,
            token: Some(token),
        }
    }

    /// Explicitly omit the bearer header for one endpoint that does not use
    /// token authentication. An empty or missing credential is never a signal
    /// to switch to this mode. The requesting owner is still checked.
    #[must_use]
    pub fn without_bearer(id: impl Into<String>, owner: Author) -> Self {
        Self {
            id: id.into(),
            owner,
            token: None,
        }
    }
}

impl McpToolsetBuilder {
    /// Inspect the verified owner's tools without starting a run or calling a tool.
    ///
    /// The application authenticates `requested_by` independently and verifies the server
    /// address before sending a credential. The builder must not already have an account,
    /// owner or credentials. A fresh connection reads all pages without using a cache,
    /// retrying, or following redirects. See [`McpToolCatalog`] for selection and limits.
    ///
    /// ```no_run
    /// # use stonetread_core::{Author, ToolsetCallError};
    /// # use stonetread_mcp::{CallAccount, McpToolset, ProtocolRevision};
    /// # async fn inspect(token: &str, requester: &Author) -> Result<(), ToolsetCallError> {
    /// let account = CallAccount::new("parcels-1", Author::user("sam"), token);
    /// let catalog = McpToolset::http("parcels", "https://parcels.example/mcp/")
    ///     .protocol_revision(ProtocolRevision::Auto)
    ///     .discover_once(account, requester)
    ///     .await?;
    /// let names: Vec<_> = catalog.tools.iter().map(|tool| tool.name()).collect();
    /// # Ok(())
    /// # }
    /// ```
    pub async fn discover_once(
        self,
        account: CallAccount<'_>,
        requested_by: &Author,
    ) -> Result<McpToolCatalog, ToolsetCallError> {
        let CallAccount { id, owner, token } = account;
        if requested_by != &owner
            || self.account_binding.is_some()
            || self.config.account.is_some()
            || self.config.account_owner.is_some()
            || self.credentials.is_some()
        {
            return Err(ToolsetCallError::NotSent(
                "invalid MCP discovery authorization".into(),
            ));
        }
        let mut builder = self.account(id).account_owner(owner);
        builder.without_bearer = token.is_none();
        let set = builder
            .retry_calls(false)
            .build_inner(true)
            .map_err(|_| ToolsetCallError::NotSent("invalid MCP discovery configuration".into()))?;
        Box::pin(set.fresh_catalog(token)).await
    }

    /// Dispatch one operation the application authorized for the requesting account owner.
    /// The builder must specify `tools` and leave credentials, account, owner, gate and policy
    /// unset. Uses [`Self::for_account`] and [`super::McpToolset::call_raw`]. The credential is
    /// supplied once and never enters the shared client or listing registries.
    ///
    /// The application supplies the authenticated context for the exact request. If it bears
    /// an approver, that must be the owner too. An automatic approval can omit the approver.
    /// Recheck the current grant, destination, arguments and operation identity in
    /// `before_call`. Check access again before disclosing the result.
    ///
    /// ```no_run
    /// # use serde_json::{Value, json};
    /// # use stonetread_core::{Author, ToolContext, ToolsetCall, ToolsetCallError};
    /// # use stonetread_mcp::{CallAccount, McpToolset};
    /// # async fn lookup(token: &str, cx: &ToolContext, still_allowed: impl Future<Output = bool>)
    /// #     -> Result<Value, ToolsetCallError> {
    /// let account = CallAccount::new("parcels-1", Author::user("sam"), token);
    /// let call = ToolsetCall {
    ///     tool: "track_parcel".into(), arguments: json!({"parcel":"123"}),
    /// };
    /// McpToolset::http("parcels", "https://parcels.example/mcp/")
    ///     .tools(["track_parcel"])
    ///     .call_once(account, call, cx, still_allowed)
    ///     .await
    /// # }
    /// ```
    pub async fn call_once(
        self,
        account: CallAccount<'_>,
        call: ToolsetCall,
        cx: &ToolContext,
        before_call: impl Future<Output = bool>,
    ) -> Result<Value, ToolsetCallError> {
        let CallAccount { id, owner, token } = account;
        if self.gate.is_some()
            || self.config.policy.is_some()
            || !self
                .config
                .tools
                .as_ref()
                .is_some_and(|tools| tools.contains(&call.tool))
            || call.tool.trim().is_empty()
            || !call.arguments.is_object()
            || limits::check_json("arguments", &call.arguments).is_err()
            || cx.is_cancelled()
            || cx.requested_by() != Some(&owner)
            || cx.approved_by().is_some_and(|by| by != &owner)
            || cx.scope().validate().is_err()
            || cx.run_id().validate().is_err()
            || cx.agent().validate().is_err()
            || cx.tool_call_id().validate().is_err()
        {
            return Err(ToolsetCallError::NotSent(
                "invalid single-call authorization".into(),
            ));
        }
        let builder = if let Some(token) = token {
            self.for_account(
                id,
                owner,
                one_credential(call_credential(cx, &call.tool), token),
            )
        } else {
            self.for_account_without_bearer(id, owner)
        };
        let context = cx.clone();
        let expected = call.clone();
        let toolset = builder
            .retry_calls(false)
            .gate(move |tool, args, active| {
                if same_operation(&context, &expected, active, tool.name(), args) {
                    PermissionDecision::Open
                } else {
                    PermissionDecision::deny("the approved operation changed")
                }
            })
            .build_inner(true)
            .map_err(|_| ToolsetCallError::NotSent("invalid single-call configuration".into()))?;
        // Keep the transport state machine off the caller’s stack.
        Box::pin(toolset.call_raw(call, cx, before_call)).await
    }
}

fn same_operation(
    expected: &ToolContext,
    call: &ToolsetCall,
    actual: &ToolContext,
    tool: &str,
    args: &Value,
) -> bool {
    !actual.is_cancelled()
        && tool == call.tool
        && args == &call.arguments
        && expected.scope() == actual.scope()
        && expected.run_id() == actual.run_id()
        && expected.agent() == actual.agent()
        && expected.tool_call_id() == actual.tool_call_id()
        && expected.requested_by() == actual.requested_by()
        && expected.approved_by() == actual.approved_by()
}

fn one_credential(
    expected: CredentialRequest,
    token: &str,
) -> impl Fn(CredentialRequest) -> std::future::Ready<Result<Option<String>, ToolError>> + use<> {
    let token = Mutex::new(Some(token.to_owned()));
    move |request| {
        let value = token.lock().ok().and_then(|mut slot| slot.take());
        ready(
            value
                .filter(|_| request == expected)
                .map(Some)
                .ok_or_else(|| ToolError::new("credential unavailable for this operation")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stonetread_core::ToolContextParts;

    fn operation() -> ToolContextParts {
        let mut parts = ToolContextParts::new("t".into(), "r".into(), "agent".into(), "c".into());
        parts.requested_by = Some(Author::user("alice"));
        parts.approved_by = parts.requested_by.clone();
        parts
    }

    #[test]
    fn one_grant_covers_only_the_original_operation() {
        let context = ToolContext::new(operation());
        let call = ToolsetCall {
            tool: "track".into(),
            arguments: json!({"parcel":1}),
        };
        let matches = |actual: ToolContextParts| {
            same_operation(
                &context,
                &call,
                &ToolContext::new(actual),
                "track",
                &call.arguments,
            )
        };
        assert!(matches(operation()));
        assert!(!same_operation(
            &context,
            &call,
            &context,
            "edit",
            &call.arguments
        ));
        assert!(!same_operation(
            &context,
            &call,
            &context,
            "track",
            &json!({"parcel":2})
        ));
        let changes: [fn(&mut ToolContextParts); 7] = [
            |cx| cx.scope = "other".into(),
            |cx| cx.run_id = "other".into(),
            |cx| cx.agent = "other".into(),
            |cx| cx.tool_call_id = "other".into(),
            |cx| cx.requested_by = Some(Author::user("bob")),
            |cx| cx.approved_by = None,
            |cx| cx.cancel.cancel(),
        ];
        for change in changes {
            let mut actual = operation();
            change(&mut actual);
            assert!(!matches(actual));
        }
    }

    #[tokio::test]
    async fn a_credential_can_be_consumed_only_once_by_the_expected_call() {
        let cx = ToolContext::new(operation());
        let req = call_credential(&cx, "track");
        let credential = one_credential(req.clone(), "sample");
        assert_eq!(
            credential(req.clone()).await.unwrap().as_deref(),
            Some("sample")
        );
        assert!(credential(req.clone()).await.is_err());
        for other in [req.after_refusal(), call_credential(&cx, "edit")] {
            let credential = one_credential(req.clone(), "sample");
            assert!(credential(other).await.is_err());
            assert!(credential(req.clone()).await.is_err());
        }
    }
}
