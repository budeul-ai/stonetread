//! Orchestrate new, approved and interrupted tool calls. The authorization module
//! evaluates gate terms, and execution owns parallel batches and cancellation.

mod authorization;
mod execution;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use stonetread_core::{
    AllowedBy, Ask, Author, GrantId, GrantQuery, Message, MessageId, QuestionKind, QuestionStatus,
    RunEvent, RunId, RunRecord, RunsOn, ToolCallId, ToolCallRecord, ToolCallStart, ToolCallStatus,
    ToolCallUpdate, ToolContext, ToolContextParts, ToolHost, ToolPreparation, split_toolset_tool,
};

use crate::assemble::CallKind;
use crate::body::Ownership;
use crate::carrying::{self, Approval, Next, Waiting};
use crate::gates::Decision;
use crate::limits;
use crate::questions::{self, CallShown};
use crate::recheck;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{
    RESULT_UNKNOWN, gate_refused, invalid_arguments, no_such_tool, tool_error, tool_said,
};

use authorization::Authorization;
pub(crate) use authorization::gate_call;
use execution::run_calls;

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
    WaitsForClient,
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
    key: ToolCallId,
    pub(crate) name: String,
    arguments: String,
    args: Value,
    pub(crate) kind: CallKind,
    pub(crate) runs_on: RunsOn,
    pub(crate) allowed_by: AllowedBy,
    pub(crate) grant_id: Option<GrantId>,
    /// A start of a call whose result was unknown.
    retry: bool,
    /// The call's `retries` once this start is made.
    retries: u8,
    requested_by: Option<Author>,
    pub(crate) approved_by: Option<Author>,
    input: Option<Value>,
    pub(crate) account: Option<String>,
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
        let (account, owner, toolset) = match &kind {
            CallKind::Server(tool) => (
                tool.target().map(|target| target.as_str().to_owned()),
                None,
                None,
            ),
            CallKind::Toolset { toolset, .. } => (
                toolset.account().map(str::to_owned),
                toolset.account_owner().cloned(),
                Some(toolset.name().to_owned()),
            ),
            _ => (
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
            arguments,
            args,
            kind,
            runs_on,
            allowed_by: AllowedBy::Gate,
            grant_id: None,
            retry: false,
            retries: 0,
            requested_by,
            approved_by: None,
            input: None,
            account,
            owner,
            toolset,
            ask: None,
            said: None,
            preparation: ToolPreparation::default(),
            authorization: None,
        }
    }

    /// From a stored call: its arguments, how it was allowed, the current code of its tool.
    fn of_record(live: &Live, waiting: &Waiting, requested_by: Option<Author>) -> Self {
        let call = &waiting.call;
        let args = parse_arguments(&call.arguments)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let mut exec = Self::new(
            call.into(),
            args,
            live.table.kind_at(&call.name, call.message_seq),
            requested_by,
        );
        exec.allowed_by = call.allowed_by.unwrap_or(AllowedBy::Gate);
        exec.grant_id = call.grant_id;
        if (call.status == ToolCallStatus::Approved || exec.allowed_by == AllowedBy::Approval)
            && let Some(answered) = waiting.latest(QuestionStatus::Answered)
        {
            // The tool call itself stores only the account label. The question also records
            // the identity that was entitled to approve the call at the time.
            exec.owner.clone_from(&answered.body.account_owner);
            exec.authorization = Authorization::from_waiting(waiting, answered);
        }
        exec.retries = call.retries;
        exec.said = carrying::said(call).map(str::to_owned);
        // The account the call was made on, which the re-check compares with today's (Q3).
        exec.account.clone_from(&call.account);
        exec
    }

    fn shown(&self) -> CallShown<'_> {
        CallShown {
            id: &self.key,
            tool: &self.name,
            arguments: &self.arguments,
            toolset: self.toolset.as_deref(),
            account: self.account.as_deref(),
            account_owner: self.owner.as_ref(),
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
    parts.approved_by = approved_by;
    parts.input.clone_from(&exec.input);
    parts.data = live.parts.data.clone();
    parts.cancel = live.owned.signals.cancel_token();
    parts.host = host;
    parts.preparation = exec.preparation.clone();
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
        account: Option<String>,
    ) {
        let (message, event) = result_message(live, call, content);
        let mut change = update(call, expect, status);
        change.result = Some(message);
        change.error = error;
        change.account = account;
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
        content: String,
        error: Option<String>,
    ) {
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
                    && (!skill.tools.is_empty() || !skill.toolsets.is_empty())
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

/// The outcome of the questions a step or carrying on left.
fn outcome(live: &Live) -> StepOutcome {
    let questions = &live.finish_questions;
    if questions
        .iter()
        .any(|question| question.blocking && question.kind != QuestionKind::ClientTool)
    {
        StepOutcome::Interrupted
    } else if questions
        .iter()
        .any(|question| question.kind == QuestionKind::ClientTool)
    {
        StepOutcome::WaitsForClient
    } else {
        StepOutcome::Next
    }
}

/// The calls one step stored, in order.
// Handles the step's tool calls in execution order.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(name="stonetread.tool",skip_all,fields(count=calls.len()))]
pub(crate) async fn run_step(live: &mut Live, calls: Vec<StoredCall>) -> Result<StepOutcome, Exit> {
    use ToolCallStatus::{Denied, Pending};
    let requested_by = live.owned.record.requested_by.clone();
    let timeout = live.question_timeout();
    let mut batch = Batch::default();
    let mut open: Vec<Exec> = Vec::new();
    let mut asks: Vec<(Exec, bool, Ask, bool)> = Vec::new();
    let mut waiting: Vec<Exec> = Vec::new();
    let mut clients: Vec<Exec> = Vec::new();
    for call in calls {
        // Step 1: the arguments (no gate for invalid JSON), then the name.
        let args = match parse_arguments(&call.arguments) {
            Ok(args) => args,
            Err(error) => {
                let content = invalid_arguments(&error);
                batch.fail(live, &call.key, content);
                continue;
            }
        };
        let kind = live.table.kind_at(&call.name, call.message_seq);
        if matches!(kind, CallKind::Missing) {
            let content = no_such_tool(&call.name);
            batch.fail(live, &call.key, content);
            continue;
        }
        let mut exec = Exec::new(call, args, kind, requested_by.clone());
        let validation = match &exec.kind {
            CallKind::Server(tool) => tool.prepare_arguments(&exec.args, &exec.preparation),
            CallKind::Toolset { tool, .. } => {
                stonetread_core::limits::check_schema_value(tool.input_schema(), &exec.args)
            }
            _ => Ok(()),
        };
        if let Err(error) = validation {
            batch.fail(live, &exec.key, invalid_arguments(error.message()));
            continue;
        }
        let wait = match &exec.kind {
            CallKind::AskUser { wait } => {
                if !exec.args["question"].is_string() {
                    let content = tool_error("ask_user needs a `question`");
                    batch.fail(live, &exec.key, content);
                    continue;
                }
                // A call without `wait` waits.
                Some(
                    wait.or_else(|| exec.args.get("wait").and_then(Value::as_bool))
                        .unwrap_or(true),
                )
            }
            _ => None,
        };
        match exec.first_decision(live).await? {
            Decision::Deny(reason) => {
                let content = gate_refused(&reason);
                // A label the store cannot hold is not written (it is why the call is refused).
                let account = exec.account.clone().filter(|label| {
                    exec.runs_on != RunsOn::Toolset
                        || stonetread_core::limits::check_toolset_account(label).is_ok()
                });
                batch.result(
                    live,
                    &exec.key,
                    (Pending, Denied),
                    content,
                    Some(reason),
                    account,
                );
            }
            Decision::Ask { input, ask, joint } => {
                // The re-check compares the call's stored account.
                if exec.account.is_some() {
                    let mut change = update(&exec.key, Pending, Pending);
                    change.account.clone_from(&exec.account);
                    batch.change(change);
                }
                asks.push((exec, input, ask, joint));
            }
            Decision::Open => match (&exec.kind, wait) {
                (CallKind::Client, _) => {
                    batch.change(allowed_by_gate(&exec.key));
                    clients.push(exec);
                }
                (CallKind::AskUser { .. }, Some(true)) => {
                    batch.change(allowed_by_gate(&exec.key));
                    waiting.push(exec);
                }
                _ => open.push(exec),
            },
        }
    }
    batch.write(live).await?;
    // Step 3: a remembered approval is looked up before asking.
    for (mut exec, input, ask, joint) in asks {
        if let Some(grant) = exec.matching_grant(live, input, &ask, joint).await? {
            exec.allowed_by = AllowedBy::Grant;
            exec.grant_id = Some(grant.id);
            exec.approved_by = Some(grant.granted_by);
            exec.ask = Some((input, ask));
            open.push(exec);
            continue;
        }
        live.finish_questions.push(questions::gate_question(
            &exec.shown(),
            &ask,
            input,
            requested_by.as_ref(),
            timeout,
        ));
    }
    for exec in &waiting {
        let choices = choices_of(&exec.args);
        live.finish_questions.push(questions::waiting_ask_user(
            &exec.key,
            exec.args["question"].as_str().unwrap_or_default(),
            choices,
            requested_by.as_ref(),
            timeout,
        ));
    }
    for exec in &clients {
        live.finish_questions
            .push(questions::client_tool(&exec.shown(), requested_by.as_ref()));
    }
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    // Step 4: one start for every open call; then they run (steps 5 and 6).
    run_calls(live, open).await?;
    Ok(outcome(live))
}

fn allowed_by_gate(call: &ToolCallId) -> ToolCallUpdate {
    let mut change = update(call, ToolCallStatus::Pending, ToolCallStatus::Pending);
    change.allowed_by = Some(AllowedBy::Gate);
    change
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
    let idempotent = exec.kind.is_idempotent();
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
    match carrying::retry_after(checked, idempotent, exec.allowed_by, sent) {
        carrying::Retry::Told(content, error) => {
            // `retries` stays 0: nothing started again.
            batch.unknown(live, &exec.key, tool_said(&content, said), error);
            batch.write(live).await?;
            Ok(None)
        }
        carrying::Retry::Ask => {
            // Approved or allowed by a grant, and it may be run again: a person is asked (2.8).
            let mut question = questions::retry(
                &next.shown(),
                said,
                exec.requested_by.as_ref(),
                live.question_timeout(),
            );
            if let CallKind::Server(tool) = &next.kind {
                tool.show_defaults(&next.args, &mut question.body.message);
            }
            live.finish_questions.push(question);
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

/// Who gave the grant that let a call through: read by the grant's id among the agent's grants,
/// revoked ones too (it let the first start through). `None` for a call no grant let through.
async fn granted_by(
    live: &Live,
    allowed_by: AllowedBy,
    grant: Option<GrantId>,
) -> Result<Option<Author>, Exit> {
    let Some(grant) = grant.filter(|_| allowed_by == AllowedBy::Grant) else {
        return Ok(None);
    };
    let query = GrantQuery::new()
        .agent(live.key().clone())
        .include_revoked();
    let grants = read(|| live.store().inner().grants(&query)).await?;
    Ok(grants
        .into_iter()
        .find(|found| found.id == grant)
        .map(|found| found.granted_by))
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
    let calls = read(|| {
        crate::carrying::waiting_for(
            live.store().inner(),
            &live.owned.record,
            live.key(),
            takeover,
        )
    })
    .await?;
    if calls.is_empty() {
        return Ok(CarriedOn {
            outcome: StepOutcome::Next,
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
        let id = waiting.call.tool_call_id.clone();
        match crate::carrying::next(&waiting, &live.owned.record).map_err(Exit::Failed)? {
            Next::Leave => continue,
            Next::Close {
                from,
                to,
                content,
                error,
            } => {
                batch.result(live, &id, (from, to), content, error, None);
            }
            Next::Gate => {
                // A worker can die after storing the gate's account but before
                // posting the question. An earlier crash leaves it unset.
                let call = &waiting.call;
                if call.runs_on == RunsOn::Server
                    && call.account.is_some()
                    && call.account.as_ref() != live.snapshot.tool_targets.get(&call.name)
                {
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
    carry_approved(live, &mut runs, approved).await?;
    // The unknown rules, for this run's calls cut off by the takeover and for any found later.
    let mut again = Vec::new();
    for waiting in unknown {
        let call = &waiting.call;
        let made = asking_run(live, &mut runs, &call.run_id).await?.cloned();
        let requested_by = made.as_ref().and_then(crate::plans::requester);
        let mut exec = Exec::of_record(live, &waiting, requested_by);
        exec.input = waiting.original_input().map_err(Exit::Failed)?;
        exec.approved_by = waiting.answered_by();
        if exec.approved_by.is_none() {
            // A call a grant let through, run again by this run: who gave the grant approved
            // it, as for its first start (the review of 2026-11-17).
            exec.approved_by = granted_by(live, exec.allowed_by, call.grant_id).await?;
        }
        if call.status == ToolCallStatus::Running {
            // A call found `running` at a takeover said nothing.
            exec.said = None;
        }
        if let Some(next) = unknown_rules(live, &exec, made.as_ref()).await? {
            again.push(next);
        }
    }
    run_calls(live, again).await?;
    if !pending.is_empty() {
        run_step(live, pending).await?;
    }
    Ok(CarriedOn {
        outcome: outcome(live),
        any,
    })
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
        let mut exec = Exec::of_record(
            live,
            &waiting,
            asking.as_ref().and_then(crate::plans::requester),
        );
        exec.allowed_by = AllowedBy::Approval;
        exec.approved_by = approval.by;
        exec.retry = approval.retry;
        if exec.retry {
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
