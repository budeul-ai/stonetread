//! Evaluate the tool and application gates and bind their decision to a single call.
//! A resumed approval or retry must match the terms checked before it was offered.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::FutureExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use stonetread_core::{
    AllowedBy, Ask, Author, GateError, Grant, GrantLookup, PermissionDecision, QuestionRecord,
    QuestionStatus, RunsOn, ToolCall, ToolCallId, ToolContext,
};

use super::{Exec, tool_context};
use crate::assemble::CallKind;
use crate::carrying::Waiting;
use crate::gates::{Decision, combine, grant_covers};
use crate::questions;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::PERMISSION_NOT_CHECKED;

/// Only older, non-adapter tools could ask without saving a fingerprint.
#[derive(Clone)]
pub(super) enum Authorization {
    Checked(String),
    Legacy(Box<QuestionRecord>),
}

impl Authorization {
    pub(super) fn from_waiting(waiting: &Waiting, answered: &QuestionRecord) -> Option<Self> {
        if let Some(saved) = &answered.body.authorization_fingerprint {
            return Some(Self::Checked(saved.clone()));
        }

        // An older retry prompt only asks whether to run again. Look up the original
        // approval or input. A grant may have no original question to compare.
        let original = waiting.asked.as_ref().filter(|q| {
            q.gates_call
                && q.blocking
                && q.status == QuestionStatus::Answered
                && q.tool_call_id.as_ref() == Some(&waiting.call.tool_call_id)
        })?;
        Some(match &original.body.authorization_fingerprint {
            Some(saved) => Self::Checked(saved.clone()),
            None => Self::Legacy(Box::new(original.clone())),
        })
    }

    pub(super) fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::Checked(digest) => Some(digest),
            Self::Legacy(_) => None,
        }
    }
}

/// Serializing `Some(&str)` keeps the previous Python digest byte-for-byte. A Rust tool
/// without an adapter uses null in that slot and still binds the full gate decision.
fn fingerprint(
    call: &ToolCallId,
    checked_arguments: Option<&str>,
    decision: &Decision,
) -> Option<String> {
    let terms = match decision {
        Decision::Open => (false, None),
        Decision::Ask { input, ask, .. } => (*input, Some(ask)),
        Decision::Deny(_) => return None,
    };
    let encoded = serde_json::to_vec(&(call.as_str(), checked_arguments, terms)).ok()?;
    Some(hex::encode(Sha256::digest(encoded)))
}

impl Exec {
    fn bind_resource(&self, mut decision: Decision) -> Decision {
        if let Decision::Ask {
            input: false, ask, ..
        } = &mut decision
            && let Some(offer) = &mut ask.remember
            && offer.is_resource()
        {
            let Some(bound) =
                offer.bind_tool(&self.name, self.toolset.as_deref(), self.owner.as_ref())
            else {
                return Decision::Deny(PERMISSION_NOT_CHECKED.to_owned());
            };
            *offer = bound;
        }
        decision
    }

    /// Only a gated call or an adapter with bound arguments needs a proof here.
    pub(super) async fn first_decision(&mut self, live: &Live) -> Result<Decision, Exit> {
        let decision = gate_call(live, self, None).await?;
        self.resource_approval = decision.resource_approval();
        let checked = self.preparation.fingerprint();
        if matches!(decision, Decision::Ask { .. })
            || (matches!(decision, Decision::Open) && checked.is_some())
        {
            let Some(digest) = fingerprint(&self.key, checked, &decision) else {
                return Ok(Decision::Deny(PERMISSION_NOT_CHECKED.to_owned()));
            };
            self.authorization = Some(Authorization::Checked(digest));
        }
        Ok(decision)
    }

    pub(crate) async fn matching_grant(
        &mut self,
        live: &Live,
        input: bool,
        ask: &Ask,
        joint: bool,
    ) -> Result<Option<Grant>, Exit> {
        let Some(offer) = ask.offer().filter(|_| !input) else {
            return Ok(None);
        };
        let resource = offer.is_resource();
        if resource && (live.approval.resource_thread.is_none() || self.requested_by.is_none()) {
            return Ok(None);
        }
        let lookup = GrantLookup {
            agent: live.key().clone(),
            agent_instance: live.owned.record.request.agent_instance.clone(),
            key: offer.key.clone(),
            account: self.account.clone(),
            account_owner: self.owner.clone(),
            target: self.target.clone(),
            requested_by: self.requested_by.clone(),
            scope: super::grant_scope(live, resource),
        };
        let grant = read(|| live.store().find_grant(&lookup)).await?;
        let matched = grant.filter(|grant| {
            if grant.agent_instance != lookup.agent_instance {
                return false;
            }
            if live.invocation().is_some()
                && (grant.requested_by != self.requested_by
                    || grant.any_requester
                    || Some(&grant.granted_by)
                        != self.owner.as_ref().or(self.requested_by.as_ref()))
            {
                return false;
            }
            // Ordinary lookups may fall back to anyone or every thread. A
            // resource offer must match the original person and scope exactly.
            if resource
                && (!grant.is_resource()
                    || grant.thread.as_ref() != Some(&lookup.scope)
                    || grant.agent != lookup.agent
                    || grant.key != lookup.key
                    || grant.requested_by != self.requested_by
                    || Some(&grant.granted_by)
                        != self.owner.as_ref().or(self.requested_by.as_ref()))
            {
                return false;
            }
            // The exact resource key includes the lifetime both gates offered.
            // A renewed row keeps its first creation time, so comparing that
            // time to a later expiry would reject a legitimate renewal.
            grant.target == self.target
                && grant.account_owner == self.owner
                && grant_covers(self.account.as_deref(), joint && !resource, offer, grant)
        });
        if let Some(row) = &matched {
            if let Some(binding) = &self.grant_binding {
                // A recheck can refuse this attempt, never substitute a new
                // authorization while keeping the same call or grant ID.
                if binding.lookup != lookup || binding.original != *row {
                    return Ok(None);
                }
            } else {
                self.grant_binding = Some(std::sync::Arc::new(crate::tool_host::GrantBinding {
                    lookup,
                    original: row.clone(),
                }));
            }
        }
        Ok(matched)
    }

    /// Keep the current proof for a possible retry question, even after takeover.
    pub(crate) fn reauthorize(&mut self, live: &Live, decision: &Decision) -> bool {
        if let Decision::Ask {
            input: true, ask, ..
        } = decision
        {
            let Some(value) = &self.input else {
                return false;
            };
            if let Some(schema) = &ask.response_schema
                && stonetread_core::limits::check_schema_value(schema, value).is_err()
            {
                return false;
            }
        }
        let checked = self.preparation.fingerprint();
        let Some(current) = fingerprint(&self.key, checked, decision) else {
            return false;
        };
        let authorized = match &self.authorization {
            Some(Authorization::Checked(saved)) => saved == &current,
            Some(Authorization::Legacy(saved)) => {
                checked.is_none() && self.matches_legacy(saved, decision, live.question_timeout())
            }
            // Gate and grant retries can be recovered without an in-memory fingerprint.
            // An approval always requires evidence from its answered question.
            None => self.allowed_by != AllowedBy::Approval,
        };
        if authorized {
            self.authorization = Some(Authorization::Checked(current));
        }
        authorized
    }

    /// Reconstruct the question the current gate would have shown, including its lifetime.
    fn matches_legacy(
        &self,
        saved: &QuestionRecord,
        decision: &Decision,
        timeout: Option<Duration>,
    ) -> bool {
        let Decision::Ask { input, ask, .. } = decision else {
            return false;
        };
        let now = questions::gate_question(
            &self.shown(),
            ask,
            *input,
            self.requested_by.as_ref(),
            timeout,
        );
        saved.kind == now.kind
            && saved.gates_call
            && saved.tool_call_id == now.tool_call_id
            && saved.body == now.body
            && saved.expires_at.map(|at| at - saved.created_at)
                == now
                    .expires_in
                    .and_then(|d| time::Duration::try_from(d).ok())
    }
}

/// A gate timing out is a refused tool call. Cancellation and lost ownership
/// still stop the surrounding run.
async fn await_gate(
    live: &Live,
    gate: impl std::future::Future<Output = Result<PermissionDecision, GateError>>,
) -> Result<Result<PermissionDecision, GateError>, Exit> {
    match crate::run_loop::hooked(&live.owned.signals, gate).await {
        Err(Exit::Failed(error))
            if error.code() == stonetread_core::ErrorCode::AgentSetupFailed =>
        {
            Ok(Err(GateError::new("the gate timed out")))
        }
        other => other,
    }
}

/// Only user-provided tool and toolset gates need the blocking worker boundary.
async fn check_tool_gate(
    live: &Live,
    exec: &Exec,
    cx: &ToolContext,
) -> Result<PermissionDecision, Exit> {
    let app_gate = live.parts.gate.is_some();
    let check = move |kind: &CallKind, args: &Value, ctx: &ToolContext| {
        std::panic::catch_unwind(AssertUnwindSafe(|| match kind {
            CallKind::Server(tool) if app_gate => tool.check_before_app_gate(args, ctx),
            CallKind::Server(tool) => tool.check_for_attempt(args, ctx),
            CallKind::Toolset {
                toolset,
                tool,
                stale,
            } => {
                let decision = match toolset.declared_policy() {
                    Some(policy) => policy.evaluate(toolset.name(), tool, args, *stale),
                    None => toolset.gate(tool, args, ctx),
                };
                if matches!(decision, PermissionDecision::Open) && toolset.requires_approval() {
                    PermissionDecision::approval(format!(
                        "Run {}__{}?",
                        toolset.name(),
                        tool.name()
                    ))
                } else {
                    decision
                }
            }
            _ => PermissionDecision::Open,
        }))
        .unwrap_or_else(|_| {
            tracing::warn!("tool permission check failed");
            PermissionDecision::deny(PERMISSION_NOT_CHECKED)
        })
    };
    let decision = if live.owned.signals.hook_timeout().is_some() {
        let kind = exec.kind.clone();
        let args = exec.args.clone();
        let ctx = cx.clone();
        // Blocking workers do not inherit task locals. The Python bridge looks
        // up the gate's owning runtime in the current run data.
        let data = live.parts.data.clone();
        let checking = tokio::task::spawn_blocking(move || {
            crate::run_loop::RUN_DATA.sync_scope(data, || check(&kind, &args, &ctx))
        });
        await_gate(live, async {
            checking
                .await
                .map_err(|_| GateError::new("the gate did not return"))
        })
        .await?
        .unwrap_or_else(|_| {
            tracing::warn!("tool permission check failed");
            PermissionDecision::deny(PERMISSION_NOT_CHECKED)
        })
    } else {
        check(&exec.kind, &exec.args, cx)
    };
    Ok(decision)
}

impl crate::skills::Target<'_> {
    /// An active lazy skill may have been loaded after the persisted snapshot.
    /// Bind its observed digest to any further question the runtime asks.
    fn bind_version(&self, live: &Live, exec: &Exec) -> bool {
        if !self.active || !self.pinned.lazy || !self.pinned.guarded() {
            return true;
        }
        let Some(digest) = self
            .pinned
            .fingerprint
            .clone()
            .or_else(|| live.shared().skill_versions.get(self.skill.name()).cloned())
        else {
            return false;
        };
        if let Some(bound) = exec.preparation.fingerprint() {
            return bound == digest;
        }
        exec.preparation.set((), digest)
    }
}

/// The call's own gate and the application's, combined. The application's
/// is not called when the own gate refuses.
pub(crate) async fn gate_call(
    live: &Live,
    exec: &Exec,
    approved_by: Option<Author>,
) -> Result<Decision, Exit> {
    // A custom Toolset must still match the authenticated listing.
    if exec.runs_on == RunsOn::Toolset
        && !live.snapshot.matches_destination(
            &exec.name,
            exec.runs_on,
            exec.account.as_deref(),
            exec.owner.as_ref(),
            exec.target.as_ref(),
        )
    {
        return Ok(Decision::Deny(PERMISSION_NOT_CHECKED.to_owned()));
    }
    let cx = tool_context(live, exec, approved_by, None);
    let target = if matches!(exec.kind, CallKind::ReadSkill) {
        match crate::skills::resolve(live, exec) {
            Ok(target) if target.bind_version(live, exec) => Some(target),
            Ok(_) => return Ok(Decision::Deny(PERMISSION_NOT_CHECKED.to_owned())),
            Err(reason) => return Ok(Decision::Deny(reason)),
        }
    } else {
        None
    };
    let may_ask =
        target.is_some() || matches!(exec.kind, CallKind::Server(_) | CallKind::Toolset { .. });
    let own = if let Some(target) = &target {
        if target.active {
            PermissionDecision::Open
        } else {
            target
                .skill
                .read_approval()
                .map_or(PermissionDecision::Open, PermissionDecision::Approval)
        }
    } else if may_ask {
        check_tool_gate(live, exec, &cx).await?
    } else {
        PermissionDecision::Open
    };
    if matches!(own, PermissionDecision::Deny(_)) {
        return Ok(combine(own, None, may_ask));
    }
    let app = match &live.parts.gate {
        None => None,
        Some(gate) => {
            let mut call =
                ToolCall::new(exec.key.clone(), exec.name.clone(), exec.arguments.as_str())
                    .runs_on(exec.runs_on);
            call.toolset.clone_from(&exec.toolset);
            call.account.clone_from(&exec.account);
            call.account_owner.clone_from(&exec.owner);
            call.target.clone_from(&exec.target);
            // The application's gate cannot hold a stop.
            Some(
                await_gate(live, async {
                    AssertUnwindSafe(async { gate(call, cx.clone()).await })
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| Err(GateError::new("the gate panicked")))
                })
                .await?,
            )
        }
    };
    let mut own = own;
    let mut app = app;
    // The tool already described the defaults if it requested approval itself.
    if !matches!(own, PermissionDecision::Approval(_))
        && let (CallKind::Server(tool), Some(Ok(PermissionDecision::Approval(ask)))) =
            (&exec.kind, &mut app)
    {
        tool.show_defaults(&exec.args, &mut ask.message);
    }
    if own.asks()
        && app
            .as_ref()
            .is_some_and(|decision| matches!(decision, Ok(gate) if gate.asks()))
    {
        // An unspecified expiry means the runtime default for that individual gate.
        for gate in
            std::iter::once(&mut own).chain(app.as_mut().and_then(|value| value.as_mut().ok()))
        {
            if let PermissionDecision::Input(ask) | PermissionDecision::Approval(ask) = gate {
                ask.expires_in = ask.expires_in.or(live.question_timeout());
            }
        }
    }
    if app.as_ref().is_some_and(Result::is_err) {
        tracing::warn!("runtime permission check failed");
    }
    let decision = exec.bind_resource(combine(own, app, may_ask));
    if let (Some(target), Decision::Ask { input, .. }) = (target, &decision) {
        if *input {
            return Ok(Decision::Deny(crate::sentences::CANNOT_ASK.to_owned()));
        }
        if target.pinned.lazy && target.pinned.revision.is_none() {
            return Ok(Decision::Deny(
                "A lazy skill needs an immutable revision for approval.".into(),
            ));
        }
    }
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonetread_core::RememberOffer;

    #[test]
    fn adapter_digest_remains_compatible_with_stored_python_questions() {
        let ask = Ask::new("Deliver?").remember(RememberOffer::new("mail"));
        let decision = Decision::Ask {
            input: false,
            ask,
            joint: false,
        };
        let call = ToolCallId::from("c1");
        // SHA-256 of the original tuple [call, bound arguments, [input, ask]].
        assert_eq!(
            fingerprint(&call, Some("bound-args"), &decision).as_deref(),
            Some("1c0151d794f6b6ab286ff871a6c9ded0540e1cbd497368b8c3ce06ce57ed9d35")
        );
        assert_ne!(
            fingerprint(&call, None, &decision),
            fingerprint(&call, Some("bound-args"), &decision)
        );
    }
}
