//! Application-owned approvals use the same credentials, listing, gate and transport as a run.

mod pool;

use std::time::Duration;

use rmcp::model::{ErrorCode, ServerResult};
use serde_json::Value;
use stonetread_core::limits::{
    MAX_TOOLSET_SCHEMA_BYTES, MAX_TOOLSET_SCHEMA_DEPTH, check_json, check_schema_value, json_depth,
};
use stonetread_core::{PermissionDecision, ToolContext, Toolset, ToolsetCall, ToolsetCallError};

use super::{Answer, McpToolset, before_dispatch, call_credential, call_request, until_stopped};
use crate::outcome::Failure;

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
    /// The application records the outcome, checks `isError` and controls result disclosure.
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
        if !self.selected(&call.tool) {
            return Err(not_selected());
        }
        if cx.is_cancelled()
            || !call.arguments.is_object()
            || check_json("arguments", &call.arguments).is_err()
        {
            return Err(ToolsetCallError::NotSent(
                "cancelled or invalid tool call".into(),
            ));
        }
        let request = call_credential(cx, &call.tool);
        let token = until_stopped(cx, self.token(&request))
            .await
            .map_err(|error| redacted(&error))?;
        if token
            .as_deref()
            .is_some_and(|value| value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(ToolsetCallError::NotSent("invalid MCP credential".into()));
        }
        let transport = pool::Transport::take(self, token.as_deref(), &call.tool, cx)?;
        let conn = until_stopped(
            cx,
            self.start_client(&transport.http, token.as_deref(), self.timeout, false),
        )
        .await
        .map_err(|error| redacted(&error))?;
        let pages = until_stopped(cx, self.read_pages(&conn, None))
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
        let allowed = match self.gate(&tool, &call.arguments, cx) {
            PermissionDecision::Open => true,
            PermissionDecision::Approval(_) => cx.approved_by().is_some_and(|approver| {
                self.account_owner().or_else(|| cx.requested_by()) == Some(approver)
            }),
            PermissionDecision::Input(_) | PermissionDecision::Deny(_) => false,
        };
        if !allowed || !check(cx, self.timeout, before_call).await {
            return Err(ToolsetCallError::NotSent("tool call not authorized".into()));
        }
        let Value::Object(arguments) = call.arguments else {
            unreachable!()
        };
        let answer = self
            .send(&conn, call_request(&call.tool, Some(arguments)), Some(cx))
            .await
            .map_err(|error| redacted(&error))?;
        let result = raw_result(answer)?;
        if result.get("isError").is_none_or(|error| error == false) {
            transport.release();
        }
        Ok(result)
    }
}

async fn check(
    cx: &ToolContext,
    timeout: Duration,
    before_call: impl Future<Output = bool>,
) -> bool {
    tokio::select! {
        biased;
        () = cx.cancelled() => false,
        result = tokio::time::timeout(timeout, before_call) => result.unwrap_or(false),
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
        Failure::NotSent(_) | Failure::NoAnswer(_) => {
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
