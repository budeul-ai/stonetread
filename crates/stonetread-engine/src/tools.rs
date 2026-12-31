//! Orchestrate new, approved and interrupted tool calls. The authorization module
//! evaluates gate terms, and execution owns parallel batches and cancellation.

mod approvals;
mod authorization;
mod execution;
mod step;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use stonetread_core::{
    AllowedBy, Ask, Author, GrantId, Message, MessageId, QuestionKind, QuestionStatus, RunEvent,
    RunId, RunRecord, RunsOn, ToolCallId, ToolCallRecord, ToolCallStart, ToolCallStatus,
    ToolCallUpdate, ToolContext, ToolContextParts, ToolHost, ToolOutput, ToolPreparation,
    split_toolset_tool,
};

use crate::assemble::CallKind;
use crate::body::Ownership;
use crate::carrying::{self, Approval, Next, Waiting};
use crate::limits;
use crate::questions::{self, CallShown};
use crate::recheck;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{RESULT_UNKNOWN, no_such_tool, tool_said};
use crate::subagents;
use approvals::ask_for_call;
use authorization::Authorization;
pub(crate) use authorization::gate_call;
use execution::run_calls;
pub(crate) use step::run_step;

/// A call as one step stored it.
#[derive(Debug, Clone)]
pub(crate) struct StoredCall {
    /// Original assistant sequence on recovery. A live response uses its current tool table.
    pub(crate) message_seq: u64,
    pub(crate) key: ToolCallId,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) runs_on: RunsOn,
    pub(crate) toolset: Option<String>,
}

impl From<&ToolCallRecord> for StoredCall {
    fn from(call: &ToolCallRecord) -> Self {
        Self {
            message_seq: call.message_seq,
            key: call.tool_call_id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            runs_on: call.runs_on,
            toolset: None,
        }
    }
}

/// Keeps ordinary arguments verbatim and persists an unexecutable rejection for oversized input.
pub(crate) fn stored_arguments(arguments: String) -> String {
    if stonetread_core::limits::check_payload_text("arguments", &arguments).is_err() {
        return TOO_MANY_BYTES.to_owned();
    }
    if let Ok(parsed) = parse_arguments(&arguments)
        && stonetread_core::limits::check_json("arguments", &parsed).is_err()
    {
        return TOO_DEEPLY_NESTED.to_owned();
    }
    arguments
}

// Neither marker is JSON, so even an older worker cannot execute the placeholder.
const TOO_MANY_BYTES: &str = "[StoneTread: arguments larger than 16 MiB]";
const TOO_DEEPLY_NESTED: &str = "[StoneTread: arguments nested deeper than 100 levels]";

/// How the run goes on after a step's calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Next,
    Interrupted,
    /// The run ends `succeeded` and waits outside it: for a client tool's result, or for the
    /// sub-agents it handed tasks to.
    Waits,
}

/// What carrying on did.
pub(crate) struct CarriedOn {
    pub(crate) outcome: StepOutcome,
    /// Some call was carried on (a result written, or a call run or gated).
    pub(crate) any: bool,
}

/// The arguments of a call: `{}` when empty.
pub(crate) fn parse_arguments(arguments: &str) -> Result<Value, String> {
    match arguments {
        TOO_MANY_BYTES => return Err("larger than 16 MiB".into()),
        TOO_DEEPLY_NESTED => return Err("nested deeper than 100 levels".into()),
        _ => {}
    }
    if arguments.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(arguments).map_err(|error| error.to_string())
}

/// One call to gate, start or run, with who it runs for.
#[derive(Clone)]
pub(crate) struct Exec {
    pub(crate) message_seq: u64,
    pub(crate) key: ToolCallId,
    pub(crate) name: String,
    // Share the original bytes with the running body without copying a large payload.
    arguments: Arc<String>,
    pub(crate) args: Value,
    pub(crate) kind: CallKind,
    pub(crate) runs_on: RunsOn,
    pub(crate) allowed_by: AllowedBy,
    pub(crate) grant_id: Option<GrantId>,
    // A running attempt may check its grant again after slow preparation.
    grant_binding: Option<Arc<crate::tool_host::GrantBinding>>,
    /// A resource approval never authorizes an automatic second attempt.
    pub(crate) resource_approval: bool,
    /// A start of a call whose result was unknown.
    retry: bool,
    /// The original one-time approval can be checked without allowing a retry.
    observe_only: bool,
    /// The call's `retries` once this start is made.
    retries: u8,
    pub(crate) requested_by: Option<Author>,
    pub(crate) approved_by: Option<Author>,
    input: Option<Value>,
    pub(crate) account: Option<String>,
    pub(crate) target: Option<stonetread_core::ToolTarget>,
    pub(crate) owner: Option<Author>,
    pub(crate) toolset: Option<String>,
    /// For a grant start: the question to ask when the grant is gone (`input`, the ask).
    ask: Option<(bool, Ask)>,
    /// What the tool said when it could not tell whether an earlier start took effect: it
    /// follows every sentence written about the call while its result stays unknown (D31).
    said: Option<String>,
    /// The gate and body of this attempt share one argument binding.
    preparation: ToolPreparation,
    /// The effective authorization this attempt must match, or the one it just obtained.
    authorization: Option<Authorization>,
}

impl Exec {
    fn new(call: StoredCall, args: Value, kind: CallKind, requested_by: Option<Author>) -> Self {
        let StoredCall {
            message_seq,
            key,
            name,
            arguments,
            runs_on,
            ..
        } = call;
        let (account, owner, target, toolset) = match &kind {
            CallKind::Server(tool) => (
                tool.connection().map(|c| c.id().to_owned()),
                tool.connection().and_then(|c| c.owner()).cloned(),
                tool.target().cloned(),
                None,
            ),
            CallKind::Toolset { toolset, .. } => (
                toolset.account().map(str::to_owned),
                toolset.account_owner().cloned(),
                toolset.target().cloned(),
                Some(toolset.name().to_owned()),
            ),
            _ => (
                None,
                None,
                None,
                split_toolset_tool(&name)
                    .filter(|_| runs_on == RunsOn::Toolset)
                    .map(|(toolset, _)| toolset.to_owned()),
            ),
        };
        Self {
            message_seq,
            key,
            name,
            arguments: Arc::new(arguments),
            args,
            kind,
            runs_on,
            allowed_by: AllowedBy::Gate,
            grant_id: None,
            grant_binding: None,
            resource_approval: false,
            retry: false,
            observe_only: false,
            retries: 0,
            requested_by,
            approved_by: None,
            input: None,
            account,
            owner,
            target,
            toolset,
            ask: None,
            said: None,
            preparation: ToolPreparation::default(),
            authorization: None,
        }
    }

    /// From a stored call: its arguments, how it was allowed, the current code of its tool.
    fn of_record(live: &Live, waiting: &Waiting, asking: Option<&RunRecord>) -> Self {
        let call = &waiting.call;
        let args = parse_arguments(&call.arguments)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let mut exec = Self::new(
            call.into(),
            args,
            live.table.kind_at(&call.name, call.message_seq),
            asking.and_then(crate::plans::requester),
        );
        exec.allowed_by = call.allowed_by.unwrap_or(AllowedBy::Gate);
        exec.grant_id = call.grant_id;
        if (call.status == ToolCallStatus::Approved || exec.allowed_by == AllowedBy::Approval)
            && let Some(answered) = waiting.latest(QuestionStatus::Answered)
        {
            // An answer cannot redirect the original connection or target.
            if answered.body.account != call.account
                || answered.body.account_owner != call.account_owner
                || answered.body.target != call.target
            {
                exec.kind = CallKind::Missing;
            }
            exec.authorization = Authorization::from_waiting(waiting, answered);
            exec.observe_only = waiting.retry.is_none()
                && asking.is_some_and(|original| {
                    stonetread_core::store::RetryTarget::may_wait_for_observation(
                        original,
                        &live.owned.record,
                        answered,
                        call,
                    )
                });
        }
        exec.retries = call.retries;
        exec.said = carrying::said(call).map(str::to_owned);
        // The account the call was made on, which the re-check compares with today's (Q3).
        exec.account.clone_from(&call.account);
        exec.owner.clone_from(&call.account_owner);
        exec.target.clone_from(&call.target);
        exec
    }

    pub(crate) fn shown(&self) -> CallShown<'_> {
        CallShown {
            id: &self.key,
            tool: &self.name,
            arguments: &self.arguments,
            toolset: self.toolset.as_deref(),
            account: self.account.as_deref(),
            account_owner: self.owner.as_ref(),
            target: self.target.as_ref(),
            authorization: self
                .authorization
                .as_ref()
                .and_then(Authorization::fingerprint),
        }
    }

    fn start(&self) -> ToolCallStart {
        ToolCallStart {
            tool_call_id: self.key.clone(),
            allowed_by: self.allowed_by,
            grant_id: if self.allowed_by == AllowedBy::Grant {
                self.grant_id
            } else {
                None
            },
            account: self.account.clone(),
            account_owner: self.owner.clone(),
            target: self.target.clone(),
            retry: self.retry,
        }
    }
}

/// A tool's context.
fn tool_context(
    live: &Live,
    exec: &Exec,
    approved_by: Option<Author>,
    host: Option<Arc<dyn ToolHost>>,
) -> ToolContext {
    let record = &live.owned.record;
    let mut parts = ToolContextParts::new(
        record.scope.clone(),
        record.run_id.clone(),
        record.agent.clone(),
        exec.key.clone(),
    );
    parts.requested_by.clone_from(&exec.requested_by);
    parts.origin.clone_from(&live.approval.origin);
    parts.approved_by = approved_by;
    parts.connection = exec
        .account
        .as_ref()
        .and_then(|id| stonetread_core::ToolConnection::new(id, exec.owner.clone()).ok());
    parts.target.clone_from(&exec.target);
    parts.input.clone_from(&exec.input);
    parts.team.clone_from(&record.request.team);
    if live
        .parts
        .data
        .get::<Arc<dyn stonetread_core::files::FileStore>>()
        .is_some()
    {
        parts.model = Some(live.snapshot.model.clone());
    }
    parts.task_source.clone_from(&live.table.task_source);
    parts.data = live.parts.data.clone();
    parts.cancel = live.owned.signals.cancel_token();
    parts.host = host;
    parts.preparation = exec.preparation.clone();
    if parts.host.is_some()
        && let CallKind::Toolset { tool, .. } = &exec.kind
    {
        // Includes open calls, grants and declarative policies that skip the adapter gate.
        parts.preparation.member = Some(Arc::new(tool.clone()));
    }
    parts
        .subagent_parent
        .clone_from(&record.request.subagent_parent);
    ToolContext::new(parts)
}

/// Updates and their events for one `update_tool_calls`.
#[derive(Default)]
struct Batch {
    updates: Vec<ToolCallUpdate>,
    events: Vec<RunEvent>,
}

fn update(call: &ToolCallId, expect: ToolCallStatus, status: ToolCallStatus) -> ToolCallUpdate {
    ToolCallUpdate {
        tool_call_id: call.clone(),
        expect: vec![expect],
        status,
        account: None,
        account_owner: None,
        target: None,
        error: None,
        result: None,
        allowed_by: None,
    }
}

/// The result a stopped run's finish gives a call it leaves `unknown`.
pub(crate) fn unknown_result(live: &Live, call: &ToolCallId) -> (Message, RunEvent) {
    result_message(live, call, RESULT_UNKNOWN.to_owned())
}

/// A tool message for a call's result, with a key of its own (review M-6).
fn result_message(live: &Live, call: &ToolCallId, content: String) -> (Message, RunEvent) {
    let message = Message::tool(call.clone(), content.clone())
        .id(MessageId::for_server())
        .author(live.author.clone());
    let event = RunEvent::ToolResult {
        message: message.id.clone(),
        call: call.clone(),
        content,
        allowed_by: None,
        approved_by: None,
    };
    (message, event)
}

impl Batch {
    fn result(
        &mut self,
        live: &Live,
        call: &ToolCallId,
        (expect, status): (ToolCallStatus, ToolCallStatus),
        content: String,
        error: Option<String>,
        destination: Option<&Exec>,
    ) {
        use ToolCallStatus::{Approved, Denied, Failed, Pending};
        let reason = match (expect, status) {
            (Pending | Denied, Denied) => Some(crate::ToolOutcomeReason::PolicyDenied),
            (Approved, Denied | Failed) => Some(crate::ToolOutcomeReason::RecheckFailed),
            (Pending, Failed) => Some(crate::ToolOutcomeReason::ToolFailed),
            _ => None,
        };
        let mut change = update(call, expect, status);
        change.error = error;
        if let Some(exec) = destination {
            change.account.clone_from(&exec.account);
            change.account_owner.clone_from(&exec.owner);
            change.target.clone_from(&exec.target);
        }
        self.record_result(live, change, content, reason);
    }

    fn cannot_ask(&mut self, live: &Live, call: &ToolCallId, reason: crate::ToolOutcomeReason) {
        let mut change = update(call, ToolCallStatus::Pending, ToolCallStatus::Denied);
        let text = crate::sentences::SUBAGENT_CANNOT_ASK;
        change.error = Some(text.to_owned());
        self.record_result(live, change, text.to_owned(), Some(reason));
    }

    fn record_result(
        &mut self,
        live: &Live,
        mut change: ToolCallUpdate,
        content: String,
        reason: Option<crate::ToolOutcomeReason>,
    ) {
        let (mut message, event) = result_message(live, &change.tool_call_id, content);
        if (live.owned.record.request.team.is_some()
            || live.invocation().is_some()
            || change.expect == [ToolCallStatus::Denied])
            && let Some(reason) = reason
        {
            message = message.metadata(crate::ToolOutcomeReason::METADATA, reason.as_str());
        }
        change.result = Some(message);
        self.updates.push(change);
        self.events.push(event);
    }

    /// The result of a call that ran and came back (succeeded, failed, or said it stopped): the
    /// tool's own output, never wrapped, with how the call came to run and who approved it, on
    /// the message and on the event alike (decisions.md 12). `running` to
    /// `status`.
    fn ran(
        &mut self,
        live: &Live,
        exec: &Exec,
        status: ToolCallStatus,
        output: ToolOutput,
        error: Option<String>,
    ) {
        let content = output.content;
        let approved_by = match exec.allowed_by {
            AllowedBy::Approval | AllowedBy::Grant => exec.approved_by.clone(),
            AllowedBy::Gate => None,
        };
        // Keep an activation receipt even when the body shown to the model is truncated.
        let fingerprint = (matches!(exec.kind, CallKind::ReadSkill)
            && status == ToolCallStatus::Succeeded
            && live.snapshot.skills.iter().any(|skill| {
                Some(skill.name.as_str()) == exec.args["name"].as_str()
                    && skill.fingerprint.is_none()
                    && (skill.guarded() || !skill.tools.is_empty() || !skill.toolsets.is_empty())
            }))
        .then(|| {
            serde_json::from_str::<Value>(&content)
                .ok()
                .and_then(|value| value["fingerprint"].as_str().map(str::to_owned))
        })
        .flatten();
        let content = if status == ToolCallStatus::Cancelled {
            content
        } else {
            limits::tool_result(content, live.snapshot.context_policy.tool_result_limit)
        };
        let mut message = Message::tool(exec.key.clone(), content.clone())
            .id(MessageId::for_server())
            .author(live.author.clone())
            .allowed_by(exec.allowed_by);
        // Only the stored message carries files. The card stays text-only, and the
        // model sees only files selected for it, even when the tool has a deliverable.
        if status == ToolCallStatus::Succeeded {
            message.deliverables = output.attachments;
            for file in output.model_files {
                message.push_attachment(file);
            }
        }
        if let Some(by) = &approved_by {
            message = message.approved_by(by.clone());
        }
        if let Some(read) = fingerprint {
            message
                .metadata
                .insert(crate::skills::FINGERPRINT_METADATA.to_owned(), read.into());
        }
        let event = RunEvent::ToolResult {
            message: message.id.clone(),
            call: exec.key.clone(),
            content,
            allowed_by: Some(exec.allowed_by),
            approved_by,
        };
        let mut change = update(&exec.key, ToolCallStatus::Running, status);
        change.result = Some(message);
        change.error = error;
        self.updates.push(change);
        self.events.push(event);
    }

    /// A call that fails before it starts: `pending` to `failed`; the model reads `content`.
    fn fail(&mut self, live: &Live, call: &ToolCallId, content: String) {
        self.result(
            live,
            call,
            (ToolCallStatus::Pending, ToolCallStatus::Failed),
            content.clone(),
            Some(content),
            None,
        );
    }

    /// A call whose result is unknown and stays so; the model reads `content`.
    fn unknown(&mut self, live: &Live, call: &ToolCallId, content: String, error: Option<String>) {
        self.result(
            live,
            call,
            (ToolCallStatus::Unknown, ToolCallStatus::Unknown),
            content,
            error,
            None,
        );
    }

    fn change(&mut self, change: ToolCallUpdate) {
        self.updates.push(change);
    }

    async fn write(self, live: &Live) -> Result<(), Exit> {
        if self.updates.is_empty() {
            return Ok(());
        }
        live.owned
            .port
            .update_tool_calls(self.updates, self.events)
            .await?;
        Ok(())
    }
}

/// The outcome of the questions a step or carrying on left, and of its parked `delegate_task` calls
/// (a run that parked them ends once its step's other tools are done: subagents.md step 5).
fn outcome(live: &Live) -> StepOutcome {
    let questions = &live.pending.questions;
    if questions
        .iter()
        .any(|question| question.blocking && question.kind != QuestionKind::ClientTool)
    {
        StepOutcome::Interrupted
    } else if live.delegation.delegated
        || questions
            .iter()
            .any(|question| question.kind == QuestionKind::ClientTool)
    {
        StepOutcome::Waits
    } else {
        StepOutcome::Next
    }
}

/// General-purpose `ask_user` and `post_question` are always unavailable in private work.
fn is_child(live: &Live) -> bool {
    live.owned.record.request.subagent_parent.is_some() || live.owned.record.request.team.is_some()
}

/// A task can opt into its originating thread's grants independently of asking.
/// A synchronous child has always used the parent's scope.
pub(crate) fn grant_scope(live: &Live, resource: bool) -> stonetread_core::ExecutionScope {
    if resource && let Some(thread) = &live.approval.resource_thread {
        return thread.into();
    }
    if live.approval.reuse_thread_grants
        && let Some(link) = &live.owned.record.request.team
    {
        return (&link.thread).into();
    }
    match &live.owned.record.request.subagent_parent {
        Some(parent) => parent.scope().clone(),
        None => live.owned.record.scope.clone(),
    }
}

fn choices_of(args: &Value) -> Vec<String> {
    args["choices"].as_array().map_or_default(|choices| {
        choices
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn refuses_replay(exec: &Exec) -> bool {
    matches!(&exec.kind, CallKind::Toolset { toolset, tool, .. }
        if !toolset.allows_unknown_retry_for(tool.name()))
}

// A later worker may tighten the policy but must not undo the original
// refusal, including when a previously open gate left no approval question.
async fn retry_permitted(live: &Live, exec: &Exec, made: Option<&RunRecord>) -> Result<bool, Exit> {
    if refuses_replay(exec) {
        return Ok(false);
    }
    if exec.runs_on == RunsOn::Toolset
        && let Some((set, member)) = split_toolset_tool(&exec.name)
        && let Some(original) = made.and_then(|run| run.agent_snapshot.as_ref())
        && original
            .toolsets
            .iter()
            .any(|s| s.name == set && s.forbids_unknown_retry(member))
    {
        return Ok(false);
    }
    // A previous worker may have written a private file without committing
    // the tool result. Neither idempotence nor a retry answer can replay it.
    Ok(!crate::files::tool_write_started(live, &exec.key).await?)
}

/// The unknown rules for a call that is `unknown` and has no result, decided by
/// `carrying`'s functions. `made`: the run that made the call. What the tool said follows each
/// sentence written here (D31). `Some`: the call was started again and is to run.
async fn unknown_rules(
    live: &mut Live,
    exec: &Exec,
    made: Option<&RunRecord>,
) -> Result<Option<Exec>, Exit> {
    let said = exec.said.as_deref();
    let mut batch = Batch::default();
    // A stop is final for the calls it left behind: never run again, never asked about.
    let stopped = made.is_some_and(|run| {
        run.status == stonetread_core::RunStatus::Cancelled || run.cancel_requested_at.is_some()
    });
    let observe_only =
        exec.observe_only && exec.allowed_by == AllowedBy::Approval && refuses_replay(exec);
    if live.invocation().is_some() || (!observe_only && !retry_permitted(live, exec, made).await?) {
        batch.unknown(live, &exec.key, tool_said(RESULT_UNKNOWN, said), None);
        batch.write(live).await?;
        return Ok(None);
    }
    let idempotent = !observe_only && exec.kind.is_idempotent();
    if let Some(content) =
        carrying::unknown_is_final(stopped, exec.retries, idempotent, exec.allowed_by)
    {
        batch.unknown(live, &exec.key, tool_said(content, said), None);
        batch.write(live).await?;
        return Ok(None);
    }
    // The four re-checks first, wherever the retry happens, and before a
    // retry question is asked.
    let mut next = Exec {
        preparation: ToolPreparation::default(),
        ..exec.clone()
    };
    let checked = match recheck::recheck(live, &mut next, made).await {
        Ok(checked) => checked,
        Err(Exit::Cancelled) => {
            // A stop during the re-check is final for the call.
            batch.unknown(live, &exec.key, tool_said(RESULT_UNKNOWN, said), None);
            batch.write(live).await?;
            return Err(Exit::Cancelled);
        }
        Err(exit) => return Err(exit),
    };
    let sent = exec.runs_on == RunsOn::Toolset;
    let automatic = idempotent && !next.resource_approval;
    match carrying::retry_after(checked, automatic, exec.allowed_by, sent) {
        carrying::Retry::Told(content, error) => {
            // `retries` stays 0: nothing started again.
            batch.unknown(live, &exec.key, tool_said(&content, said), error);
            batch.write(live).await?;
            Ok(None)
        }
        carrying::Retry::Ask => {
            // A host-only wait uses the same expiry and recovery path.
            let mut question = questions::retry(
                &next.shown(),
                said,
                exec.requested_by.as_ref(),
                live.question_timeout(),
            );
            if observe_only {
                question.body.wait_for_observation();
            } else if let CallKind::Server(tool) = &next.kind {
                tool.show_defaults(&next.args, &mut question.body.message);
            }
            if ask_for_call(live, question).is_some() {
                // The first attempt might already have taken effect. Never report a denial here.
                batch.unknown(live, &exec.key, tool_said(RESULT_UNKNOWN, said), None);
                batch.write(live).await?;
            }
            Ok(None)
        }
        carrying::Retry::Again => {
            let again = Exec {
                retry: true,
                retries: 1,
                ..next
            };
            Ok(Some(again))
        }
    }
}

/// The requester of the run that made a call, read once per run.
async fn asking_run<'a>(
    live: &Live,
    runs: &'a mut HashMap<RunId, Option<RunRecord>>,
    run: &RunId,
) -> Result<Option<&'a RunRecord>, Exit> {
    if !runs.contains_key(run) {
        let reference = stonetread_core::RunRef {
            scope: live.owned.record.scope.clone(),
            run_id: run.clone(),
        };
        let record = read(|| live.store().run(&reference)).await?;
        runs.insert(run.clone(), record);
    }
    Ok(runs.get(run).and_then(Option::as_ref))
}

/// At a run's start: the agent's calls that wait for this run, and on a takeover this run's own.
// Selects the next action from the persisted call status.
#[allow(clippy::too_many_lines)]
pub(crate) async fn carry_on(live: &mut Live) -> Result<CarriedOn, Exit> {
    let takeover = matches!(live.owned.ownership, Ownership::TakenOver(_));
    // The run that carries a parent on reads its sub-agents' results first.
    Box::pin(subagents::carry(live)).await?;
    if takeover {
        // A run that parked `delegate_task` calls ends after its step: their children are admitted.
        Box::pin(subagents::resume(live)).await?;
    }
    let calls = read(|| {
        crate::carrying::waiting_for(live.store(), &live.owned.record, live.key(), takeover)
    })
    .await?;
    if calls.is_empty() {
        return Ok(CarriedOn {
            outcome: outcome(live),
            any: false,
        });
    }
    let mut runs = HashMap::new();
    let mut batch = Batch::default();
    let mut approved = Vec::new();
    let mut unknown = Vec::new();
    let mut pending = Vec::new();
    let mut any = false;
    for waiting in calls {
        // A follow-up reuses an instance's history but has its own task ID.
        // Even an idempotent call abandoned at the previous task's attempt
        // limit must not be retried or re-authorized by a different task.
        if let Some(team) = &live.owned.record.request.team
            && waiting.call.run_id != live.owned.record.run_id
            && !asking_run(live, &mut runs, &waiting.call.run_id)
                .await?
                .is_some_and(|run| run.request.team.as_ref() == Some(team))
        {
            continue;
        }
        let id = waiting.call.tool_call_id.clone();
        // A run taken over after it parked its `delegate_task` calls ends as the parking run would
        // have: it never writes the result of one of them, though its question expired or its
        // result came before the takeover. The run that continues it announces and closes them,
        // once (subagents.md step 9); in this run its sub-agent was suspended.
        if waiting.asked.as_ref().is_some_and(|question| {
            question.kind == QuestionKind::Subagent && question.run_id == live.owned.record.run_id
        }) {
            continue;
        }
        match crate::carrying::next(&waiting, &live.owned.record).map_err(Exit::Failed)? {
            Next::Leave => continue,
            Next::Close {
                from,
                to,
                content,
                error,
            } => {
                // An expired `delegate_task` call: its sub-agent is announced again and ends.
                if let Some(task) = waiting
                    .asked
                    .as_ref()
                    .filter(|question| question.kind == QuestionKind::Subagent)
                    .and_then(|question| question.body.subagent.as_ref())
                {
                    batch
                        .events
                        .extend(subagents::told(task, &id, subagents::expired()));
                }
                batch.result(live, &id, (from, to), content, error, None);
            }
            Next::Gate => {
                // A worker can die after storing the gate's account but before
                // posting the question. An earlier crash leaves it unset.
                let call = &waiting.call;
                if call.has_destination() && !call.matches_destination(&live.snapshot) {
                    batch.fail(live, &id, no_such_tool(&call.name));
                } else {
                    pending.push(StoredCall::from(call));
                }
            }
            Next::Start(approval) => approved.push((waiting, approval)),
            Next::Unknown { was_running } => {
                if was_running {
                    batch.change(update(
                        &id,
                        ToolCallStatus::Running,
                        ToolCallStatus::Unknown,
                    ));
                }
                unknown.push(waiting);
            }
        }
        any = true;
    }
    batch.write(live).await?;
    Box::pin(carry_approved(live, &mut runs, approved)).await?;
    // The unknown rules, for this run's calls cut off by the takeover and for any found later.
    let mut again = Vec::new();
    for waiting in unknown {
        let call = &waiting.call;
        let made = asking_run(live, &mut runs, &call.run_id).await?.cloned();
        let mut exec = Exec::of_record(live, &waiting, made.as_ref());
        exec.input = waiting.original_input().map_err(Exit::Failed)?;
        exec.approved_by = waiting.answered_by();
        if call.status == ToolCallStatus::Running {
            // A call found `running` at a takeover said nothing.
            exec.said = None;
        }
        if let Some(next) = unknown_rules(live, &exec, made.as_ref()).await? {
            again.push(next);
        }
    }
    run_calls(live, again).await?;
    let outcome = if pending.is_empty() {
        approvals::set_deadlines(live).await?;
        outcome(live)
    } else {
        run_step(live, pending).await?
    };
    Ok(CarriedOn { outcome, any })
}

/// Approved calls this run carries: the re-check, then a start and a run.
async fn carry_approved(
    live: &mut Live,
    runs: &mut HashMap<RunId, Option<RunRecord>>,
    approved: Vec<(Waiting, Approval)>,
) -> Result<(), Exit> {
    if approved.is_empty() {
        return Ok(());
    }
    let mut refusals = Batch::default();
    let mut to_start = Vec::new();
    for (waiting, approval) in approved {
        let call = &waiting.call;
        let asking = asking_run(live, runs, &call.run_id).await?.cloned();
        let mut exec = Exec::of_record(live, &waiting, asking.as_ref());
        exec.allowed_by = AllowedBy::Approval;
        exec.approved_by = approval.by;
        exec.retry = approval.retry;
        if exec.retry {
            // A retry question may predate a stricter toolset configuration.
            if !retry_permitted(live, &exec, asking.as_ref()).await? {
                refusals.result(
                    live,
                    &call.tool_call_id,
                    (ToolCallStatus::Approved, ToolCallStatus::Unknown),
                    RESULT_UNKNOWN.to_owned(),
                    None,
                    None,
                );
                continue;
            }
            exec.retries = 1;
        }
        exec.input = approval.input;
        let found = recheck::recheck(live, &mut exec, asking.as_ref()).await?;
        match carrying::approved_refused(found, call) {
            None => to_start.push(exec),
            Some((status, content, error)) => refusals.result(
                live,
                &call.tool_call_id,
                (ToolCallStatus::Approved, status),
                content,
                error,
                None,
            ),
        }
    }
    refusals.write(live).await?;
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    run_calls(live, to_start).await
}
