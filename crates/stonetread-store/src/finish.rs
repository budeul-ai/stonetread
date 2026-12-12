//! F1's one rewrite of a finish, shared by both stores.

use stonetread_core::{RunFinish, RunRecord, RunStatus, ToolCallId};

/// F1: a stop wins over a finish that would leave an interrupt. A dispatch can
/// also wait on a successful client-only step. Once cancelled it cannot accept
/// the result, so close those calls instead of leaving this agent blocked.
pub(crate) fn stopped(finish: &mut RunFinish, run: &RunRecord) -> Vec<ToolCallId> {
    let dispatch_wait = run.request.dispatch_id.is_some()
        && finish.status == RunStatus::Succeeded
        && !finish.questions.is_empty();
    if run.cancel_requested_at.is_none()
        || (finish.status != RunStatus::Interrupted && !dispatch_wait)
    {
        return Vec::new();
    }
    finish.status = RunStatus::Cancelled;
    finish.error = None;
    finish.summary = None;
    let mut calls = Vec::new();
    for question in finish.questions.drain(..) {
        if let Some(call) = question.tool_call_id
            && !calls.contains(&call)
        {
            calls.push(call);
        }
    }
    calls
}
