//! Before resuming an approved call or retrying a call with an unknown result, confirm that
//! its tool is still attached, its input schema and account still match, and no gate refuses.

use stonetread_core::{
    AllowedBy, ErrorCode, RunRecord, RunsOn, ToolCallStatus, split_toolset_tool,
};

use crate::assemble::{CallKind, owns_tool};
use crate::gates::Decision;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{
    TOOL_CHANGED, TOOL_GONE, TOOLSET_ACCOUNT_CHANGED, TOOLSET_TOOL_CHANGED_SINCE_APPROVAL,
    TOOLSET_UNAVAILABLE, gate_refused, toolset_error, unknown_not_again,
};
use crate::tools::{Exec, gate_call, grant_scope};

/// What the re-check found.
pub(crate) enum Recheck {
    Pass,
    /// The grant no longer satisfies this call's current gate.
    GrantGone,
    /// A gate asks now: a call a person approved, or a retry of a call a grant allowed, passes;
    /// a retry of a call a gate opened is not run again.
    Asks,
    /// Refused as, for a call that never started: the status, the result the model reads, the
    /// call's `error`. For a call that already started, `why` and `code` say it instead
    /// ([`Refusal::of_started`]).
    Refuse(Refusal),
}

/// A refusal of the re-check.
pub(crate) struct Refusal {
    pub(crate) status: ToolCallStatus,
    pub(crate) content: String,
    pub(crate) error: String,
    /// Why it is not run again, as 6.1 `unknown_not_again` says it.
    why: String,
    /// The refusal's code, the `error` of a call that already started.
    code: Option<ErrorCode>,
}

impl Refusal {
    /// The refusal of a call that already started (`started_at` set): its earlier attempt ran or
    /// was sent, so it stays `unknown`, its `error` is the code, and the model reads that it was
    /// not run again and why ("sent" for a toolset's call).
    pub(crate) fn of_started(&self, sent: bool) -> (String, Option<String>) {
        (
            unknown_not_again(sent, &self.why),
            self.code.map(|code| code.as_str().to_owned()),
        )
    }
}

/// A refusal of the re-check: as the model reads it for a call that never started (`content`),
/// and why it is not run again for one that did (`why`, `code`).
pub(crate) fn refuse(
    status: ToolCallStatus,
    content: String,
    why: impl Into<String>,
    code: Option<ErrorCode>,
) -> Recheck {
    Recheck::Refuse(Refusal {
        status,
        error: content.clone(),
        content,
        why: why.into(),
        code,
    })
}

pub(crate) fn blocked_toolset_message(code: ErrorCode) -> String {
    let reason = if code == ErrorCode::ToolsetAccountChanged {
        "the original toolset account or owner changed during takeover"
    } else {
        "the original toolset or its policy changed during takeover"
    };
    toolset_error(code, reason)
}

fn toolset_changed() -> Recheck {
    refuse(
        ToolCallStatus::Denied,
        toolset_error(
            ErrorCode::ToolsetToolChanged,
            TOOLSET_TOOL_CHANGED_SINCE_APPROVAL,
        ),
        NOT_AS_IT_WAS,
        Some(ErrorCode::ToolsetToolChanged),
    )
}

/// Explains which check refused the call.
const NOT_AS_IT_WAS: &str = "the tool server no longer offers this tool as it was";

fn rule_refuses(reason: &str) -> String {
    format!("a rule refuses it now: {reason}")
}

fn scope_changed(live: &Live, exec: &Exec, asking: Option<&RunRecord>) -> bool {
    let owns = |skill: &stonetread_core::SkillSnapshot| {
        owns_tool(skill, &exec.name, exec.toolset.as_deref())
    };
    let original = asking.and_then(|run| run.agent_snapshot.as_ref());
    let was_scoped = original.is_some_and(|snapshot| snapshot.skills.iter().any(owns));
    let scoped_now = live.snapshot.skills.iter().any(owns);
    if !was_scoped || !scoped_now {
        return was_scoped != scoped_now;
    }
    let Some(asking) = asking else { return true };
    if asking.run_id == live.owned.record.run_id {
        // The run's pinned table already resolved the call at its original sequence.
        return false;
    }
    // A different active owner cannot substitute for an original, inherited binding.
    !live.snapshot.skills.iter().any(|skill| {
        skill.inherited_from.as_ref() == Some(&asking.run_id)
            && skill.active_from.is_some_and(|seq| seq <= exec.message_seq)
            && live.table.has_binding(&exec.name, &skill.name)
            && original.is_some_and(|snapshot| {
                snapshot
                    .skills
                    .iter()
                    .any(|prior| prior.name == skill.name && owns(prior))
            })
    })
}

/// Collaboration commands are generated from the pinned background binding or
/// private team policy in `assemble`. They are not application tools in snapshot.tools.
/// Their receipts are scoped to the original run and call, so a later turn (even on
/// the same instance) must never retry an older command under its own identity.
fn same_command(live: &Live, exec: &Exec, asking: &RunRecord) -> bool {
    let current = &live.owned.record;
    let Some(original) = asking.agent_snapshot.as_ref() else {
        return false;
    };
    if asking.scope != current.scope
        || asking.run_id != current.run_id
        || asking.agent != current.agent
        || asking.requested_by.is_none()
        || asking.requested_by != current.requested_by
        || asking.requested_by != exec.requested_by
        || asking.request.team != current.request.team
        || asking.request.dispatch_id.is_some()
        || asking.request.subagent_parent.is_some()
        || original.background_agent != live.snapshot.background_agent
        || original
            .tools
            .iter()
            .chain(&original.client_tools)
            .any(|spec| spec.name == exec.name)
        || exec.runs_on != RunsOn::Server
        || exec.allowed_by != AllowedBy::Gate
        || exec.account.is_some()
        || exec.owner.is_some()
        || exec.target.is_some()
    {
        return false;
    }
    match (&asking.request.team, &original.background_agent) {
        (None, Some(_)) => asking.scope.conversation_id().is_some(),
        (Some(link), None) => asking
            .scope
            .standalone_root()
            .is_some_and(|root| root.as_str() == link.instance),
        _ => false,
    }
}

/// The re-check of `exec` before a start that is not its first (an approved call carried on, a
/// retry of a call whose result is unknown): `exec` carries the call's stored
/// name, kind and account, and `made_by` is the snapshot of the run that made the call
/// (question 7).
pub(crate) async fn recheck(
    live: &Live,
    exec: &mut Exec,
    asking: Option<&RunRecord>,
) -> Result<Recheck, Exit> {
    let made_by = asking.and_then(|run| run.agent_snapshot.as_ref());
    let changed_scope = scope_changed(live, exec, asking);
    if exec.runs_on == RunsOn::Toolset {
        if let Some(code) = live.table.blocked_toolset(&exec.name) {
            return Ok(refuse(
                ToolCallStatus::Denied,
                blocked_toolset_message(code),
                if code == ErrorCode::ToolsetAccountChanged {
                    "the account changed since then"
                } else {
                    "the toolset policy changed during takeover"
                },
                Some(code),
            ));
        }
        let Some((toolset, tool)) = split_toolset_tool(&exec.name) else {
            return Ok(toolset_changed());
        };
        // 1. Still attached.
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
                "the tool server could not be reached",
                Some(ErrorCode::ToolsetUnavailable),
            ));
        }
        let Some(listed) = listing.tools.iter().find(|listed| listed.name() == tool) else {
            return Ok(toolset_changed());
        };
        if changed_scope || !matches!(exec.kind, CallKind::Toolset { .. }) {
            return Ok(toolset_changed());
        }
        // 2. The original schema, effect and observation policy must still match.
        let original =
            made_by.and_then(|snapshot| snapshot.toolsets.iter().find(|t| t.name == toolset));
        let asked = original
            .and_then(|asked| asked.tools.iter().find(|t| t.name() == tool))
            .map(|t| (t.input_schema(), t.declared_effect()));
        if asked != Some((listed.input_schema(), listed.declared_effect()))
            || original.is_some_and(|s| s.observes_unknown(tool)) != listing.observes_unknown(tool)
        {
            return Ok(toolset_changed());
        }
        // An account label the store cannot hold cannot be judged.
        if current
            .account()
            .is_some_and(|label| stonetread_core::limits::check_toolset_account(label).is_err())
        {
            return Ok(refuse(
                ToolCallStatus::Denied,
                gate_refused(crate::sentences::PERMISSION_NOT_CHECKED),
                rule_refuses(crate::sentences::PERMISSION_NOT_CHECKED),
                None,
            ));
        }
        // 3. The same account label and owner. Author equality compares only IDs.
        let owner = current.account_owner();
        if exec.account.as_deref() != current.account()
            || exec.owner.as_ref() != owner
            || exec.target.as_ref() != current.target()
            || original.is_none_or(|s| {
                s.account != exec.account
                    || s.owner_id.as_deref() != exec.owner.as_ref().map(stonetread_core::Author::id)
                    || s.target != exec.target
            })
        {
            return Ok(refuse(
                ToolCallStatus::Denied,
                toolset_error(ErrorCode::ToolsetAccountChanged, TOOLSET_ACCOUNT_CHANGED),
                "the account changed since then",
                Some(ErrorCode::ToolsetAccountChanged),
            ));
        }
        exec.owner = owner.cloned();
    } else if let Some(denied) = local_refusal(live, exec, asking, changed_scope) {
        return Ok(denied);
    }
    recheck_gate(live, exec).await
}

/// The schema of the shared built-in says nothing about the skill named in its arguments.
fn same_skill_read(live: &Live, exec: &Exec, asking: Option<&RunRecord>) -> bool {
    let Some(asking) = asking else { return false };
    let Some(original) = asking.agent_snapshot.as_ref() else {
        return false;
    };
    let Ok(target) = crate::skills::resolve(live, exec) else {
        return false;
    };
    let now = target.pinned;
    let Some(prior) = original.skills.iter().find(|s| s.name == now.name) else {
        return false;
    };
    if !prior.guarded() && !now.guarded() {
        return true;
    }
    crate::assemble::same_exposure(now, &live.snapshot, prior, original)
        && (now.fingerprint == prior.fingerprint
            || (prior.lazy
                && prior.fingerprint.is_none()
                && (now.inherited_from.as_ref() == Some(&asking.run_id)
                    || asking.run_id == live.owned.record.run_id)))
}

/// Check the local declaration and account binding before consulting the gate.
fn local_refusal(
    live: &Live,
    exec: &Exec,
    asking: Option<&RunRecord>,
    changed_scope: bool,
) -> Option<Recheck> {
    if let CallKind::Team(spec) = &exec.kind {
        if changed_scope
            || !asking.is_some_and(|run| same_command(live, exec, run))
            || stonetread_core::limits::check_schema_value(&spec.parameters, &exec.args).is_err()
        {
            return Some(refuse(
                ToolCallStatus::Denied,
                TOOL_CHANGED.to_owned(),
                "the collaboration command changed since then",
                None,
            ));
        }
        return None;
    }
    let made_by = asking.and_then(|run| run.agent_snapshot.as_ref());
    if matches!(exec.kind, CallKind::ReadSkill | CallKind::ReadSkillFile)
        && !same_skill_read(live, exec, asking)
    {
        return Some(refuse(
            ToolCallStatus::Denied,
            TOOL_CHANGED.to_owned(),
            "the skill changed since then",
            None,
        ));
    }
    let current = match &exec.kind {
        CallKind::Server(tool) => Some(tool.input_schema()),
        CallKind::ReadSkill | CallKind::ReadSkillFile | CallKind::AskUser { .. } => live
            .snapshot
            .tools
            .iter()
            .find(|spec| spec.name == exec.name)
            .map(|spec| &spec.parameters),
        _ => None,
    };
    let Some(current) = current else {
        return Some(refuse(
            ToolCallStatus::Denied,
            TOOL_GONE.to_owned(),
            "the tool is no longer available",
            None,
        ));
    };
    let asked =
        made_by.and_then(|snapshot| snapshot.tools.iter().find(|spec| spec.name == exec.name));
    // Compare both the stored row and the original snapshot. A missing
    // binding on either side is meaningful when upgrading an existing run.
    let matches = |snapshot: &stonetread_core::AgentSnapshot| {
        snapshot.matches_destination(
            &exec.name,
            exec.runs_on,
            exec.account.as_deref(),
            exec.owner.as_ref(),
            exec.target.as_ref(),
        )
    };
    let member = made_by.and_then(|snapshot| snapshot.tool_members.get(&exec.name));
    if changed_scope || exec.runs_on != RunsOn::Server || asked.is_none_or(|spec| {
        &spec.parameters != current
            || matches!(&exec.kind, CallKind::Server(tool) if !tool.matches_snapshot_effect(spec))
    }) || !made_by.is_some_and(matches) || !matches(&live.snapshot)
        || member != live.snapshot.tool_members.get(&exec.name)
    {
        return Some(refuse(
            ToolCallStatus::Denied,
            TOOL_CHANGED.to_owned(),
            "the tool changed since then",
            None,
        ));
    }
    None
}

/// Re-evaluates both policies and their grant or the person's saved authorization.
pub(crate) async fn recheck_gate(live: &Live, exec: &mut Exec) -> Result<Recheck, Exit> {
    // On takeover the gate needs the grant's approver before it can re-evaluate the
    // policy. Recovering that identity alone never authorizes a retry.
    if exec.allowed_by == AllowedBy::Grant && exec.approved_by.is_none() {
        let Some(id) = exec.grant_id else {
            return Ok(Recheck::GrantGone);
        };
        // Recovery only obtains an identity here. The fresh gate below
        // determines whether this particular grant may use the parent scope.
        let scope = grant_scope(live, true);
        let Some(by) = read(|| live.store().grant_approver(&scope, live.key(), id)).await? else {
            return Ok(Recheck::GrantGone);
        };
        exec.approved_by = Some(by);
    }
    // 4. No gate refuses now; a gate that asks raises no second question.
    // The gates cannot hold a stop here either.
    let decision = gate_call(live, exec, exec.approved_by.clone()).await?;
    exec.resource_approval = decision.resource_approval();
    let outcome = match &decision {
        Decision::Open => Recheck::Pass,
        Decision::Ask { .. } => Recheck::Asks,
        Decision::Deny(reason) => {
            return Ok(Recheck::Refuse(Refusal {
                status: ToolCallStatus::Denied,
                content: gate_refused(reason),
                why: rule_refuses(reason),
                error: reason.clone(),
                code: None,
            }));
        }
    };
    // Renewing a grant can replace its approver without changing its ID. The gate
    // must have checked the same person who gave the live approval.
    if exec.allowed_by == AllowedBy::Grant {
        let Decision::Ask { input, ask, joint } = &decision else {
            return Ok(Recheck::GrantGone);
        };
        let grant = exec.matching_grant(live, *input, ask, *joint).await?;
        if grant.is_none_or(|grant| {
            Some(grant.id) != exec.grant_id || Some(&grant.granted_by) != exec.approved_by.as_ref()
        }) {
            return Ok(Recheck::GrantGone);
        }
    }
    Ok(if exec.reauthorize(live, &decision) {
        outcome
    } else {
        let reason = "the tool's checked arguments or approval terms changed";
        refuse(ToolCallStatus::Denied, gate_refused(reason), reason, None)
    })
}
