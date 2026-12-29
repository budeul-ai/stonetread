//! Bind a credential to one operation without registering a new client or provider.

use std::future::ready;
use std::sync::Mutex;

use serde_json::Value;
use stonetread_core::{
    Author, PermissionDecision, ToolContext, ToolError, ToolsetCall, ToolsetCallError, limits,
};

use super::{McpToolCatalog, McpToolsetBuilder, call_credential, raw::Dispatch};
use crate::credentials::CredentialRequest;

/// The verified connection, its owner and optional bearer token for [`McpToolsetBuilder::call_once`],
/// [`McpToolsetBuilder::call_once_for`] or [`McpToolsetBuilder::discover_once`].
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

/// The exact operation passed to [`McpToolsetBuilder::call_once_for`]'s last check.
/// The application can compare these values with its original request and
/// atomically claim the request ID. No token or approval identity is exposed.
pub struct McpCallCheck {
    request_id: String,
    requested_by: Author,
    account_id: String,
    url: String,
    call: ToolsetCall,
}

impl McpCallCheck {
    /// The application's stable, local operation ID.
    #[must_use]
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// The authenticated requester, verified to be this account's owner.
    #[must_use]
    pub fn requested_by(&self) -> &Author {
        &self.requested_by
    }

    /// The verified account's connection ID.
    #[must_use]
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// The endpoint selected by the application.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The selected remote name and arguments after schema validation.
    #[must_use]
    pub fn call(&self) -> &ToolsetCall {
        &self.call
    }
}

impl McpToolsetBuilder {
    fn unbound(&self) -> bool {
        self.account_binding.is_none()
            && self.config.account.is_none()
            && self.config.account_owner.is_none()
            && self.credentials.is_none()
    }

    fn accepts_once(&self, call: &ToolsetCall) -> bool {
        self.unbound()
            && self.gate.is_none()
            && self.recheck.is_none()
            && self.config.policy.is_none()
            && self
                .config
                .tools
                .as_ref()
                .is_some_and(|tools| tools.contains(&call.tool))
            && !call.tool.trim().is_empty()
            && call.arguments.is_object()
            && limits::check_json("arguments", &call.arguments).is_ok()
    }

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
        if requested_by != &owner || !self.unbound() {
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
        Box::pin(set.fresh_catalog(token, false)).await
    }

    /// Send a single, already authorized owner operation outside a runtime.
    ///
    /// Authenticate the requester and verify the destination and authorization
    /// before calling. Select the allowed `tools` explicitly. The builder must
    /// have no account, credentials, gate or policy. No agent, approval identity,
    /// grant or question is created. Use [`Self::call_once`] with an existing
    /// [`ToolContext`] for a runtime operation.
    ///
    /// `request_id` is 1–128 printable ASCII bytes without spaces. It stays
    /// local. After a fresh listing and schema check, `before_call` receives
    /// the exact operation once. Revalidate access and claim the ID in the
    /// application's own journal there. Returning false or timing out stops
    /// dispatch. The SDK never resends a call or deduplicates separate invocations.
    /// Withhold private results unless access is still valid. Reconcile uncertain
    /// effects with the original service, including after dropping a future.
    ///
    /// ```no_run
    /// # use serde_json::{Value, json};
    /// # use stonetread_core::{Author, ToolsetCall, ToolsetCallError};
    /// # use stonetread_mcp::{CallAccount, McpToolset, McpCallCheck};
    /// # async fn submit(
    /// #     token: &str, requester: &Author, request_id: &str,
    /// #     claim: impl AsyncFnOnce(McpCallCheck) -> bool,
    /// # ) -> Result<Value, ToolsetCallError> {
    /// let account = CallAccount::new("stock-1", Author::user("sam"), token);
    /// let call = ToolsetCall { tool: "reserve".into(), arguments: json!({"item": "A7"}) };
    /// McpToolset::http("stock", "https://stock.example/mcp")
    ///     .tools(["reserve"])
    ///     .call_once_for(account, call, requester, request_id, |check| async move {
    ///         claim(check).await
    ///     })
    ///     .await
    /// # }
    /// ```
    pub async fn call_once_for<Fut>(
        self,
        account: CallAccount<'_>,
        call: ToolsetCall,
        requested_by: &Author,
        request_id: &str,
        before_call: impl FnOnce(McpCallCheck) -> Fut,
    ) -> Result<Value, ToolsetCallError>
    where
        Fut: Future<Output = bool>,
    {
        let CallAccount { id, owner, token } = account;
        if requested_by != &owner
            || requested_by.validate().is_err()
            || request_id.is_empty()
            || request_id.len() > limits::MAX_ID_LEN
            || !request_id.bytes().all(|b| b.is_ascii_graphic())
            || !self.accepts_once(&call)
        {
            return Err(ToolsetCallError::NotSent("invalid owner operation".into()));
        }
        let checked = McpCallCheck {
            request_id: request_id.to_owned(),
            requested_by: requested_by.clone(),
            account_id: id.clone(),
            url: self.config.url.clone(),
            call: call.clone(),
        };
        let mut builder = self.account(id).account_owner(owner);
        builder.without_bearer = token.is_none();
        let set = builder.retry_calls(false).build_inner(true).map_err(|_| {
            ToolsetCallError::NotSent("invalid owner operation configuration".into())
        })?;
        let source = Dispatch::Owner {
            requester: requested_by,
            token,
        };
        // Defer even the synchronous part of the callback until the live
        // tool has been selected and the arguments validated.
        Box::pin(set.dispatch_raw(call, source, async move { before_call(checked).await })).await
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
        if !self.accepts_once(&call)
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
