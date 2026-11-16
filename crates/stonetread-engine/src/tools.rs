//! `ToolExecutor` (brief 2.6): a step's calls, carrying on, running tools side by side, toolset
//! calls, the unknown rules.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use stonetread_core::{
    AllowedBy, Answer, AnswerKind, Ask, Author, Error, Gate, GateError, GrantId, GrantLookup,
    Message, MessageId, PostQuestion, Question, QuestionId, QuestionKind, QuestionQuery,
    QuestionRecord, QuestionStatus, RunEvent, RunId, RunRecord, RunsOn, ToolCall, ToolCallId,
    ToolCallQuery, ToolCallRecord, ToolCallStart, ToolCallStarted, ToolCallStatus, ToolCallUpdate,
    ToolContext, ToolContextParts, ToolHost, ToolsetCall, ToolsetCallError, split_toolset_tool,
};

use crate::assemble::CallKind;
use crate::body::Ownership;
use crate::gates::{Decision, combine};
use crate::limits;
use crate::questions::{self, CallShown};
use crate::recheck::{self, Recheck};
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{
    APPROVAL_EXPIRED, CLIENT_DID_NOT_ANSWER, INPUT_EXPIRED, NOBODY_ANSWERED,
    PERMISSION_NOT_CHECKED, RESULT_UNKNOWN, RESULT_UNKNOWN_AFTER_RETRY, RESULT_UNKNOWN_GRANT_GONE,
    RESULT_UNKNOWN_NOBODY_ANSWERED, RESULT_UNKNOWN_NOT_RUN_AGAIN, TOOL_CRASHED, asked,
    declined_to_answer, gate_refused, invalid_arguments, no_such_tool, person_rejected, tool_error,
    tool_stopped, toolset_error,
};
use crate::skills::SkillShelf;
use crate::tool_host::Host;

/// A call as one step stored it.
#[derive(Debug, Clone)]
pub(crate) struct StoredCall {
    pub(crate) key: ToolCallId,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) runs_on: RunsOn,
    pub(crate) toolset: Option<String>,
    /// The model's arguments were beyond what the store holds, and `{}` was stored instead:
    /// why (2.12, 7A.83).
    pub(crate) too_big: Option<&'static str>,
}

/// Why the store cannot hold these arguments, if it cannot (2.12, 7A.83).
pub(crate) fn arguments_too_big(arguments: &str) -> Option<&'static str> {
    if stonetread_core::limits::check_payload_text("arguments", arguments).is_err() {
        return Some("larger than 16 MiB");
    }
    let parsed = parse_arguments(arguments).ok()?;
    stonetread_core::limits::check_json("arguments", &parsed)
        .is_err()
        .then_some("nested deeper than 100 levels")
}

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
    if arguments.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(arguments).map_err(|error| error.to_string())
}

/// One call to gate, start or run, with who it runs for.
#[derive(Clone)]
pub(crate) struct Exec {
    pub(crate) key: ToolCallId,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) args: Value,
    pub(crate) kind: CallKind,
    pub(crate) runs_on: RunsOn,
    pub(crate) allowed_by: AllowedBy,
    pub(crate) grant_id: Option<GrantId>,
    /// A start of a call whose result was unknown.
    pub(crate) retry: bool,
    /// The call's `retries` once this start is made.
    pub(crate) retries: u8,
    pub(crate) requested_by: Option<Author>,
    pub(crate) approved_by: Option<Author>,
    pub(crate) input: Option<Value>,
    pub(crate) account: Option<String>,
    pub(crate) owner: Option<Author>,
    pub(crate) toolset: Option<String>,
    /// For a grant start: the question to ask when the grant is gone (`input`, the ask).
    pub(crate) ask: Option<(bool, Ask)>,
}

impl Exec {
    fn new(
        key: ToolCallId,
        name: String,
        arguments: String,
        args: Value,
        kind: CallKind,
        runs_on: RunsOn,
        requested_by: Option<Author>,
    ) -> Self {
        let (account, owner, toolset) = match &kind {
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
        }
    }

    /// From a stored call: its arguments, how it was allowed, the current code of its tool.
    fn of_record(live: &Live, call: &ToolCallRecord, requested_by: Option<Author>) -> Self {
        let args = parse_arguments(&call.arguments)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let mut exec = Self::new(
            call.tool_call_id.clone(),
            call.name.clone(),
            call.arguments.clone(),
            args,
            live.table.kind(&call.name),
            call.runs_on,
            requested_by,
        );
        exec.allowed_by = call.allowed_by.unwrap_or(AllowedBy::Gate);
        exec.grant_id = call.grant_id;
        exec.retries = call.retries;
        // The account the call was made on, which the re-check compares with today's (Q3).
        if call.runs_on == RunsOn::Toolset {
            exec.account.clone_from(&call.account);
        }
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

/// A tool's context (brief 2.6 step 6).
pub(crate) fn tool_context(
    live: &Live,
    exec: &Exec,
    approved_by: Option<Author>,
    host: Option<Arc<dyn ToolHost>>,
) -> ToolContext {
    let record = &live.owned.record;
    let mut parts = ToolContextParts::new(
        record.thread_id.clone(),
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
    ToolContext::new(parts)
}

/// The call's own gate and the application's, combined (brief 2.6 "combine"). The application's
/// is not called when the own gate refuses.
pub(crate) async fn gate_call(
    live: &Live,
    exec: &Exec,
    approved_by: Option<Author>,
) -> Result<Decision, Exit> {
    // An account the store cannot hold cannot be judged (2.12, 7A.80).
    if exec
        .account
        .as_deref()
        .is_some_and(|label| stonetread_core::limits::check_account(label).is_err())
    {
        return Ok(Decision::Deny(PERMISSION_NOT_CHECKED.to_owned()));
    }
    let cx = tool_context(live, exec, approved_by, None);
    let checked = |gate: &dyn Fn() -> Gate| {
        std::panic::catch_unwind(AssertUnwindSafe(gate))
            .unwrap_or_else(|_| Gate::deny(PERMISSION_NOT_CHECKED))
    };
    let (own, may_ask) = match &exec.kind {
        CallKind::Server(tool) => (checked(&|| tool.check(&exec.args, &cx)), true),
        CallKind::Toolset { toolset, tool } => (checked(&|| toolset.gate(tool, &cx)), true),
        _ => (Gate::Open, false),
    };
    if matches!(own, Gate::Deny(_)) {
        return Ok(combine(own, None, may_ask));
    }
    let app = match &live.parts.gate {
        None => None,
        Some(gate) => {
            let mut call =
                ToolCall::new(exec.key.clone(), exec.name.clone(), exec.arguments.clone())
                    .runs_on(exec.runs_on);
            call.toolset.clone_from(&exec.toolset);
            call.account.clone_from(&exec.account);
            call.account_owner.clone_from(&exec.owner);
            // The application's gate cannot hold a stop (review F2, 7A.115).
            Some(
                crate::run_loop::hooked(
                    &live.owned.signals,
                    AssertUnwindSafe(gate(call, cx.clone())).catch_unwind(),
                )
                .await?
                .unwrap_or_else(|_| Err(GateError::new("the gate panicked"))),
            )
        }
    };
    Ok(combine(own, app, may_ask))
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

/// A tool message for a call's result, with a key of its own (review M-6).
/// The result a stopped run's finish gives a call it leaves `unknown` (review L3, 7A.92).
pub(crate) fn unknown_result(live: &Live, call: &ToolCallId) -> (Message, RunEvent) {
    result_message(live, call, RESULT_UNKNOWN.to_owned())
}

fn result_message(live: &Live, call: &ToolCallId, content: String) -> (Message, RunEvent) {
    let message = Message::tool(call.clone(), content.clone())
        .id(MessageId::generate())
        .author(live.author.clone());
    let event = RunEvent::ToolResult {
        message: message.id.clone(),
        call: call.clone(),
        content,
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

/// The outcome of the questions a step or carrying on left (brief 2.6 step 8).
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

/// The calls one step stored, in order (brief 2.6 "A step's calls").
// The brief's steps 1 to 8, in order, in one place.
#[allow(clippy::too_many_lines)]
pub(crate) async fn run_step(live: &mut Live, calls: Vec<StoredCall>) -> Result<StepOutcome, Exit> {
    use ToolCallStatus::{Denied, Failed, Pending};
    let requested_by = live.owned.record.requested_by.clone();
    let timeout = live.question_timeout();
    let mut batch = Batch::default();
    let mut open: Vec<Exec> = Vec::new();
    let mut asks: Vec<(Exec, bool, Ask)> = Vec::new();
    let mut waiting: Vec<Exec> = Vec::new();
    let mut clients: Vec<Exec> = Vec::new();
    for call in calls {
        // Arguments the store could not hold were stored as `{}`: the call fails (7A.83).
        if let Some(why) = call.too_big {
            let content = invalid_arguments(why);
            batch.result(
                live,
                &call.key,
                (Pending, Failed),
                content.clone(),
                Some(content),
                None,
            );
            continue;
        }
        // Step 1: the arguments (no gate for invalid JSON, 7A.24), then the name (7A.25).
        let args = match parse_arguments(&call.arguments) {
            Ok(args) => args,
            Err(error) => {
                let content = invalid_arguments(&error);
                batch.result(
                    live,
                    &call.key,
                    (Pending, Failed),
                    content.clone(),
                    Some(content),
                    None,
                );
                continue;
            }
        };
        let kind = live.table.kind(&call.name);
        if matches!(kind, CallKind::Missing) {
            let content = no_such_tool(&call.name);
            batch.result(
                live,
                &call.key,
                (Pending, Failed),
                content.clone(),
                Some(content),
                None,
            );
            continue;
        }
        let wait = match &kind {
            CallKind::AskUser { wait } => {
                if !args["question"].is_string() {
                    let content = tool_error("ask_user needs a `question`");
                    batch.result(
                        live,
                        &call.key,
                        (Pending, Failed),
                        content.clone(),
                        Some(content),
                        None,
                    );
                    continue;
                }
                // A call without `wait` waits (7A.26).
                Some(
                    wait.or_else(|| args.get("wait").and_then(Value::as_bool))
                        .unwrap_or(true),
                )
            }
            _ => None,
        };
        let exec = Exec::new(
            call.key,
            call.name,
            call.arguments,
            args,
            kind,
            call.runs_on,
            requested_by.clone(),
        );
        match gate_call(live, &exec, None).await? {
            Decision::Deny(reason) => {
                let content = gate_refused(&reason);
                // A label the store cannot hold is not written (it is why the call is refused).
                let account = exec
                    .account
                    .clone()
                    .filter(|label| stonetread_core::limits::check_account(label).is_ok());
                batch.result(
                    live,
                    &exec.key,
                    (Pending, Denied),
                    content,
                    Some(reason),
                    account,
                );
            }
            Decision::Ask { input, ask } => {
                // The re-check compares the call's stored account (brief 2.6 "the re-check" 3).
                if exec.account.is_some() {
                    let mut change = update(&exec.key, Pending, Pending);
                    change.account.clone_from(&exec.account);
                    batch.change(change);
                }
                asks.push((exec, input, ask));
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
    for (mut exec, input, ask) in asks {
        if !input && let Some(offer) = ask.offer() {
            let lookup = GrantLookup {
                agent: live.key().clone(),
                key: offer.key.clone(),
                account: exec.account.clone(),
                requested_by: requested_by.clone(),
                thread_id: live.owned.record.thread_id.clone(),
            };
            if let Some(grant) = read(|| live.store().find_grant(&lookup)).await? {
                exec.allowed_by = AllowedBy::Grant;
                exec.grant_id = Some(grant.id);
                exec.approved_by = Some(grant.granted_by);
                exec.ask = Some((input, ask));
                open.push(exec);
                continue;
            }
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
    let started = start_all(live, open).await?;
    run_calls(live, started).await?;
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

/// One `start_tool_calls` for these calls, read by what was asked (brief 2.6 "Reading the
/// start's answer", 7A.65). Returns the calls to run.
async fn start_all(live: &mut Live, execs: Vec<Exec>) -> Result<Vec<Exec>, Exit> {
    if execs.is_empty() {
        return Ok(Vec::new());
    }
    // No call is moved to `running` by a run that is stopped or near the end of its lease
    // (review L2, L3; 7A.91).
    crate::run_loop::may_start(live)?;
    let answers = live
        .owned
        .port
        .start_tool_calls(execs.iter().map(Exec::start).collect())
        .await?;
    let timeout = live.question_timeout();
    let mut run = Vec::new();
    let mut batch = Batch::default();
    for (exec, answer) in execs.into_iter().zip(answers) {
        match answer {
            ToolCallStarted::Started => run.push(exec),
            ToolCallStarted::GrantGone | ToolCallStarted::WrongStatus(ToolCallStatus::Pending)
                if exec.allowed_by == AllowedBy::Grant && !exec.retry =>
            {
                // The grant is gone: the call asks after all.
                if let Some((input, ask)) = &exec.ask {
                    let question = questions::gate_question(
                        &exec.shown(),
                        ask,
                        *input,
                        exec.requested_by.as_ref(),
                        timeout,
                    );
                    live.finish_questions.push(question);
                }
            }
            ToolCallStarted::RetryUsed if exec.retry => {
                retry_not_started(live, &mut batch, &exec, RESULT_UNKNOWN_AFTER_RETRY);
            }
            ToolCallStarted::GrantGone if exec.retry => {
                // Started once, not again: the remembered approval is gone (review L6, 7A.97).
                retry_not_started(live, &mut batch, &exec, RESULT_UNKNOWN_GRANT_GONE);
            }
            ToolCallStarted::WrongStatus(ToolCallStatus::Unknown) if exec.retry => {
                // A read-back cannot tell `RetryUsed` from `GrantGone`: the row can (7A.97).
                let query =
                    ToolCallQuery::new(&live.owned.record.thread_id).ids(vec![exec.key.clone()]);
                let row = read(|| live.store().tool_calls(&query)).await?;
                let content = match row.first() {
                    Some(call) if call.retries >= 1 => RESULT_UNKNOWN_AFTER_RETRY,
                    _ if exec.allowed_by == AllowedBy::Grant => RESULT_UNKNOWN_GRANT_GONE,
                    _ => RESULT_UNKNOWN,
                };
                retry_not_started(live, &mut batch, &exec, content);
            }
            // Someone else moved the call: a stop, another run.
            _ => {}
        }
    }
    batch.write(live).await?;
    Ok(run)
}

/// A retry that did not start: the call stays `unknown`, with this result.
fn retry_not_started(live: &Live, batch: &mut Batch, exec: &Exec, content: &str) {
    batch.result(
        live,
        &exec.key,
        (ToolCallStatus::Unknown, ToolCallStatus::Unknown),
        content.to_owned(),
        None,
        None,
    );
}

/// Runs started calls side by side until each has a result, applying the unknown rules to
/// those that end without one (and running again what they start).
async fn run_calls(live: &mut Live, mut execs: Vec<Exec>) -> Result<(), Exit> {
    while !execs.is_empty() {
        let (asks, others): (Vec<Exec>, Vec<Exec>) = execs
            .into_iter()
            .partition(|exec| matches!(exec.kind, CallKind::AskUser { .. }));
        // The other started calls are spawned before the questions are posted, so none is left
        // `running` without having started (review L18, 7A.109).
        execs = run_batch(live, others, &asks).await?;
    }
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    Ok(())
}

/// `ask_user` without waiting: the question, its card and the call's "asked" result in one
/// write (brief 2.6 step 5).
async fn post_ask_user(live: &Live, exec: &Exec) -> Result<(), Exit> {
    if live.owned.signals.is_cancelled() {
        // After a stop no question is asked (review L11, 7A.101).
        let mut batch = Batch::default();
        let content = tool_error(crate::sentences::STOPPED_NO_QUESTION);
        batch.result(
            live,
            &exec.key,
            (ToolCallStatus::Running, ToolCallStatus::Failed),
            content.clone(),
            Some(content),
            None,
        );
        return batch.write(live).await;
    }
    let id = QuestionId::posted(&exec.key, 1);
    let query = QuestionQuery::new(&live.owned.record.thread_id).ids(vec![id.clone()]);
    if !read(|| live.store().questions(&query)).await?.is_empty() {
        // Run again: the question stands as it is; only the call's result is written (7A.99).
        let mut batch = Batch::default();
        batch.result(
            live,
            &exec.key,
            (ToolCallStatus::Running, ToolCallStatus::Succeeded),
            asked(&id),
            None,
            None,
        );
        return batch.write(live).await;
    }
    let question = Question::new(exec.args["question"].as_str().unwrap_or_default())
        .choices(choices_of(&exec.args));
    let new = questions::posted(
        &exec.key,
        1,
        &question,
        exec.requested_by.as_ref(),
        live.question_timeout(),
    );
    let card = questions::card(&new.question_id, &live.author);
    let card_event = RunEvent::QuestionCard {
        question: Box::new(questions::as_pending(
            &new,
            live.key(),
            &live.owned.record.run_id,
        )),
        status: QuestionStatus::Pending,
    };
    let (message, result_event) = result_message(live, &exec.key, asked(&new.question_id));
    let mut result = update(
        &exec.key,
        ToolCallStatus::Running,
        ToolCallStatus::Succeeded,
    );
    result.result = Some(message);
    live.owned
        .port
        .post_question(
            PostQuestion {
                question: new,
                card,
                result: Some(result),
                events: Vec::new(),
            },
            vec![card_event, result_event],
        )
        .await?;
    Ok(())
}

/// What a tool's task came back with.
enum Ran {
    Content {
        succeeded: bool,
        content: String,
    },
    /// The tool said it stopped, with what it said (review L16, 7A.107).
    Stopped(String),
    Unknown,
}

fn spawn(live: &Live, exec: &Exec) -> tokio::task::JoinHandle<Ran> {
    let host: Arc<dyn ToolHost> = Arc::new(Host {
        port: live.owned.port.clone(),
        shared: live.shared.clone(),
        author: live.author.clone(),
        agent: live.key().clone(),
        run: live.owned.record.run_id.clone(),
        // The requester of the call's run, which a carried call's tool also sees (review L15).
        requested_by: exec.requested_by.clone(),
        question_timeout: live.question_timeout(),
        posted: AtomicU32::new(0),
        signals: live.owned.signals.clone(),
        store: live.owned.store.clone(),
        thread: live.owned.record.thread_id.clone(),
    });
    let cx = tool_context(live, exec, exec.approved_by.clone(), Some(host));
    let args = exec.args.clone();
    match &exec.kind {
        CallKind::Server(tool) => {
            let call = tool.call(cx, args);
            tokio::spawn(async move {
                match call.await {
                    Ok(output) => Ran::Content {
                        succeeded: true,
                        content: output.content,
                    },
                    Err(error) if error.is_stopped() => Ran::Stopped(error.message().to_owned()),
                    // The tool cannot tell whether it took effect: `unknown` without a result,
                    // and the unknown rules at once, as for a toolset's (7A.126).
                    Err(error) if error.is_unknown() => {
                        tracing::warn!(message = %error.message(), "a tool's result is unknown");
                        Ran::Unknown
                    }
                    Err(error) => Ran::Content {
                        succeeded: false,
                        content: tool_error(error.message()),
                    },
                }
            })
        }
        CallKind::Toolset { toolset, tool } => {
            let toolset = toolset.clone();
            let call = ToolsetCall {
                tool: tool.name().to_owned(),
                arguments: args,
            };
            tokio::spawn(async move {
                match toolset.call(call, &cx).await {
                    Ok(output) => Ran::Content {
                        succeeded: !output.is_error,
                        content: output.content,
                    },
                    Err(ToolsetCallError::Unknown(message)) => {
                        tracing::warn!(%message, "a toolset call has no answer; its result is unknown");
                        Ran::Unknown
                    }
                    Err(error) => Ran::Content {
                        succeeded: false,
                        content: toolset_error(
                            error
                                .code()
                                .unwrap_or(stonetread_core::ErrorCode::ToolsetUnavailable),
                            error.message(),
                        ),
                    },
                }
            })
        }
        CallKind::ReadSkill | CallKind::ReadSkillFile => {
            let shelf = SkillShelf {
                skills: live.agent.skills().to_vec(),
                snapshots: live.snapshot.skills.clone(),
                shared: live.shared.clone(),
            };
            let file = matches!(exec.kind, CallKind::ReadSkillFile);
            tokio::spawn(async move {
                let read = if file {
                    shelf.read_skill_file(&args)
                } else {
                    shelf.read_skill(&args).await
                };
                Ran::Content {
                    succeeded: read.found,
                    content: read.content,
                }
            })
        }
        CallKind::Client | CallKind::AskUser { .. } | CallKind::Missing => {
            let content = no_such_tool(&exec.name);
            tokio::spawn(async move {
                Ran::Content {
                    succeeded: false,
                    content,
                }
            })
        }
    }
}

/// The result an approved call that ran is read with (7A.27).
fn shaped(exec: &Exec, succeeded: bool, content: String) -> String {
    if exec.allowed_by != AllowedBy::Approval {
        return content;
    }
    let key = if succeeded { "result" } else { "error" };
    json!({ "approved": true, key: content }).to_string()
}

/// Runs calls side by side, each in its own task, writing each result as it comes (brief 2.6
/// step 6). Returns the calls the unknown rules started again.
// One select over the tasks, the stop's grace and the loss; then the outcome table.
#[allow(clippy::too_many_lines)]
async fn run_batch(live: &mut Live, execs: Vec<Exec>, asks: &[Exec]) -> Result<Vec<Exec>, Exit> {
    let signals = live.owned.signals.clone();
    let mut running = FuturesUnordered::new();
    let mut aborts = Tasks(HashMap::new());
    for (index, exec) in execs.iter().enumerate() {
        let handle = spawn(live, exec);
        aborts.0.insert(index, handle.abort_handle());
        running.push(async move { (index, handle.await) });
    }
    for exec in asks {
        post_ask_user(live, exec).await?;
    }
    if execs.is_empty() {
        return Ok(Vec::new());
    }
    let mut again = Vec::new();
    let mut grace_until: Option<tokio::time::Instant> = None;
    loop {
        let next = tokio::select! {
            biased;
            () = signals.lost() => {
                // The tools' token fired with the loss: they get the grace to see it, then what
                // still runs is dropped with the batch. Nothing of theirs is written (2.6
                // "Lost", 7A.88).
                let _ = tokio::time::timeout(live.parts.cancel_grace, async {
                    while running.next().await.is_some() {}
                })
                .await;
                return Err(Exit::Lost);
            }
            () = signals.cancelled(), if grace_until.is_none() => {
                // A stop: the tools see `cx.cancelled()` and get the grace (7A.35).
                grace_until = Some(tokio::time::Instant::now() + live.parts.cancel_grace);
                continue;
            }
            () = tokio::time::sleep_until(grace_until.unwrap_or_else(tokio::time::Instant::now)), if grace_until.is_some() => {
                // Still running after the grace: dropped; the finish makes them unknown.
                for index in aborts.0.keys() {
                    live.unfinished_calls.push(execs[*index].key.clone());
                }
                return Err(Exit::Cancelled);
            }
            next = running.next() => next,
        };
        let Some((index, joined)) = next else { break };
        aborts.0.remove(&index);
        let exec = &execs[index];
        let ran = match joined {
            Ok(ran) => ran,
            Err(error) if error.is_panic() => {
                // The effect is unknown, and the model is told so; no retry question (dogfooding
                // D15, 7A.124).
                tracing::warn!(
                    thread = %live.owned.record.thread_id,
                    run = %live.owned.record.run_id,
                    tool = %exec.name,
                    call = %exec.key,
                    "a tool panicked; its call failed"
                );
                Ran::Content {
                    succeeded: false,
                    content: TOOL_CRASHED.to_owned(),
                }
            }
            Err(_) => continue,
        };
        let written = match ran {
            Ran::Content { succeeded, content } => {
                let status = if succeeded {
                    ToolCallStatus::Succeeded
                } else {
                    ToolCallStatus::Failed
                };
                let mut batch = Batch::default();
                let error = (!succeeded).then(|| content.clone());
                batch.result(
                    live,
                    &exec.key,
                    (ToolCallStatus::Running, status),
                    shaped(
                        exec,
                        succeeded,
                        limits::tool_result(
                            content,
                            live.snapshot.context_policy.tool_result_limit,
                        ),
                    ),
                    error,
                    None,
                );
                batch.write(live).await
            }
            Ran::Stopped(message) => {
                let mut batch = Batch::default();
                if message.is_empty() {
                    // No result: the model reads the stand-in (6.3).
                    batch.change(update(
                        &exec.key,
                        ToolCallStatus::Running,
                        ToolCallStatus::Cancelled,
                    ));
                } else {
                    // What the tool said reaches the model (review L16, 7A.107).
                    batch.result(
                        live,
                        &exec.key,
                        (ToolCallStatus::Running, ToolCallStatus::Cancelled),
                        tool_stopped(&message),
                        Some(message),
                        None,
                    );
                }
                batch.write(live).await
            }
            Ran::Unknown => {
                let mut batch = Batch::default();
                batch.change(update(
                    &exec.key,
                    ToolCallStatus::Running,
                    ToolCallStatus::Unknown,
                ));
                match batch.write(live).await {
                    Ok(()) if !signals.is_cancelled() => {
                        let this_run = live.owned.record.clone();
                        match unknown_rules(
                            live,
                            exec,
                            (Some(exec.allowed_by), exec.retries),
                            Some(&this_run),
                        )
                        .await
                        {
                            Ok(next) => {
                                again.extend(next);
                                Ok(())
                            }
                            Err(exit) => Err(exit),
                        }
                    }
                    other => other,
                }
            }
        };
        if let Err(exit) = written {
            if matches!(exit, Exit::Lost) {
                let _ = tokio::time::timeout(live.parts.cancel_grace, async {
                    while running.next().await.is_some() {}
                })
                .await;
            }
            return Err(exit);
        }
    }
    Ok(again)
}

/// The tool tasks of one batch: aborted when the batch ends, however it ends (the body returns,
/// is aborted at the shutdown deadline, is lost, or panics; review L5, 7A.94).
struct Tasks(HashMap<usize, tokio::task::AbortHandle>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for abort in self.0.values() {
            abort.abort();
        }
    }
}

/// The unknown rules for a call that is `unknown` and has no result (brief 2.6). `Some`: the
/// call was started again and is to run.
async fn unknown_rules(
    live: &mut Live,
    exec: &Exec,
    (allowed_by, retries): (Option<AllowedBy>, u8),
    made: Option<&RunRecord>,
) -> Result<Option<Exec>, Exit> {
    let unknown = (ToolCallStatus::Unknown, ToolCallStatus::Unknown);
    let mut batch = Batch::default();
    // A stop is final for the calls it left behind: never run again, never asked about (review
    // L3, question 1; 7A.92).
    let stopped = made.is_some_and(|run| {
        run.status == stonetread_core::RunStatus::Cancelled || run.cancel_requested_at.is_some()
    });
    let told = if stopped {
        Some(RESULT_UNKNOWN)
    } else if retries >= 1 {
        Some(RESULT_UNKNOWN_AFTER_RETRY)
    } else {
        None
    };
    if let Some(content) = told {
        batch.result(live, &exec.key, unknown, content.to_owned(), None, None);
        batch.write(live).await?;
        return Ok(None);
    }
    let asked = matches!(allowed_by, Some(AllowedBy::Approval | AllowedBy::Grant));
    if !exec.kind.is_idempotent() && !asked {
        // A call a gate opened, not idempotent: never run again.
        batch.result(
            live,
            &exec.key,
            unknown,
            RESULT_UNKNOWN.to_owned(),
            None,
            None,
        );
        batch.write(live).await?;
        return Ok(None);
    }
    let allowed_by = allowed_by.unwrap_or(AllowedBy::Gate);
    // The four re-checks first, wherever the retry happens (review L1, 7A.90), and before a
    // retry question is asked: a call that could not be run again is not asked about
    // (dogfooding D7, 7A.120).
    let made_by = made.and_then(|run| run.agent_snapshot.as_ref());
    let checked = match recheck::recheck(live, exec, made_by).await {
        Ok(checked) => checked,
        Err(Exit::Cancelled) => {
            // A stop during the re-check is final for the call (7A.92, 7A.115).
            batch.result(
                live,
                &exec.key,
                unknown,
                RESULT_UNKNOWN.to_owned(),
                None,
                None,
            );
            batch.write(live).await?;
            return Err(Exit::Cancelled);
        }
        Err(exit) => return Err(exit),
    };
    match checked {
        Recheck::Refuse(refusal) => {
            // It started once: it stays `unknown`, and the model reads why it is not run again
            // (7A.120); `retries` stays 0, since nothing started again.
            let (content, error) = refusal.of_started(exec.runs_on == RunsOn::Toolset);
            batch.result(live, &exec.key, unknown, content, error, None);
            batch.write(live).await?;
            return Ok(None);
        }
        // No person ever approved a call a gate opened: it is not run again.
        Recheck::Asks if allowed_by == AllowedBy::Gate => {
            batch.result(
                live,
                &exec.key,
                unknown,
                RESULT_UNKNOWN.to_owned(),
                None,
                None,
            );
            batch.write(live).await?;
            return Ok(None);
        }
        Recheck::Asks | Recheck::Pass => {}
    }
    if !exec.kind.is_idempotent() {
        // Approved or allowed by a grant, and it may be run again: a person is asked (2.8).
        let question = questions::retry(
            &exec.shown(),
            exec.requested_by.as_ref(),
            live.question_timeout(),
        );
        live.finish_questions.push(question);
        return Ok(None);
    }
    let again = Exec {
        allowed_by,
        retry: true,
        retries: 1,
        ..exec.clone()
    };
    let mut started = start_all(live, vec![again]).await?;
    Ok(started.pop())
}

/// The answer as it was given (core row 3); one that does not read back fails the run (7A.66).
pub(crate) fn stored_answer(question: &QuestionRecord) -> Result<Answer, Exit> {
    let stored = question.answer.clone().unwrap_or(Value::Null);
    Answer::from_stored(question.question_id.clone(), stored).map_err(|error| {
        Exit::Failed(Error::internal(format!(
            "the stored answer of question `{}` does not read back: {error}",
            question.question_id
        )))
    })
}

/// The latest blocking question of the call in this status.
fn latest(questions: &[QuestionRecord], status: QuestionStatus) -> Option<&QuestionRecord> {
    questions
        .iter()
        .filter(|question| question.blocking && question.status == status)
        .max_by_key(|question| (question.created_at, question.kind == QuestionKind::Retry))
}

pub(crate) fn is_waiting_ask_user(question: &QuestionRecord) -> bool {
    question.kind == QuestionKind::Input && !question.gates_call
}

/// The requester of the run that made a call, read once per run.
async fn asking_run<'a>(
    live: &Live,
    runs: &'a mut HashMap<RunId, Option<RunRecord>>,
    run: &RunId,
) -> Result<Option<&'a RunRecord>, Exit> {
    if !runs.contains_key(run) {
        let reference = stonetread_core::RunRef {
            thread_id: live.owned.record.thread_id.clone(),
            run_id: run.clone(),
        };
        let record = read(|| live.store().run(&reference)).await?;
        runs.insert(run.clone(), record);
    }
    Ok(runs.get(run).and_then(Option::as_ref))
}

/// At a run's start: the agent's calls that wait for this run, and on a takeover this run's own
/// (brief 2.6 "Carrying on").
// The brief's table of statuses, one arm each.
#[allow(clippy::too_many_lines)]
pub(crate) async fn carry_on(live: &mut Live) -> Result<CarriedOn, Exit> {
    use ToolCallStatus::{Approved, Expired, Pending, Rejected, Running, Succeeded, Unknown};
    let thread = live.owned.record.thread_id.clone();
    let query = ToolCallQuery::new(&thread)
        .agent(live.key().clone())
        .statuses([Pending, Running, Approved, Rejected, Expired, Unknown])
        .without_result();
    let mut calls = read(|| live.store().tool_calls(&query)).await?;
    calls.sort_by_key(|call| (call.message_seq, call.ordinal));
    let takeover = matches!(live.owned.ownership, Ownership::TakenOver(_));
    let this_run = live.owned.record.run_id.clone();
    // A running call at a takeover was started by this run: one run of a thread runs at a time.
    calls.retain(|call| match call.status {
        Pending => takeover && call.run_id == this_run,
        Running => takeover,
        _ => true,
    });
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
    for call in calls {
        let query = QuestionQuery::new(&thread).tool_call(call.tool_call_id.clone());
        let questions = read(|| live.store().questions(&query)).await?;
        let id = &call.tool_call_id;
        match call.status {
            Pending => {
                pending.push(StoredCall {
                    key: call.tool_call_id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    runs_on: call.runs_on,
                    toolset: None,
                    too_big: None,
                });
                any = true;
            }
            Running => {
                batch.change(update(id, Running, Unknown));
                unknown.push((call, questions));
                any = true;
            }
            Approved => {
                let Some(question) = latest(&questions, QuestionStatus::Answered) else {
                    continue;
                };
                let answer = stored_answer(question)?;
                if is_waiting_ask_user(question) {
                    // 7A.28: the answer is the result; nothing runs.
                    let content = match answer.kind {
                        AnswerKind::Reply(Value::String(text)) => text,
                        AnswerKind::Reply(value) => value.to_string(),
                        _ => String::new(),
                    };
                    batch.result(live, id, (Approved, Succeeded), content, None, None);
                    any = true;
                } else if live.owned.record.continues.as_ref() == Some(&question.run_id) {
                    // 7A.62: only the carrier runs an approved call.
                    approved.push((call.clone(), question.clone(), answer));
                    any = true;
                }
            }
            Rejected => {
                let Some(question) = latest(&questions, QuestionStatus::Answered) else {
                    continue;
                };
                let reason = match stored_answer(question)?.kind {
                    AnswerKind::Reject { reason } => reason,
                    _ => String::new(),
                };
                let content = if is_waiting_ask_user(question) {
                    declined_to_answer(&reason)
                } else {
                    person_rejected(&reason)
                };
                batch.result(live, id, (Rejected, Rejected), content, None, None);
                any = true;
            }
            Expired => {
                let content = match latest(&questions, QuestionStatus::Expired) {
                    Some(question) => match question.kind {
                        QuestionKind::Approval => APPROVAL_EXPIRED,
                        QuestionKind::Input if question.gates_call => INPUT_EXPIRED,
                        QuestionKind::Input => NOBODY_ANSWERED,
                        QuestionKind::Retry => RESULT_UNKNOWN_NOBODY_ANSWERED,
                        QuestionKind::ClientTool => CLIENT_DID_NOT_ANSWER,
                    },
                    None if call.runs_on == RunsOn::Client => CLIENT_DID_NOT_ANSWER,
                    None => APPROVAL_EXPIRED,
                };
                batch.result(live, id, (Expired, Expired), content.to_owned(), None, None);
                any = true;
            }
            Unknown => {
                let retry = QuestionId::retry_of(id);
                match questions
                    .iter()
                    .find(|question| question.question_id == retry)
                {
                    Some(question) if question.status == QuestionStatus::Answered => {
                        if !stored_answer(question)?.approves() {
                            batch.result(
                                live,
                                id,
                                (Unknown, Unknown),
                                RESULT_UNKNOWN_NOT_RUN_AGAIN.to_owned(),
                                None,
                                None,
                            );
                            any = true;
                        }
                    }
                    // A retry question that is open, stopped or expired: the call has moved on.
                    Some(_) => {}
                    None => {
                        unknown.push((call, questions));
                        any = true;
                    }
                }
            }
            _ => {}
        }
    }
    batch.write(live).await?;
    carry_approved(live, &mut runs, approved).await?;
    // The unknown rules, for this run's calls cut off by the takeover and for any found later.
    let mut again = Vec::new();
    for (call, questions) in unknown {
        let made = asking_run(live, &mut runs, &call.run_id).await?.cloned();
        let requested_by = made.as_ref().and_then(crate::plans::requester);
        let mut exec = Exec::of_record(live, &call, requested_by);
        exec.approved_by = latest(&questions, QuestionStatus::Answered)
            .and_then(|question| question.answered_by.clone());
        if let Some(next) =
            unknown_rules(live, &exec, (call.allowed_by, call.retries), made.as_ref()).await?
        {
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

/// Approved calls this run carries: the re-check, then a start and a run (brief 2.6).
async fn carry_approved(
    live: &mut Live,
    runs: &mut HashMap<RunId, Option<RunRecord>>,
    approved: Vec<(ToolCallRecord, QuestionRecord, Answer)>,
) -> Result<(), Exit> {
    if approved.is_empty() {
        return Ok(());
    }
    let mut refusals = Batch::default();
    let mut to_start = Vec::new();
    for (call, question, answer) in approved {
        let asking = asking_run(live, runs, &call.run_id).await?.cloned();
        let mut exec = Exec::of_record(
            live,
            &call,
            asking.as_ref().and_then(crate::plans::requester),
        );
        exec.allowed_by = AllowedBy::Approval;
        exec.approved_by.clone_from(&question.answered_by);
        exec.retry = question.kind == QuestionKind::Retry;
        if exec.retry {
            exec.retries = 1;
        }
        if question.kind == QuestionKind::Input
            && let AnswerKind::Reply(value) = answer.kind
        {
            exec.input = Some(value);
        }
        let snapshot = asking.as_ref().and_then(|run| run.agent_snapshot.as_ref());
        match recheck::recheck(live, &exec, snapshot).await? {
            // A person approved it: a gate that asks now raises no second question.
            Recheck::Pass | Recheck::Asks => to_start.push(exec),
            // An approved retry of a call that already started goes back to `unknown`
            // (dogfooding D7, 7A.120).
            Recheck::Refuse(refusal) if call.started_at.is_some() => {
                let (content, error) = refusal.of_started(exec.runs_on == RunsOn::Toolset);
                refusals.result(
                    live,
                    &call.tool_call_id,
                    (ToolCallStatus::Approved, ToolCallStatus::Unknown),
                    content,
                    error,
                    None,
                );
            }
            Recheck::Refuse(refusal) => refusals.result(
                live,
                &call.tool_call_id,
                (ToolCallStatus::Approved, refusal.status),
                refusal.content,
                Some(refusal.error),
                None,
            ),
        }
    }
    refusals.write(live).await?;
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    let started = start_all(live, to_start).await?;
    run_calls(live, started).await
}
