//! F1's one rewrite of a finish, shared by both stores.

use stonetread_core::{RunFinish, RunRecord, RunStatus, ToolCallId};

/// F1: a stop wins over a finish that would leave an interrupt. A dispatch can
/// also wait on a successful client-only step. Once cancelled it cannot accept
/// the result, so close those calls instead of leaving this agent blocked.
pub(crate) fn stopped(
    finish: &mut RunFinish,
    run: &RunRecord,
    parent_closed: bool,
) -> Vec<ToolCallId> {
    let stopped = run.cancel_requested_at.is_some() || parent_closed;
    // An interrupted child still owes a result. Ordinary observers see the
    // interrupt, but only the terminal continuation delivers to the parent.
    // A concurrent stop below rewrites it to Cancelled and must keep delivery.
    if finish.status == RunStatus::Interrupted && !stopped {
        finish
            .observers
            .retain(|name| name != stonetread_core::store::SUBAGENT_OBSERVER);
    }
    let dispatch_wait = run.request.dispatch_id.is_some()
        && finish.status == RunStatus::Succeeded
        && !finish.questions.is_empty();
    if !stopped || (finish.status != RunStatus::Interrupted && !dispatch_wait) {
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
