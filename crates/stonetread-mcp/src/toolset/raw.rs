//! Application-owned approvals use the same credentials, listing, gate and transport as a run.

mod pool;

use std::time::Duration;

use rmcp::model::{ErrorCode, ServerResult};
use serde_json::Value;
use stonetread_core::limits::{
    MAX_TOOLSET_SCHEMA_BYTES, MAX_TOOLSET_SCHEMA_DEPTH, check_json, check_schema_value, json_depth,
};
use stonetread_core::{
    Author, PermissionDecision, ToolContext, Toolset, ToolsetCall, ToolsetCallError,
};

use super::{
    Answer, Channel, MAX_TOOLS, McpToolset, before_dispatch, call_credential, call_request,
    session::Session, until_stopped,
};
use crate::outcome::Failure;

/// Only runtime dispatches carry an engine grant. An owner operation has
/// its own mandatory application check and never constructs a run context.
#[derive(Clone, Copy)]
pub(super) enum Dispatch<'a> {
    Run(&'a ToolContext),
    Raw(&'a ToolContext),
    Owner {
        requester: &'a Author,
        token: Option<&'a str>,
    },
}

impl<'a> Dispatch<'a> {
    fn authorized_for(self, set: &McpToolset) -> bool {
        match self {
            Self::Owner { requester, token } => {
                set.account_owner() == Some(requester)
                    && set.account_key.account.is_some()
                    && set.chosen.is_some()
                    && set.gate.is_none()
                    && set.credentials.is_none()
                    && set.without_bearer == token.is_none()
            }
            Self::Run(cx) | Self::Raw(cx) => {
                !set.private_transport()
                    || (set.account_key.account.is_some()
                        && set.chosen.is_some()
                        && set.gate.is_some()
                        && set.owner_context(cx))
            }
        }
    }

    fn context(self) -> Option<&'a ToolContext> {
        match self {
            Self::Run(cx) | Self::Raw(cx) => Some(cx),
            Self::Owner { .. } => None,
        }
    }

    fn requester(self) -> Option<&'a Author> {
        match self {
            Self::Run(cx) | Self::Raw(cx) => cx.requested_by(),
            Self::Owner { requester, .. } => Some(requester),
        }
    }

    async fn prepare<T>(
        self,
        work: impl Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        match self.context() {
            Some(cx) => until_stopped(cx, work).await,
            None => work.await,
        }
    }
}

impl McpToolset {
    /// Run one application-selected tool in its own credential scope. Returns the JSON
    /// representation of rmcp's complete `CallToolResult`, including `content`,
    /// `structuredContent`, `isError` and `_meta`, without rendering it for a model.
    ///
    /// Use the runtime context for **this** operation. The application must check the requester,
    /// account, tool and arguments before calling. This method gets a call credential once,
    /// negotiates a fresh MCP connection and checks the list, schema and gate. An approval gate
    /// requires `cx.approved_by()` to identify the account owner (or the requester when the
    /// toolset has no owner). Input and denial gates stop the call.
    ///
    /// `before_call` must recheck the exact grant and arguments just before dispatch. Returning
    /// false or timing out yields [`ToolsetCallError::NotSent`]. This method never reuses a
    /// cached MCP client or listing, follows a redirect or retries. An idle HTTPS transport
    /// may be reused for the same account, credential, server and tool scope for up to 30 seconds.
    /// Isolated sessions and explicit connections without a bearer require the
    /// original owner, selected tools and an explicit gate. Neither reuses a
    /// transport across calls. Session cleanup runs in the background so
    /// a slow DELETE cannot delay the tool result. The application records
    /// the outcome, checks
    /// `isError` and controls result disclosure.
    /// Do not replay an unknown outcome.
    ///
    /// ```no_run
    /// # use serde_json::{Value, json};
    /// # use stonetread_core::{ToolContext, ToolsetCall, ToolsetCallError};
    /// # use stonetread_mcp::McpToolset;
    /// # async fn track(set: &McpToolset, cx: &ToolContext, still_allowed: impl Future<Output = bool>)
    /// #     -> Result<Value, ToolsetCallError> {
    /// let call = ToolsetCall {
    ///     tool: "track_parcel".into(),
    ///     arguments: json!({"parcel": "123"}),
    /// };
    /// set.call_raw(call, cx, still_allowed).await
    /// # }
    /// ```
    pub async fn call_raw(
        &self,
        call: ToolsetCall,
        cx: &ToolContext,
        before_call: impl Future<Output = bool>,
    ) -> Result<Value, ToolsetCallError> {
        if self.recheck.is_none() {
            return Box::pin(self.dispatch_raw(call, Dispatch::Raw(cx), before_call)).await;
        }
        let outcome =
            Box::pin(self.dispatch_raw(call.clone(), Dispatch::Raw(cx), before_call)).await;
        if matches!(&outcome, Ok(_) | Err(ToolsetCallError::Unknown(_)))
            && !self
                .app_check(super::McpCheckPhase::BeforeResult, &call, cx)
                .await
        {
            cx.forbid_unknown_retry();
            return Err(ToolsetCallError::Unknown("MCP result withheld".into()));
        }
        outcome
    }

    pub(super) async fn dispatch_raw(
        &self,
        call: ToolsetCall,
        source: Dispatch<'_>,
        before_call: impl Future<Output = bool>,
    ) -> Result<Value, ToolsetCallError> {
        if !source.authorized_for(self) {
            return Err(ToolsetCallError::NotSent(
                "invalid MCP operation authorization".into(),
            ));
        }
        if !self.selected(&call.tool) {
            return Err(not_selected());
        }
        if source.context().is_some_and(ToolContext::is_cancelled)
            || !call.arguments.is_object()
            || check_json("arguments", &call.arguments).is_err()
        {
            return Err(ToolsetCallError::NotSent(
                "cancelled or invalid tool call".into(),
            ));
        }
        let provided;
        let token = match source {
            Dispatch::Owner { token, .. } => token,
            Dispatch::Run(cx) | Dispatch::Raw(cx) => {
                let request = call_credential(cx, &call.tool);
                provided = until_stopped(cx, self.token(&request))
                    .await
                    .map_err(|error| redacted(&error))?;
                provided.as_deref()
            }
        };
        if token
            .is_some_and(|value| value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(ToolsetCallError::NotSent("invalid MCP credential".into()));
        }
        if self.isolated_http_session {
            let session = source
                .prepare(Box::pin(Session::open(self, token)))
                .await
                .map_err(|error| redacted(&error))?;
            let result =
                Box::pin(self.call_checked(Channel::Isolated(&session), call, source, before_call))
                    .await;
            // Drop schedules one bounded DELETE. Do not let a stalled cleanup
            // consume the caller's deadline after the tool already answered.
            drop(session);
            return result;
        }
        let transport = pool::Transport::take(self, token, &call.tool, source.requester())?;
        let conn = source
            .prepare(Box::pin(self.start_client(
                &transport.http,
                token,
                self.timeout,
                false,
            )))
            .await
            .map_err(|error| redacted(&error))?;
        let result =
            Box::pin(self.call_checked(Channel::Stateless(&conn), call, source, before_call))
                .await?;
        if let Dispatch::Owner {
            token: Some(secret),
            ..
        } = source
            && super::session::echoes(&result, secret)
        {
            return Err(ToolsetCallError::Unknown("MCP result withheld".into()));
        }
        if result.get("isError").is_none_or(|error| error == false) {
            transport.release();
        }
        Ok(result)
    }

    async fn call_checked(
        &self,
        conn: Channel<'_>,
        call: ToolsetCall,
        source: Dispatch<'_>,
        before_call: impl Future<Output = bool>,
    ) -> Result<Value, ToolsetCallError> {
        let pages = source
            .prepare(self.read_selected_pages(conn, None, MAX_TOOLS))
            .await
            .map_err(before_dispatch)
            .map_err(|error| redacted(&error))?;
        let mut matching = pages.tools.iter().filter(|tool| tool.name == call.tool);
        let tool = self.toolset_tool(matching.next().ok_or_else(not_selected)?);
        if matching.next().is_some() {
            return Err(not_selected());
        }
        let schema = tool.input_schema();
        if schema["type"] != "object"
            || json_depth(schema) > MAX_TOOLSET_SCHEMA_DEPTH
            || serde_json::to_vec(schema).map_or(usize::MAX, |bytes| bytes.len())
                > MAX_TOOLSET_SCHEMA_BYTES
            || check_schema_value(schema, &call.arguments).is_err()
        {
            return Err(ToolsetCallError::NotSent(
                "invalid tool schema or arguments".into(),
            ));
        }
        // A remembered grant may have expired or been revoked during the
        // credential request or tools/list. Also check the live application
        // gate after the store read. Direct calls supply their own check.
        let refused = || ToolsetCallError::NotSent("tool call not authorized".into());
        if let Some(cx) = source.context() {
            let from_run = matches!(source, Dispatch::Run(_));
            if !self
                .app_check(super::McpCheckPhase::BeforeSend, &call, cx)
                .await
            {
                return Err(refused());
            }
            if from_run && !self.grant_current(cx).await {
                return Err(ToolsetCallError::NotSent("MCP grant unavailable".into()));
            }
            let decision = self.configured_gate(&tool, &call.arguments, cx);
            if from_run && !self.still_matches(&tool, &call.arguments, cx, &decision) {
                return Err(ToolsetCallError::ToolChanged(
                    "MCP tool or permission changed".into(),
                ));
            }
            let allowed = match decision {
                PermissionDecision::Open => true,
                PermissionDecision::Approval(_) => cx.approved_by().is_some_and(|approver| {
                    self.account_owner().or_else(|| cx.requested_by()) == Some(approver)
                }),
                PermissionDecision::Input(_) | PermissionDecision::Deny(_) => false,
            };
            if !allowed {
                return Err(refused());
            }
        }
        // No path, including a verified owner operation outside the runtime,
        // can bypass the application's final check.
        if !check(source.context(), self.timeout, before_call).await {
            return Err(refused());
        }
        let Value::Object(arguments) = call.arguments else {
            unreachable!()
        };
        let answer = conn
            .send(
                self,
                call_request(&call.tool, Some(arguments)),
                source.context(),
            )
            .await
            .map_err(|error| redacted(&error))?;
        raw_result(answer)
    }
}

async fn check(
    cx: Option<&ToolContext>,
    timeout: Duration,
    before_call: impl Future<Output = bool>,
) -> bool {
    let check = tokio::time::timeout(timeout, before_call);
    match cx {
        Some(cx) => tokio::select! {
            biased;
            () = cx.cancelled() => false,
            result = check => result.unwrap_or(false),
        },
        None => check.await.unwrap_or(false),
    }
}

fn not_selected() -> ToolsetCallError {
    ToolsetCallError::ToolChanged("tool is not available in this toolset".into())
}

fn redacted(failure: &Failure) -> ToolsetCallError {
    match failure {
        Failure::Unauthorized { .. } => {
            ToolsetCallError::Unauthorized("MCP credential refused".into())
        }
        Failure::Unknown(_) => ToolsetCallError::Unknown("MCP tool outcome unknown".into()),
        Failure::ToolGone(_) => not_selected(),
        Failure::RejectedResponse(_) | Failure::NotSent(_) | Failure::NoAnswer(_) => {
            ToolsetCallError::NotSent("MCP call not sent".into())
        }
    }
}

fn raw_result(answer: Answer) -> Result<Value, ToolsetCallError> {
    let unknown = || ToolsetCallError::Unknown("no complete MCP tool result".into());
    match answer {
        Answer::Result(result) => match *result {
            ServerResult::CallToolResult(result) => {
                serde_json::to_value(result).map_err(|_| unknown())
            }
            _ => Err(unknown()),
        },
        Answer::Rpc(error) if error.code == ErrorCode::METHOD_NOT_FOUND => Err(not_selected()),
        Answer::Rpc(error)
            if matches!(
                error.code,
                ErrorCode::INVALID_PARAMS | ErrorCode::HEADER_MISMATCH
            ) =>
        {
            Err(ToolsetCallError::NotSent(
                "MCP server refused the request".into(),
            ))
        }
        Answer::Rpc(_) | Answer::TooLarge => Err(unknown()),
    }
}
