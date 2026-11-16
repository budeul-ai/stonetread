//! The four checks before every start of a call that is not its first (brief 2.6 "The
//! re-check"; runtime.md "실행 직전에 다시 본다"; permissions.md Q3; review L1, 7A.90): an approved
//! call carried on, and every retry of a call whose result is unknown. In the order of 7A.32:
//! still attached, the same input schema, the same account, no gate refuses now.

use stonetread_core::{AgentSnapshot, ErrorCode, RunsOn, ToolCallStatus, split_toolset_tool};

use crate::assemble::CallKind;
use crate::gates::Decision;
use crate::run_loop::{Exit, Live};
use crate::sentences::{
    TOOL_CHANGED, TOOL_GONE, TOOLSET_ACCOUNT_CHANGED, TOOLSET_TOOL_CHANGED_SINCE_APPROVAL,
    TOOLSET_UNAVAILABLE, gate_refused, toolset_error,
};
use crate::tools::{Exec, gate_call};

/// What the re-check found.
pub(crate) enum Recheck {
    Pass,
    /// A gate asks now: a call a person approved, or a retry of a call a grant allowed, passes;
    /// a retry of a call a gate opened is not run again (7A.90).
    Asks,
    /// Refused as: the status, the result the model reads, the call's `error` (7A.39).
    Refuse {
        status: ToolCallStatus,
        content: String,
        error: String,
    },
}

fn refuse(status: ToolCallStatus, content: String) -> Recheck {
    Recheck::Refuse {
        status,
        error: content.clone(),
        content,
    }
}

fn toolset_changed() -> Recheck {
    refuse(
        ToolCallStatus::Denied,
        toolset_error(
            ErrorCode::ToolsetToolChanged,
            TOOLSET_TOOL_CHANGED_SINCE_APPROVAL,
        ),
    )
}

/// The re-check of `exec` before a start that is not its first (an approved call carried on, a
/// retry of a call whose result is unknown; review L1, 7A.90): `exec` carries the call's stored
/// name, kind and account, and `made_by` is the snapshot of the run that made the call
/// (question 7, 7A.93).
pub(crate) async fn recheck(
    live: &Live,
    exec: &Exec,
    made_by: Option<&AgentSnapshot>,
) -> Result<Recheck, Exit> {
    if exec.runs_on == RunsOn::Toolset {
        let Some((toolset, tool)) = split_toolset_tool(&exec.name) else {
            return Ok(toolset_changed());
        };
        // 1. Still attached (the lead's D7 ruling; 7A.33 for a toolset this run could not list).
        let Some(current) = live.table.toolset(toolset) else {
            return Ok(toolset_changed());
        };
        let Some(listing) = live.table.listing(toolset) else {
            return Ok(toolset_changed());
        };
        if listing.unavailable {
            return Ok(refuse(
                ToolCallStatus::Failed,
                toolset_error(ErrorCode::ToolsetUnavailable, TOOLSET_UNAVAILABLE),
            ));
        }
        let Some(listed) = listing.tools.iter().find(|listed| listed.name() == tool) else {
            return Ok(toolset_changed());
        };
        // 2. The same input schema as the asking run's.
        let asked = made_by
            .and_then(|snapshot| snapshot.toolsets.iter().find(|t| t.name == toolset))
            .and_then(|asked| asked.tools.iter().find(|t| t.name() == tool))
            .map(stonetread_core::ToolsetTool::input_schema);
        if asked != Some(listed.input_schema()) {
            return Ok(toolset_changed());
        }
        // An account label the store cannot hold cannot be judged (2.12, 7A.80).
        if current
            .account()
            .is_some_and(|label| stonetread_core::limits::check_account(label).is_err())
        {
            return Ok(refuse(
                ToolCallStatus::Denied,
                gate_refused(crate::sentences::PERMISSION_NOT_CHECKED),
            ));
        }
        // 3. The same account, byte for byte.
        if exec.account.as_deref() != current.account() {
            return Ok(refuse(
                ToolCallStatus::Denied,
                toolset_error(ErrorCode::ToolsetAccountChanged, TOOLSET_ACCOUNT_CHANGED),
            ));
        }
    } else {
        let CallKind::Server(tool) = &exec.kind else {
            return Ok(refuse(ToolCallStatus::Denied, TOOL_GONE.to_owned()));
        };
        let asked = made_by
            .and_then(|snapshot| snapshot.tools.iter().find(|spec| spec.name == exec.name))
            .map(|spec| &spec.parameters);
        if asked != Some(tool.input_schema()) {
            return Ok(refuse(ToolCallStatus::Denied, TOOL_CHANGED.to_owned()));
        }
    }
    // 4. No gate refuses now; a gate that asks raises no second question.
    // The gates cannot hold a stop here either (review F2, 7A.115).
    Ok(
        match gate_call(live, exec, exec.approved_by.clone()).await? {
            Decision::Deny(reason) => Recheck::Refuse {
                status: ToolCallStatus::Denied,
                content: gate_refused(&reason),
                error: reason,
            },
            Decision::Open => Recheck::Pass,
            Decision::Ask { .. } => Recheck::Asks,
        },
    )
}
