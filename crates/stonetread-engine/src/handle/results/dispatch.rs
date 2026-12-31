//! A dispatch can exist without a committed tool response.

use super::{lookup, matches_call, matches_outcome, message, metadata, task_journal};
use crate::TaskToolOutcome;
use crate::body::StoreReads;
use std::fmt;
use stonetread_core::{
    AllowedBy, Author, Error, QuestionId, QuestionKind, QuestionQuery, Result, Role, RunRef,
    RunsOn, TeamLink, ToolAdmission, ToolCallStatus, ToolConnection, ToolTarget,
};

/// The original input and most recent admission of one started server call.
/// Private host data. Never forward this view to a model or a client.
#[non_exhaustive]
pub struct ToolDispatch {
    pub arguments: String,
    pub connection: Option<ToolConnection>,
    pub target: Option<ToolTarget>,
    pub admission: ToolAdmission,
    /// The original explicit approval, when verified. An input answer,
    /// grant, retry decision or current connection owner is not that approval.
    pub approved_by: Option<Author>,
}

impl fmt::Debug for ToolDispatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolDispatch").finish_non_exhaustive()
    }
}

fn unknown() -> Error {
    Error::invalid_argument("unknown task tool call")
}

pub(crate) async fn task_dispatch(
    store: &StoreReads,
    link: &TeamLink,
    by: &Author,
    outcome: &TaskToolOutcome,
) -> Result<Option<ToolDispatch>> {
    let run = RunRef::standalone_child(&link.instance, &outcome.run_id);
    let origin = crate::visibility::find_run(store, &run)
        .await?
        .ok_or_else(unknown)?;
    if origin.requested_by.as_ref() != Some(by)
        || origin.request.team.as_ref() != Some(link)
        || task_journal(store, link, &run, by).await?.is_none()
    {
        return Err(unknown());
    }
    let call = lookup(store, &run, &outcome.tool_call_id)
        .await?
        .ok_or_else(unknown)?;
    let snapshot = origin.agent_snapshot.as_ref().ok_or_else(unknown)?;
    if snapshot.key != origin.agent
        || !matches_outcome(&metadata(store, &origin, &call).await?, outcome)
        || call.runs_on == RunsOn::Client
        || call.account_owner.as_ref().is_some_and(|owner| owner != by)
        || !call.matches_destination(snapshot)
        || message(store, &run.scope, call.message_seq, Role::Assistant)
            .await?
            .is_none_or(|m| !matches_call(&m, &call))
    {
        return Err(unknown());
    }
    let Some(start) = call.started_at else {
        if call.retries != 0
            || matches!(
                call.status,
                ToolCallStatus::Running | ToolCallStatus::Succeeded | ToolCallStatus::Unknown
            )
        {
            return Err(unknown());
        }
        return Ok(None);
    };
    let allowed = call.allowed_by.ok_or_else(unknown)?;
    if (allowed == AllowedBy::Grant) != call.grant_id.is_some() {
        return Err(unknown());
    }
    let approved_by = if allowed == AllowedBy::Approval {
        let q = QuestionQuery::new(&call.scope)
            .run(&call.run_id)
            .ids([QuestionId::for_call(&call.tool_call_id)])
            .tool_call(&call.tool_call_id)
            .kind(QuestionKind::Approval);
        let rows = store.questions(&q).await?;
        match rows.as_slice() {
            [] => None,
            [row]
                if row.body.origin == outcome.origin
                    && row.body.toolset == outcome.toolset
                    && row.answered_at.is_some_and(|at| at <= start)
                    && row.approves_call(&origin, &call) =>
            {
                row.answered_by.clone()
            }
            _ => return Err(unknown()),
        }
    } else {
        None
    };
    Ok(Some(ToolDispatch {
        connection: call.connection(),
        arguments: call.arguments,
        target: call.target,
        admission: ToolAdmission::new(allowed, call.grant_id, call.retries),
        approved_by,
    }))
}
