//! Authorization bound to each attempt, independently of any transport cache.
//! Authorization is still the engine's. No connection or token is saved here.
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use rmcp::model::CallToolResult;
use serde_json::Value;
use sha2::{Digest, Sha256};
use stonetread_core::{
    Author, Error, PermissionDecision, Result, RunStart, ToolContext, Toolset, ToolsetCall,
    ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool, limits,
};

use super::{McpCheckPhase, McpToolset, ProtocolRevision};
use crate::render::render;

const REFUSED: &str = "MCP operation is not authorized for this account";

// Private to one gate evaluation and the attempt the engine starts from it.
// ToolPreparation stores the digest for comparison on approval and recovery.
struct Checked {
    tool: ToolsetTool,
    sent: AtomicBool,
}

pub(super) fn digest(value: &impl serde::Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Error::invalid_argument("invalid MCP authorization terms"))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn denied() -> ToolsetCallError {
    ToolsetCallError::NotSent(REFUSED.into())
}

impl McpToolset {
    pub(super) fn private_transport(&self) -> bool {
        self.isolated_http_session || self.without_bearer
    }

    pub(super) fn check_run_binding(&self) -> Result<()> {
        if self.account_owner.is_none()
            || self.account_key.account.is_none()
            || self.credentials.is_none()
            || self.gate.is_none()
            || self.chosen.as_deref().is_none_or(|names| {
                names.is_empty()
                    || names.iter().any(|name| {
                        name.is_empty()
                            || limits::check_tool_name(&format!("{}__{name}", self.name)).is_err()
                    })
            })
        {
            return Err(Error::invalid_argument(
                "an isolated or bearer-free MCP agent toolset needs a bound account, explicit tools and a gate",
            ));
        }
        Ok(())
    }

    pub(super) fn owner_context(&self, cx: &ToolContext) -> bool {
        !cx.is_cancelled()
            && self.account_owner.is_some()
            && cx.requested_by() == self.account_owner.as_ref()
            && cx
                .approved_by()
                .is_none_or(|by| Some(by) == self.account_owner.as_ref())
            && cx.scope().validate().is_ok()
            && cx.run_id().validate().is_ok()
            && cx.agent().validate().is_ok()
            && cx.tool_call_id().validate().is_ok()
    }

    pub(super) async fn private_listing(
        &self,
        start: &RunStart,
    ) -> std::result::Result<ToolsetListing, ToolsetCallError> {
        self.check_run_binding().map_err(|_| denied())?;
        let caller = start.requested_by().ok_or_else(denied)?;
        if Some(caller) != self.account_owner.as_ref()
            || start.scope().validate().is_err()
            || start.run_id().validate().is_err()
        {
            return Err(denied());
        }
        // A listing has an independent lifetime. It is closed before the model
        // sees the tools, even if a human never answers the approval question.
        let catalog = Box::pin(self.owner_catalog(start.agent(), caller, true)).await?;
        Ok(ToolsetListing::new(catalog.tools).revision(catalog.revision))
    }

    pub(super) fn binding_fingerprint(&self, policy: &str) -> Result<String> {
        let binding = &self.account_key;
        digest(&(
            "mcp.owner.v1",
            policy,
            &self.name,
            &binding.account,
            &binding.target,
            self.account_owner.as_ref().map(Author::id),
            &binding.url,
            &binding.headers,
            &binding.client_info,
            binding.transport.ca_pem.as_deref(),
            binding.transport.revision.version().to_string(),
            binding.transport.revision == ProtocolRevision::Auto,
            self.without_bearer,
            self.isolated_http_session,
        ))
    }

    fn terms(
        &self,
        tool: &ToolsetTool,
        args: &Value,
        cx: &ToolContext,
        decision: &PermissionDecision,
    ) -> Result<String> {
        digest(&(
            self.policy_fingerprint()?,
            cx.scope(),
            cx.agent(),
            cx.tool_call_id(),
            cx.requested_by().map(Author::id),
            tool,
            tool.declared_effect(),
            args,
            decision,
        ))
    }

    pub(super) fn binds_gate(&self) -> bool {
        self.private_transport()
            || (self.gate.is_some() && (self.account().is_some() || self.recheck.is_some()))
    }

    pub(super) fn checked_gate(
        &self,
        tool: &ToolsetTool,
        args: &Value,
        cx: &ToolContext,
    ) -> PermissionDecision {
        if (self.private_transport()
            && (self.check_run_binding().is_err() || !self.owner_context(cx)))
            || !self.selected(tool.name())
            || !args.is_object()
        {
            return PermissionDecision::deny(REFUSED);
        }
        let decision = self.configured_gate(tool, args, cx);
        if let PermissionDecision::Deny(_) = &decision {
            return decision;
        }
        if self.private_transport() && matches!(decision, PermissionDecision::Input(_)) {
            return PermissionDecision::deny(REFUSED);
        }
        let Ok(proof) = self.terms(tool, args, cx, &decision) else {
            return PermissionDecision::deny(REFUSED);
        };
        let checked = Checked {
            tool: tool.clone(),
            sent: AtomicBool::new(false),
        };
        if !cx.preparation().set(checked, proof) {
            return PermissionDecision::deny(REFUSED);
        }
        decision
    }

    pub(super) fn member(&self, tools: &[rmcp::model::Tool], name: &str) -> Option<ToolsetTool> {
        let mut matches = tools
            .iter()
            .enumerate()
            .filter(|(_, tool)| tool.name == name);
        let (index, tool) = matches.next()?;
        if (self.chosen.is_none() && index >= super::MAX_TOOLS) || matches.next().is_some() {
            return None;
        }
        Some(self.toolset_tool(tool))
    }

    pub(super) fn check_member(
        &self,
        tools: &[rmcp::model::Tool],
        name: &str,
        cx: &ToolContext,
    ) -> std::result::Result<(), super::Failure> {
        let changed = || super::Failure::ToolGone("MCP tool changed or is not unique".into());
        let current = self.member(tools, name).ok_or_else(changed)?;
        let preparation = cx.preparation();
        // Direct checked calls have only the adapter's gate. Engine calls
        // carry the selected member even when no adapter gate was needed.
        if let Some(expected) = preparation.member.as_deref() {
            if *expected != current.for_run() {
                return Err(changed());
            }
        } else if let Some(checked) = preparation.get::<Checked>()
            && checked.tool != current
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn still_matches(
        &self,
        tool: &ToolsetTool,
        args: &Value,
        cx: &ToolContext,
        decision: &PermissionDecision,
    ) -> bool {
        (!self.private_transport() || self.owner_context(cx))
            && !cx.is_cancelled()
            && self
                .terms(tool, args, cx, decision)
                .is_ok_and(|terms| cx.preparation().fingerprint() == Some(terms.as_str()))
    }

    // Application checks can access persistent state. Do not expose the
    // result itself to the callback, and bound each wait including cancellation.
    pub(super) async fn app_check(
        &self,
        phase: McpCheckPhase,
        call: &ToolsetCall,
        cx: &ToolContext,
    ) -> bool {
        let Some(check) = &self.recheck else {
            return !cx.is_cancelled();
        };
        let checking =
            AssertUnwindSafe(async { check(phase, call.clone(), cx.clone()).await }).catch_unwind();
        tokio::select! {
            biased;
            () = cx.cancelled() => false,
            checked = tokio::time::timeout(self.timeout, checking) => {
                matches!(checked, Ok(Ok(true))) && !cx.is_cancelled()
            }
        }
    }

    pub(super) async fn current(
        &self,
        phase: McpCheckPhase,
        call: &ToolsetCall,
        cx: &ToolContext,
    ) -> bool {
        if !self.app_check(phase, call, cx).await
            || (cx.approved_by().is_some() && !self.grant_current(cx).await)
        {
            return false;
        }
        if !self.binds_gate() {
            return !cx.is_cancelled();
        }
        let Some(checked) = cx.preparation().get::<Checked>() else {
            return false;
        };
        let tool = &checked.tool;
        tool.name() == call.tool
            && std::panic::catch_unwind(AssertUnwindSafe(|| {
                let decision = self.configured_gate(tool, &call.arguments, cx);
                let satisfied = match decision {
                    PermissionDecision::Open => true,
                    PermissionDecision::Approval(_) => cx.approved_by().is_some(),
                    PermissionDecision::Input(_) => cx.input().is_some(),
                    PermissionDecision::Deny(_) => false,
                };
                satisfied && self.still_matches(tool, &call.arguments, cx, &decision)
            }))
            .unwrap_or(false)
    }

    // Use the runtime's original grant. A slow or unavailable store cannot
    // keep an HTTP session alive beyond the configured check timeout.
    pub(super) async fn grant_current(&self, cx: &ToolContext) -> bool {
        tokio::time::timeout(self.timeout, cx.recheck_grant())
            .await
            .is_ok_and(|result| result.is_ok())
    }

    pub(super) async fn check_result(
        &self,
        call: &ToolsetCall,
        cx: &ToolContext,
    ) -> std::result::Result<(), ToolsetCallError> {
        // The service already saw the request. Withhold the result, retain
        // the original grant on the call and never offer to send it again.
        if !self.current(McpCheckPhase::BeforeResult, call, cx).await {
            cx.forbid_unknown_retry();
            return Err(ToolsetCallError::Unknown("MCP result withheld".into()));
        }
        Ok(())
    }

    pub(super) async fn render_result(
        &self,
        call: &ToolsetCall,
        cx: &ToolContext,
        result: &CallToolResult,
    ) -> std::result::Result<ToolsetOutput, ToolsetCallError> {
        let output = render(result, cx).await;
        if !output.model_files.is_empty() {
            // Account access can end while the host is writing an image.
            self.check_result(call, cx).await?;
        }
        Ok(output)
    }

    pub(super) async fn private_call(
        &self,
        call: ToolsetCall,
        cx: &ToolContext,
    ) -> std::result::Result<ToolsetOutput, ToolsetCallError> {
        let checked = cx.preparation().get::<Checked>().ok_or_else(denied)?;
        if !self.owner_context(cx)
            || checked.tool.name() != call.tool
            || checked.sent.swap(true, Ordering::Relaxed)
            || !self.grant_current(cx).await
        {
            return Err(denied());
        }
        let decision = self.configured_gate(&checked.tool, &call.arguments, cx);
        if !self.still_matches(&checked.tool, &call.arguments, cx, &decision)
            || (matches!(decision, PermissionDecision::Approval(_)) && cx.approved_by().is_none())
        {
            return Err(denied());
        }
        // The raw path validates the live schema and rechecks the gate after
        // tools/list, immediately before tools/call. Never share this transport.
        let value = Box::pin(self.dispatch_raw(
            call.clone(),
            super::raw::Dispatch::Run(cx),
            std::future::ready(true),
        ))
        .await?;
        self.check_result(&call, cx).await?;
        let result: CallToolResult = serde_json::from_value(value)
            .map_err(|_| ToolsetCallError::Unknown("MCP tool outcome unknown".into()))?;
        self.render_result(&call, cx, &result).await
    }
}
