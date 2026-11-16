//! F1's one rewrite of a finish, shared by both stores.

use stonetread_core::{RunFinish, RunStatus, ToolCallId};

/// F1: an `Interrupted` finish of a run whose stop has been asked for (`cancel_requested_at`
/// as read in the finishing transaction) is written as `Cancelled`: its questions are not
/// stored, no error and no summary are written, and the calls those questions named are
/// returned, for the store to cancel those that wait (`pending` or `unknown`). Any other
/// finish is left as given, and nothing is returned.
pub(crate) fn stopped(finish: &mut RunFinish, stop_asked: bool) -> Vec<ToolCallId> {
    if finish.status != RunStatus::Interrupted || !stop_asked {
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
