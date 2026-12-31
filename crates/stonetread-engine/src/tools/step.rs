//! Prepare and gate a model step before starting any of its tools.

use serde_json::Value;
use stonetread_core::{AllowedBy, Ask, NewQuestion, SubagentSnapshot, ToolCallId, ToolCallStatus};

use super::{
    Batch, Exec, StepOutcome, StoredCall, ask_for_call, choices_of, outcome, parse_arguments,
    run_calls, update,
};
use crate::assemble::CallKind;
use crate::gates::Decision;
use crate::questions;
use crate::run_loop::{Exit, Live};
use crate::sentences::{
    gate_refused, invalid_arguments, no_such_tool, too_many_subagents, tool_error,
};
use crate::subagents::{self, Delegation};

/// New calls and calls still pending on takeover go through the same checks.
#[tracing::instrument(name = "stonetread.tool", skip_all, fields(count = calls.len()))]
pub(crate) async fn run_step(live: &mut Live, calls: Vec<StoredCall>) -> Result<StepOutcome, Exit> {
    let mut step = Step::default();
    let mut changes = Batch::default();
    for call in calls {
        let refusal = if live.tool_budget.admit(&call.key, &call.name) {
            live.table
                .blocked_toolset(&call.name)
                .map(crate::recheck::blocked_toolset_message)
        } else {
            Some(tool_error(
                "Tool call limit reached. Use the results already available.",
            ))
        };
        if let Some(message) = refusal {
            changes.result(
                live,
                &call.key,
                (ToolCallStatus::Pending, ToolCallStatus::Denied),
                message.clone(),
                Some(message),
                None,
            );
            continue;
        }
        let (mut exec, route) = match prepare(live, call) {
            Ok(prepared) => prepared,
            Err((key, content)) => {
                changes.fail(live, &key, content);
                continue;
            }
        };
        let decision = exec.first_decision(live).await?;
        step.record(live, &mut changes, exec, route, decision);
    }
    // Persist failures and account bindings before looking up remembered approvals.
    changes.write(live).await?;
    let refused = step.resolve_gates(live).await?;
    live.pending.questions.extend(step.waiting);
    live.pending.questions.extend(step.clients);
    refused.write(live).await?;
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    // Admit children first so they can work alongside the other tools.
    Box::pin(subagents::park(live, step.delegations)).await?;
    run_calls(live, step.ready).await?;
    super::approvals::set_deadlines(live).await?;
    Ok(outcome(live))
}

/// The destination if the gate opens. Validation and delegate lookup precede the app gate.
enum Route {
    Run,
    Client,
    Wait,
    Delegate(SubagentSnapshot, String),
}

fn prepare(live: &Live, call: StoredCall) -> Result<(Exec, Route), (ToolCallId, String)> {
    let args = match parse_arguments(&call.arguments) {
        Ok(args) => args,
        Err(error) => return Err((call.key, invalid_arguments(&error))),
    };
    let kind = live.table.kind_at(&call.name, call.message_seq);
    let exec = Exec::new(call, args, kind, live.owned.record.requested_by.clone());
    match validate(live, &exec) {
        Ok(route) => Ok((exec, route)),
        Err(content) => Err((exec.key, content)),
    }
}

fn validate(live: &Live, exec: &Exec) -> Result<Route, String> {
    let args = &exec.args;
    match &exec.kind {
        CallKind::Missing | CallKind::BlockedToolset { .. } => {
            return Err(no_such_tool(&exec.name));
        }
        CallKind::Client => return Ok(Route::Client),
        CallKind::Delegate => {
            subagents::check_arguments(live, args)?;
            let (agent, task) = subagents::named(live, args)?;
            return Ok(Route::Delegate(agent, task));
        }
        CallKind::AskUser { wait } => {
            if !args["question"].is_string() {
                return Err(tool_error("ask_user needs a `question`"));
            }
            let wait = wait
                .or_else(|| args.get("wait").and_then(Value::as_bool))
                .unwrap_or(true);
            return Ok(if wait { Route::Wait } else { Route::Run });
        }
        CallKind::Server(tool) => tool.prepare_arguments(args, &exec.preparation),
        CallKind::Team(spec) => stonetread_core::limits::check_schema_value(&spec.parameters, args),
        CallKind::Toolset { tool, .. } => {
            stonetread_core::limits::check_schema_value(tool.input_schema(), args)
        }
        CallKind::ReadSkill | CallKind::ReadSkillFile => {
            crate::skills::resolve(live, exec)?;
            Ok(())
        }
    }
    .map_err(|error| invalid_arguments(error.message()))?;
    Ok(Route::Run)
}

struct PendingGate {
    exec: Exec,
    input: bool,
    ask: Ask,
    joint: bool,
}

/// Keep model order within each group. Gates precede waiting inputs and client requests
/// in the run's questions; open calls precede calls admitted by a remembered approval.
#[derive(Default)]
struct Step {
    ready: Vec<Exec>,
    gates: Vec<PendingGate>,
    waiting: Vec<NewQuestion>,
    clients: Vec<NewQuestion>,
    delegations: Vec<Delegation>,
}

impl Step {
    fn record(
        &mut self,
        live: &Live,
        changes: &mut Batch,
        exec: Exec,
        route: Route,
        decision: Decision,
    ) {
        use ToolCallStatus::{Denied, Pending};
        match decision {
            Decision::Deny(reason) => {
                // An invalid account label may be the reason for refusing the call.
                let destination = exec
                    .account
                    .as_deref()
                    .is_none_or(|id| stonetread_core::limits::check_toolset_account(id).is_ok())
                    .then_some(&exec);
                changes.result(
                    live,
                    &exec.key,
                    (Pending, Denied),
                    gate_refused(&reason),
                    Some(reason),
                    destination,
                );
            }
            Decision::Ask { input, ask, joint } => {
                // The re-check compares the call's stored account.
                if exec.account.is_some() || exec.owner.is_some() || exec.target.is_some() {
                    let mut change = update(&exec.key, Pending, Pending);
                    change.account.clone_from(&exec.account);
                    change.account_owner.clone_from(&exec.owner);
                    change.target.clone_from(&exec.target);
                    changes.change(change);
                }
                self.gates.push(PendingGate {
                    exec,
                    input,
                    ask,
                    joint,
                });
            }
            Decision::Open => self.allow(live, changes, exec, route),
        }
    }

    fn allow(&mut self, live: &Live, changes: &mut Batch, exec: Exec, route: Route) {
        match route {
            Route::Run => self.ready.push(exec),
            Route::Client => {
                changes.allowed_by_gate(&exec.key);
                self.clients.push(questions::client_tool(
                    &exec.shown(),
                    exec.requested_by.as_ref(),
                ));
            }
            Route::Wait => {
                changes.allowed_by_gate(&exec.key);
                self.waiting.push(questions::waiting_ask_user(
                    &exec.key,
                    exec.args["question"].as_str().unwrap_or_default(),
                    choices_of(&exec.args),
                    exec.requested_by.as_ref(),
                    live.question_timeout(),
                ));
            }
            Route::Delegate(subagent, task) => {
                let most = live.owned.settings.limits.max_subagents_per_step;
                if self.delegations.len() >= most {
                    changes.fail(live, &exec.key, too_many_subagents(most));
                    return;
                }
                changes.allowed_by_gate(&exec.key);
                self.delegations.push(Delegation {
                    exec,
                    subagent,
                    task,
                });
            }
        }
    }

    /// Check existing grants before deciding whether this execution may ask.
    async fn resolve_gates(&mut self, live: &mut Live) -> Result<Batch, Exit> {
        let mut refused = Batch::default();
        let timeout = live.question_timeout();
        for PendingGate {
            mut exec,
            input,
            ask,
            joint,
        } in self.gates.drain(..)
        {
            if let Some(grant) = exec.matching_grant(live, input, &ask, joint).await? {
                exec.allowed_by = AllowedBy::Grant;
                exec.grant_id = Some(grant.id);
                exec.approved_by = Some(grant.granted_by);
                exec.ask = Some((input, ask));
                self.ready.push(exec);
            } else {
                let question = questions::gate_question(
                    &exec.shown(),
                    &ask,
                    input,
                    exec.requested_by.as_ref(),
                    timeout,
                );
                if let Some(reason) = ask_for_call(live, question) {
                    refused.cannot_ask(live, &exec.key, reason);
                }
            }
        }
        Ok(refused)
    }
}

impl Batch {
    fn allowed_by_gate(&mut self, call: &ToolCallId) {
        let mut change = update(call, ToolCallStatus::Pending, ToolCallStatus::Pending);
        change.allowed_by = Some(AllowedBy::Gate);
        self.change(change);
    }
}
