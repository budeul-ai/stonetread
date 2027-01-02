//! Both stores check core's limits on input and on events produced inside a transaction.
//! An id beyond the id rule is `INVALID_ID`, any other value beyond its bound
//! (a name with a column, a payload over 16 MiB, JSON nested deeper than 100, a duration whose
//! end cannot be stored) is `INVALID_ARGUMENT`. The data would never fit, so it must never be
//! `STORE_FAILED`, which a caller retries. The two stores answer alike because they call the
//! same functions.

use std::time::Duration;

use serde_json::Value;
use stonetread_core::limits::{
    check_account, check_duration, check_error_text, check_event_type, check_json,
    check_lease_owner, check_model_name, check_observer_name, check_payload_text,
    check_provider_name, check_stored_tool_name, check_tool_name,
};
use stonetread_core::{
    Answer, AnswerKind, CancelTarget, ClientToolResult, Error, EventBatch, EventDraft, EventPlan,
    ExecutionScope, GrantLookup, Message, MessageQuery, ModelCallFinish, ModelCallStart,
    NewCompaction, NewQuestion, NewRun, NewToolCall, PostQuestion, QuestionKind, QuestionQuery,
    Result, RunFinish, RunPreparation, RunRef, RunStartWrite, StepWrite, SubagentPark, ThreadInput,
    ThreadMoment, ToolCallQuery, ToolCallStart, ToolCallUpdate,
};

pub(crate) fn cleanup_batch(operation: &str, max_rows: u32) -> Result<()> {
    if max_rows == 0 {
        return Err(Error::invalid_argument(format!(
            "{operation} batch size must be positive"
        )));
    }
    Ok(())
}

/// A serializable value as JSON, for the size and depth checks.
fn as_json(what: &str, value: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|error| Error::invalid_argument(format!("{what} is not JSON: {error}")))
}

/// A run's thread and run ids.
pub(crate) fn run(run: &RunRef) -> Result<()> {
    run.scope.validate()?;
    run.run_id.validate()
}

pub(crate) fn retry_target(
    target: &stonetread_core::store::RetryTarget,
    client_tool_timeout: std::time::Duration,
) -> Result<()> {
    run(&target.run)?;
    target.approval.id.validate()?;
    target.retry.id.validate()?;
    target.retry.run_id.validate()?;
    duration("the client tool timeout", client_tool_timeout)
}

/// Every run of a list.
pub(crate) fn runs(runs: &[RunRef]) -> Result<()> {
    runs.iter().try_for_each(run)
}

/// Every thread of a list.
pub(crate) fn threads(threads: &[ExecutionScope]) -> Result<()> {
    threads.iter().try_for_each(ExecutionScope::validate)
}

pub(crate) fn message_tails(threads: &[stonetread_core::ThreadId]) -> Result<()> {
    if threads.len() > stonetread_core::store::MAX_OUTPUT_PAGE_SCAN as usize {
        return Err(Error::invalid_argument("at most 100 threads per read"));
    }
    threads
        .iter()
        .try_for_each(stonetread_core::ThreadId::validate)
}

pub(crate) fn public_messages(
    keys: &[(stonetread_core::ThreadId, stonetread_core::MessageId)],
) -> Result<()> {
    if keys.len() > stonetread_core::store::MAX_OUTPUT_PAGE_SCAN as usize {
        return Err(Error::invalid_argument("at most 100 message keys per read"));
    }
    for (thread, id) in keys {
        thread.validate()?;
        id.validate()?;
    }
    Ok(())
}

/// Both stores accept the same message keys, including on an empty thread.
pub(crate) fn messages_query(query: &MessageQuery) -> Result<()> {
    query.scope.validate()?;
    if let Some(run) = &query.run {
        run.validate()?;
    }
    if let Some(id) = &query.public_id_hint {
        id.validate()?;
    }
    Ok(())
}

/// A tool call query: its thread, its run and every id of its list.
pub(crate) fn calls_query(query: &ToolCallQuery) -> Result<()> {
    query.scope.validate()?;
    if let Some(agent) = &query.agent {
        agent.validate()?;
    }
    if let Some(run) = &query.run {
        run.validate()?;
    }
    if let Some(ids) = &query.ids {
        ids.iter()
            .try_for_each(stonetread_core::ToolCallId::validate)?;
    }
    Ok(())
}

/// A journal's parent link must agree with the origin. In particular, a
/// legacy question without an explicit delegation stays private.
pub(crate) fn delegated_question(
    q: &stonetread_core::QuestionRecord,
    thread: &stonetread_core::ThreadId,
) -> bool {
    let origin = &q.body.origin;
    q.gates_call
        && q.is_interrupt()
        && origin.thread.as_ref() == Some(thread)
        && q.scope
            .standalone_root()
            .is_some_and(|root| match (&origin.task, &origin.subagent) {
                (Some(_), None) => true,
                (None, Some(child)) => root == child,
                _ => false,
            })
}

pub(crate) fn question_roots(items: &[(u64, stonetread_core::QuestionRecord)]) -> Vec<&str> {
    let mut roots: Vec<_> = items
        .iter()
        .filter_map(|(_, q)| {
            q.body
                .origin
                .task
                .as_deref()
                .map(stonetread_core::TeamLink::root_of)
        })
        .collect();
    roots.sort_unstable();
    roots.dedup();
    roots
}

pub(crate) fn question_parent(
    q: &stonetread_core::QuestionRecord,
    parent: Option<&stonetread_core::ExecutionScope>,
) -> Result<()> {
    let valid = match parent {
        Some(stonetread_core::ExecutionScope::Conversation(id)) => delegated_question(q, id),
        // A synchronous child may be parked by a standalone parent. There
        // is no conversation to inherit, but the owner and its wait must
        // still match. Independent tasks, by contrast, always have a room.
        Some(stonetread_core::ExecutionScope::Standalone(_)) => {
            let origin = &q.body.origin;
            origin.thread.is_none()
                && origin.task.is_none()
                && origin
                    .subagent
                    .as_ref()
                    .is_some_and(|child| q.scope.standalone_root() == Some(child))
        }
        None => {
            !q.body.origin.is_delegated()
                && q.body
                    .origin
                    .thread
                    .as_ref()
                    .is_none_or(|id| Some(id) == q.scope.conversation_id())
        }
    };
    if !valid {
        return Err(stonetread_core::Error::store("invalid question origin"));
    }
    Ok(())
}

pub(crate) fn question_search(query: &stonetread_core::store::QuestionSearch) -> Result<()> {
    if query.responder.is_none() && query.thread.is_none() && query.run.is_none() {
        return Err(stonetread_core::Error::invalid_argument(
            "missing responder or scope",
        ));
    }
    if !(1..=101).contains(&query.limit) || query.recheck.len() > 100 {
        return Err(stonetread_core::Error::invalid_argument(
            "question page size out of range",
        ));
    }
    if let Some(author) = &query.responder {
        author.validate()?;
    }
    if let Some(thread) = &query.thread {
        thread.validate()?;
    }
    if let Some(run) = &query.run {
        run.scope.validate()?;
        run.run_id.validate()?;
    }
    if let Some(instance) = &query.agent_instance {
        instance.validate()?;
    }
    Ok(())
}

/// A question query: its thread, its tool call and every id of its list.
pub(crate) fn questions_query(query: &QuestionQuery) -> Result<()> {
    query.scope.validate()?;
    if let Some(agent) = &query.agent {
        agent.validate()?;
    }
    if let Some(call) = &query.tool_call {
        call.validate()?;
    }
    if let Some(ids) = &query.ids {
        ids.iter()
            .try_for_each(stonetread_core::QuestionId::validate)?;
    }
    Ok(())
}

/// A stop's target and the client tool timeout it may restart.
pub(crate) fn target(target: &CancelTarget, client_tool_timeout: Duration) -> Result<()> {
    match target {
        CancelTarget::Run(target) => run(target)?,
        CancelTarget::Dispatch(scope, id) => {
            scope.validate_conversation()?;
            id.validate()?;
        }
        CancelTarget::Thread(thread) => thread.validate()?,
    }
    duration("the client tool timeout", client_tool_timeout)
}

/// The runs a process renews, its name and the lease's length.
pub(crate) fn renewals(owner: &str, runs: &[(RunRef, u32)], length: Duration) -> Result<()> {
    lease(owner, length)?;
    runs.iter().try_for_each(|(target, _)| run(target))
}

/// A duration the store adds to its clock.
pub(crate) fn duration(what: &str, duration: Duration) -> Result<()> {
    check_duration(what, duration)
}

/// A lease: its owner and length.
pub(crate) fn lease(owner: &str, length: Duration) -> Result<()> {
    check_lease_owner(owner)?;
    check_duration("a lease", length)
}

/// The payload's byte limit applies independently, while MySQL's nesting limit applies to
/// the stored JSON document including the enclosing message and activity.
fn message_part(what: &str, content: &stonetread_core::JsonObject, enclosing: usize) -> Result<()> {
    let value = Value::Object(content.clone());
    let depth = stonetread_core::limits::json_depth(&value) + enclosing;
    if depth > stonetread_core::limits::MAX_JSON_DEPTH {
        return Err(Error::invalid_argument(format!(
            "{what} is nested {depth} levels deep in the stored message"
        )));
    }
    check_json(what, &value)
}

/// A message: its ids, its content, its calls, and its JSON parts.
pub(crate) fn message(message: &Message) -> Result<()> {
    message.validate_parts()?;
    message_fields(message)
}

/// Callers can supply input files but cannot manufacture a tool's delivery candidates.
pub(crate) fn input_message(message: &Message) -> Result<()> {
    message.validate_input_parts()?;
    message_fields(message)
}

fn message_fields(message: &Message) -> Result<()> {
    message.id.validate()?;
    if let Some(author) = &message.author {
        author.validate()?;
    }
    if let Some(call) = &message.tool_call_id {
        call.validate()?;
    }
    if let Some(agent) = &message.for_agent {
        agent.validate()?;
    }
    if let Some(question) = &message.question_id {
        question.validate()?;
    }
    for call in &message.tool_calls {
        call.id.validate()?;
        check_stored_tool_name(&call.name)?;
        check_payload_text("a tool call's arguments", &call.arguments)?;
        if let Some(account) = &call.account {
            check_account(account)?;
        }
    }
    // The JSON parts, each a payload of its own; the content is one already (above).
    if let Some(activity) = &message.activity {
        message_part("an activity", &activity.content, 2)?;
    }
    message_part("a message's metadata", &message.metadata, 1)
}

fn messages(messages: &[Message]) -> Result<()> {
    messages.iter().try_for_each(message)
}

/// Events to append: each type and payload.
pub(crate) fn events(events: &[EventDraft]) -> Result<()> {
    for event in events {
        check_event_type(&event.event_type)?;
        check_json("an event's payload", &event.payload)?;
    }
    Ok(())
}

/// News and terminal events only exist after the transaction has prepared its changes.
/// Validate the exact drafts that will be appended, before committing any of those changes.
pub(crate) fn planned_events(
    plan: EventPlan<'_>,
    moment: &ThreadMoment,
) -> Result<Vec<EventDraft>> {
    let drafts = plan(moment);
    events(&drafts)?;
    Ok(drafts)
}

pub(crate) fn dispatch(plan: &crate::dispatch::Record) -> Result<()> {
    check_json("dispatch plan", &as_json("dispatch plan", plan)?)
}

/// Check the table keys and the JSON payload before either store tries to save a team.
pub(crate) fn team_record(record: &stonetread_core::TeamRecord) -> Result<()> {
    record.thread.validate()?;
    stonetread_core::RunId::from(&record.root).validate()?;
    check_json("team state", &record.state)
}

pub(crate) fn team_message(
    record: &stonetread_core::TeamRecord,
    change: stonetread_core::TeamMessage<'_>,
) -> Result<()> {
    use stonetread_core::TeamMessage;
    match change {
        TeamMessage::Question {
            seq,
            message: input,
        } => {
            input_message(input)?;
            if seq == 0
                || record.version != 0
                || input.role != stonetread_core::Role::User
                || input.author.is_none()
                || input.id.is_server_reserved()
                || !input.is_public_task_text()
            {
                return Err(Error::invalid_argument("invalid public task question"));
            }
            Ok(())
        }
        TeamMessage::Answer(result) => {
            if record.version == 0 {
                return Err(Error::invalid_argument("a new task has no result"));
            }
            task_result(&record.root, result)
        }
    }
}

pub(crate) fn duplicate_task_message() -> Error {
    Error::invalid_argument("a public task message requires a new message ID")
}

/// Publications use the engine's reserved IDs and never carry private tool data.
fn task_result(root: &str, result: &Message) -> Result<()> {
    message(result)?;
    // A result can reserve only the message ID of this root or one of its children.
    let task = result
        .id
        .as_str()
        .strip_prefix(stonetread_core::MessageId::TASK_RESULT_PREFIX)
        .ok_or_else(|| Error::invalid_argument("invalid public task result ID"))?;
    let child = task
        .strip_prefix(root)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .is_some_and(|n| {
            !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
        });
    if result.role != stonetread_core::Role::Assistant
        || (task != root && !child)
        || result.metadata.get("taskId").and_then(|id| id.as_str()) != Some(task)
        || result.author.is_none()
        || !result.is_public_task_text()
    {
        return Err(Error::invalid_argument("invalid public task result"));
    }
    Ok(())
}

/// The engine may resolve several journals before submitting an answer.
/// Bind the actual write to its chosen private scope under the store lock.
pub(crate) fn private_answers(input: &ThreadInput, linked: bool) -> Result<()> {
    if let Some(run) = &input.delegated
        && (!linked
            || run.scope != input.scope
            || input.answers.is_empty()
            || !input.messages.is_empty()
            || !input.tool_results.is_empty()
            || !input.subagent_results.is_empty())
    {
        return Err(Error::invalid_argument(
            "invalid delegated answer scope or payload",
        ));
    }
    Ok(())
}

/// One transaction can answer only one private turn. Check its owner
/// and ancestor clocks once, under the lock held until the last answer.
pub(crate) fn first_private_answer(
    input: &ThreadInput,
    question: &stonetread_core::QuestionRecord,
    checked: &mut Option<stonetread_core::RunId>,
) -> Result<bool> {
    let id = &question.run_id;
    if checked
        .as_ref()
        .or_else(|| input.delegated.as_ref().map(|run| &run.run_id))
        .is_some_and(|asking| asking != id)
    {
        return Err(Error::invalid_argument("answers span delegated runs"));
    }
    if checked.is_some() {
        return Ok(false);
    }
    *checked = Some(id.clone());
    Ok(true)
}

/// The engine owns expiry ordering. A sweep can observe an earlier finish
/// late, so only a new answer or start is judged by the transaction clock.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitCheck {
    Commit,
    Expire,
}

/// The linked job and every parent must still be active. The clock is
/// projected under the owner lock, including time waiting on a human.
/// Each parent has its own pause (e.g. wait-any with a running sibling).
pub(crate) fn task_waits(
    job: &Value,
    id: &str,
    link: &stonetread_core::TeamLink,
    run: &stonetread_core::RunRecord,
    check: WaitCheck,
    now: time::UtcDateTime,
) -> bool {
    let view = &job["view"];
    if check == WaitCheck::Commit {
        let Some(deadline) = job["deadline"].as_i64() else {
            return false;
        };
        let now = i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX);
        let pause = stonetread_core::store::task_pause_ms(
            job["pauses"]["since"].as_i64(),
            job["pauses"]["total"].as_i64().unwrap_or_default(),
            now,
        );
        if deadline.saturating_add(pause) <= now
            || job["deadline_cap"].as_i64().is_some_and(|end| end <= now)
        {
            return false;
        }
    }
    let assigned = id != link.task
        || (job["run"].as_str() == Some(run.run_id.as_str())
            && view["instance_id"].as_str() == Some(link.instance.as_str())
            && view["agent"].as_str() == Some(run.agent.as_str()));
    assigned
        && view["id"].as_str() == Some(id)
        && view["root_id"].as_str() == Some(link.root.as_str())
        && view["requested_by"].as_str()
            == run.requested_by.as_ref().map(stonetread_core::Author::id)
        && serde_json::from_value::<stonetread_core::TaskStatus>(view["status"].clone())
            .is_ok_and(|status| !status.is_terminal())
}

/// Team runs use an instance's private journal. A follow-up can have a different run
/// id, but can never attach to an ordinary run or a different team's instance.
pub(crate) fn team_link(request: &NewRun) -> Result<&stonetread_core::TeamLink> {
    let link = request
        .request
        .team
        .as_ref()
        .ok_or_else(|| Error::invalid_argument("missing task link"))?;
    link.thread.validate()?;
    if request
        .scope
        .standalone_root()
        .is_none_or(|root| root.as_str() != link.instance)
        || request.request.subagent_parent.is_some()
    {
        return Err(Error::invalid_argument(
            "a team run requires its own instance scope",
        ));
    }
    Ok(link)
}

/// Replaying or following up must not rebind another operation's journal.
pub(crate) fn team_owner(
    link: &stonetread_core::TeamLink,
    incoming: &NewRun,
    owner: Option<&stonetread_core::StoredRunRequest>,
) -> Result<()> {
    let matches = match owner {
        Some(owner) => owner.team.as_ref().is_some_and(|held| {
            owner.agent_instance == incoming.request.agent_instance
                && held.root == link.root
                && held.thread == link.thread
                && held.instance == link.instance
        }),
        None => incoming.run_id.as_str() == link.instance,
    };
    if !matches {
        return Err(Error::invalid_argument(
            "the task does not own this instance",
        ));
    }
    Ok(())
}

pub(crate) fn new_run(request: &NewRun) -> Result<()> {
    if request.request.source.is_some()
        || !request.request.task_roots.is_empty()
        || !request.request.file_inputs.is_empty()
    {
        return Err(Error::invalid_argument(
            "input and task identities can only be bound by the store",
        ));
    }
    if request
        .scope
        .standalone_root()
        .is_some_and(stonetread_core::ToolInvocation::is_root)
    {
        return Err(Error::invalid_argument("reserved tool invocation scope"));
    }
    if request.request.dispatch_id.is_some() {
        return Err(Error::invalid_argument(
            "dispatch runs require record_dispatch",
        ));
    }
    request.scope.validate()?;
    request.run_id.validate()?;
    if let Some(root) = request.scope.standalone_root() {
        // A regenerated delivery ID is irrelevant on replay, but repeated delivery keys
        // in the initial batch would make the stored input differ from what was hashed.
        let mut keys = std::collections::HashSet::with_capacity(request.messages.len());
        for message in &request.messages {
            if !keys.insert((&message.for_agent, &message.id)) {
                return Err(Error::invalid_argument(format!(
                    "standalone request repeats message ID `{}` for the same recipient",
                    message.id
                )));
            }
        }
        if root != &request.run_id
            && request
                .request
                .team
                .as_ref()
                .is_none_or(|t| t.instance != root.as_str())
        {
            return Err(Error::invalid_argument(
                "a standalone request must name its root run",
            ));
        }
        if request.starts_after.is_some()
            || request
                .request
                .client_tools
                .as_ref()
                .is_some_and(|tools| !tools.is_empty())
        {
            return Err(Error::invalid_argument(
                "a standalone request cannot use starts_after or client tools",
            ));
        }
    }
    // D2: a sub-agent's run has a standalone scope of its own, linked to its parent's.
    if let Some(parent) = &request.request.subagent_parent {
        if request.scope.standalone_root().is_none() {
            return Err(Error::invalid_argument(
                "a sub-agent's run goes in a standalone scope of its own",
            ));
        }
        parent.scope().validate()?;
        if parent.scope() == &request.scope {
            return Err(Error::invalid_argument(
                "a sub-agent's run cannot be its own parent",
            ));
        }
    }
    request.agent.validate()?;
    if let Some(id) = &request.request.agent_instance {
        id.validate()?;
    }
    for (key, id) in &request.request.delegate_instances {
        key.validate()?;
        id.validate()?;
    }
    if let Some(author) = &request.requested_by {
        author.validate()?;
    }
    if let Some(after) = &request.starts_after {
        after.validate()?;
    }
    request.messages.iter().try_for_each(input_message)?;
    // A client tool is offered to the model, so its name follows the model's rule; a call the
    // model wrote is stored whatever it named (`check_stored_tool_name`, the column's bound),
    // and the engine tells the model the tool does not exist.
    for tool in request.request.client_tools.iter().flatten() {
        check_tool_name(&tool.name)?;
    }
    check_json(
        "a run's request",
        &as_json("a run's request", &request.request)?,
    )
}

pub(crate) fn answer(answer: &Answer) -> Result<()> {
    answer.question_id.validate()?;
    if let AnswerKind::Reject { reason } = &answer.kind {
        check_error_text(reason)?;
    }
    check_json("a stored answer", &answer.to_stored())
}

fn tool_result(result: &ClientToolResult) -> Result<()> {
    result.tool_call_id.validate()?;
    if let Some(id) = &result.message_id {
        id.validate()?;
    }
    check_payload_text("a tool call's result", &result.content)
}

pub(crate) fn input(input: &ThreadInput) -> Result<()> {
    input.scope.validate()?;
    if input.scope.standalone_root().is_some()
        && (!input.tool_results.is_empty()
            || input
                .client_tools
                .as_ref()
                .is_some_and(|tools| !tools.is_empty()))
    {
        return Err(Error::invalid_argument(
            "standalone continuations cannot take browser tools or client tool results",
        ));
    }
    if let Some(by) = &input.by {
        by.validate()?;
    }
    input.answers.iter().try_for_each(answer)?;
    input.tool_results.iter().try_for_each(tool_result)?;
    for result in &input.subagent_results {
        result.tool_call_id.validate()?;
        message(&result.message)?;
        if let Some(error) = &result.error {
            check_error_text(error)?;
        }
    }
    input.messages.iter().try_for_each(input_message)?;
    // The screen's client tools become a queued run's (C1, C3): the same rules as a request's.
    if let Some(tools) = &input.client_tools {
        for tool in tools {
            check_tool_name(&tool.name)?;
        }
        check_json("the client tools", &as_json("the client tools", tools)?)?;
    }
    duration("the client tool timeout", input.client_tool_timeout)
}

pub(crate) fn start(start: &RunStartWrite) -> Result<()> {
    lease(&start.lease_owner, start.lease_duration)?;
    events(&start.run_started)
}

pub(crate) fn preparation(preparation: &RunPreparation) -> Result<()> {
    check_model_name(&preparation.model)?;
    check_json(
        "an agent snapshot",
        &as_json("an agent snapshot", &preparation.agent_snapshot)?,
    )?;
    messages(&preparation.hidden_messages)
}

pub(crate) fn model_call_start(call: &ModelCallStart) -> Result<()> {
    check_provider_name(&call.provider)?;
    check_model_name(&call.model)
}

pub(crate) fn model_call_finish(finish: Option<&ModelCallFinish>) -> Result<()> {
    match finish.and_then(|finish| finish.detail.as_ref()) {
        Some(detail) => check_json("a model call's detail", detail),
        None => Ok(()),
    }
}

fn new_call(call: &NewToolCall) -> Result<()> {
    call.tool_call_id.validate()?;
    check_stored_tool_name(&call.name)?;
    check_payload_text("a tool call's arguments", &call.arguments)
}

pub(crate) fn step(step: &StepWrite) -> Result<()> {
    messages(&step.messages)?;
    step.tool_calls.iter().try_for_each(new_call)?;
    events(&step.events)?;
    model_call_finish(step.model_call.as_ref())
}

/// One approval-bearing call guards the whole start batch. Otherwise a
/// sibling in the batch could be left running when its owner was stopped.
pub(crate) fn needs_owner_check(run: &RunRef, calls: &[ToolCallStart]) -> bool {
    run.scope.standalone_root().is_some()
        && calls
            .iter()
            .any(|call| call.allowed_by != stonetread_core::AllowedBy::Gate || call.retry)
}

pub(crate) fn starts(starts: &[ToolCallStart]) -> Result<()> {
    for start in starts {
        start.tool_call_id.validate()?;
        if let Some(owner) = &start.account_owner {
            owner.validate()?;
        }
        if let Some(account) = &start.account {
            check_account(account)?;
        }
    }
    Ok(())
}

fn update(update: &ToolCallUpdate) -> Result<()> {
    update.tool_call_id.validate()?;
    if let Some(owner) = &update.account_owner {
        owner.validate()?;
    }
    if let Some(account) = &update.account {
        check_account(account)?;
    }
    if let Some(error) = &update.error {
        check_error_text(error)?;
    }
    if let Some(result) = &update.result {
        message(result)?;
        if (!result.deliverables.is_empty() || result.attachments().next().is_some())
            && (result.role != stonetread_core::Role::Tool
                || result.tool_call_id.as_ref() != Some(&update.tool_call_id))
        {
            return Err(Error::invalid_argument(
                "file result belongs to a different tool call",
            ));
        }
    }
    Ok(())
}

pub(crate) fn updates(updates: &[ToolCallUpdate]) -> Result<()> {
    updates.iter().try_for_each(update)
}

fn question(question: &NewQuestion) -> Result<()> {
    question.question_id.validate()?;
    if let Some(call) = &question.tool_call_id {
        call.validate()?;
    }
    if let Some(expires_in) = question.expires_in {
        duration("a question's expiry", expires_in)?;
    }
    check_json("a question", &as_json("a question", &question.body)?)
}

/// Only the engine's `park_subagents` writes a `subagent` question (SP1).
fn not_a_sub_agents(question: &NewQuestion) -> Result<()> {
    if question.kind == QuestionKind::Subagent {
        return Err(Error::invalid_argument(format!(
            "question `{}` is a sub-agent's: only `park_subagents` writes one",
            question.question_id
        )));
    }
    Ok(())
}

pub(crate) fn post(post: &PostQuestion) -> Result<()> {
    question(&post.question)?;
    not_a_sub_agents(&post.question)?;
    message(&post.card)?;
    if let Some(result) = &post.result {
        update(result)?;
    }
    events(&post.events)
}

/// SP2: parked `delegate_task` calls only, each with its call, the call's own question id and its
/// time.
pub(crate) fn park(park: &SubagentPark) -> Result<()> {
    for new in &park.questions {
        question(new)?;
        let own_id = new
            .tool_call_id
            .as_ref()
            .is_some_and(|call| new.question_id == stonetread_core::QuestionId::for_call(call));
        if new.kind != QuestionKind::Subagent
            || !new.blocking
            || !own_id
            || new.expires_in.is_none()
        {
            return Err(Error::invalid_argument(format!(
                "question `{}` is not a parked sub-agent's: a blocking `subagent` question with \
                 a call, the call's own id and an expiry",
                new.question_id
            )));
        }
    }
    events(&park.events)
}

pub(crate) fn batches(batches: &[EventBatch]) -> Result<()> {
    for batch in batches {
        run(&batch.run)?;
        events(&batch.events)?;
    }
    Ok(())
}

pub(crate) fn compaction(compaction: &NewCompaction) -> Result<()> {
    compaction.agent.validate()?;
    check_payload_text("a summary", &compaction.summary)?;
    check_json("a summary's detail", &compaction.detail)?;
    model_call_finish(compaction.model_call.as_ref())
}

pub(crate) fn finish(finish: &RunFinish) -> Result<()> {
    if !matches!(
        finish.status,
        stonetread_core::RunStatus::Succeeded
            | stonetread_core::RunStatus::Interrupted
            | stonetread_core::RunStatus::Failed
            | stonetread_core::RunStatus::Cancelled
    ) {
        return Err(Error::invalid_argument(format!(
            "a run cannot finish with status {}",
            finish.status.as_str()
        )));
    }

    if let Some(error) = &finish.error {
        check_error_text(error.message())?;
    }
    events(&finish.events)?;
    messages(&finish.messages)?;
    updates(&finish.tool_call_updates)?;
    finish.questions.iter().try_for_each(question)?;
    finish.questions.iter().try_for_each(not_a_sub_agents)?;
    if let Some((request, response)) = &finish.summary {
        check_payload_text("a run summary's request", request)?;
        check_payload_text("a run summary's response", response)?;
    }
    model_call_finish(finish.model_call.as_ref())?;
    if let Some(state) = &finish.state {
        check_json("a thread's state", state)?;
    }
    for (id, content) in &finish.activities {
        id.validate()?;
        message_part("an activity", content, 2)?;
    }
    finish
        .observers
        .iter()
        .try_for_each(|name| observer(name))?;
    duration("the observer hold", finish.observer_hold)?;
    duration("the client tool timeout", finish.client_tool_timeout)
}

pub(crate) fn stop_observers(names: &[String]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for name in names {
        observer(name)?;
        if !name
            .strip_prefix(stonetread_core::store::STOP_OBSERVER_PREFIX)
            .is_some_and(|tail| !tail.is_empty() && !tail.starts_with("stonetread."))
            || !seen.insert(name)
        {
            return Err(Error::invalid_argument(
                "invalid or duplicate stop observer key",
            ));
        }
    }
    Ok(())
}

pub(crate) fn observer(name: &str) -> Result<()> {
    check_observer_name(name)
}

pub(crate) fn observer_failure(name: &str, error: &str, retry_in: Option<Duration>) -> Result<()> {
    observer(name)?;
    check_error_text(error)?;
    match retry_in {
        Some(retry_in) => duration("an observer's retry", retry_in),
        None => Ok(()),
    }
}

pub(crate) fn lookup(lookup: &GrantLookup) -> Result<()> {
    lookup.agent.validate()?;
    if let Some(id) = &lookup.agent_instance {
        id.validate()?;
    }
    lookup.scope.validate()?;
    if let Some(author) = &lookup.requested_by {
        author.validate()?;
    }
    if let Some(owner) = &lookup.account_owner {
        owner.validate()?;
    }
    if let Some(account) = &lookup.account {
        check_account(account)?;
    }
    stonetread_core::limits::check_grant_key(&lookup.key)
}

/// A3: what each kind of question takes. An approval or a retry takes `Approve` or `Reject`; an
/// input (a gate's input, a blocking `ask_user`) takes `Reply` or `Reject`. Anything else is
/// `INVALID_ARGUMENT`, before anything is stored.
pub(crate) fn answer_fits(kind: QuestionKind, answer: &Answer) -> Result<()> {
    // A client tool question takes a result, not an answer (A8, checked before this).
    let fits = !matches!(
        (kind, &answer.kind),
        (
            QuestionKind::Approval | QuestionKind::Retry,
            AnswerKind::Reply(_)
        ) | (QuestionKind::Input, AnswerKind::Approve)
    );
    if fits {
        Ok(())
    } else {
        let given = match &answer.kind {
            AnswerKind::Approve => "an approval",
            AnswerKind::Reject { .. } => "a refusal",
            AnswerKind::Reply(_) => "a reply",
        };
        Err(Error::invalid_argument(format!(
            "question `{}` is {} question and takes no {given}",
            answer.question_id,
            match kind {
                QuestionKind::Approval => "an approval",
                QuestionKind::Retry => "a retry",
                QuestionKind::Input => "an input",
                QuestionKind::ClientTool => "a client tool",
                QuestionKind::Subagent => "a sub-agent",
            }
        )))
    }
}

// A host may direct a foreground command to a different display room. Require
// the authenticated launcher and logical lead pinned by the originating call.
// Private turn journals never use this exception to their parent-scope fence.
fn foreground_writer(team: &stonetread_core::TeamRecord, run: &stonetread_core::RunRecord) -> bool {
    match run.scope.conversation_id() {
        Some(thread) if thread == &team.thread => return true,
        // Only an explicitly bound foreground launch can cross from a private
        // journal into a room. It may never mutate a pre-existing team.
        None if team.version != 0 => return false,
        _ => {}
    }
    let Some(by) = run.requested_by.as_ref() else {
        return false;
    };
    let Some(lead) = run
        .agent_snapshot
        .as_ref()
        .and_then(|a| a.background_agent.as_ref())
    else {
        return false;
    };
    let Some(origin) = team.state.get("origin") else {
        return false;
    };
    let Ok(source) = serde_json::from_value::<stonetread_core::RunRef>(origin["run"].clone())
    else {
        return false;
    };
    run.request.subagent_parent.is_none()
        && run.request.dispatch_id.is_none()
        && team.state["by"]["id"].as_str() == Some(by.id())
        && origin["agent_instance"].as_str()
            == run
                .request
                .agent_instance
                .as_ref()
                .map(stonetread_core::AgentInstanceId::as_str)
        && origin["launcher"].as_str() == Some(run.agent.as_str())
        && origin["lead"].as_str() == Some(lead.as_str())
        && source.scope == run.scope
        && (team.version != 0 || source.run_id == run.run_id)
}

pub(crate) enum TeamWrite {
    Change,
    Replay,
    Bind(stonetread_core::ToolCallId),
}

/// A late command from an old owner cannot create work after a thread-wide stop.
/// The caller holds the conversation lock through the team write and event plan.
pub(crate) fn team_writer(
    team: &stonetread_core::TeamRecord,
    run: Option<&stonetread_core::RunRecord>,
    attempt: u32,
    now: time::UtcDateTime,
) -> Result<TeamWrite> {
    if let Some(writer) = run.filter(|r| {
        let belongs = match &r.request.team {
            None => foreground_writer(team, r),
            Some(link) => {
                team.version != 0
                    && link.root == team.root
                    && link.thread == team.thread
                    && r.scope
                        .standalone_root()
                        .is_some_and(|id| id.as_str() == link.instance)
            }
        };
        belongs
            && r.status == stonetread_core::RunStatus::Running
            && r.attempt == attempt
            && !r.lease_handed_over
            && r.cancel_requested_at.is_none()
            && r.lease_until.is_some_and(|until| until > now)
    }) {
        if team.version != 0 || team.state.get("origin").is_none() {
            return Ok(TeamWrite::Change);
        }
        let call = team.state["origin"]["call"]
            .as_str()
            .ok_or_else(|| Error::invalid_argument("missing launch identity"))?;
        let call = stonetread_core::ToolCallId::parse(call)?;
        match writer.request.task_roots.get(&call) {
            None => Ok(TeamWrite::Bind(call)),
            Some(root) if root == &team.root => Ok(TeamWrite::Replay),
            Some(_) => Err(Error::invalid_argument(
                "background call already reserved another task",
            )),
        }
    } else {
        let expired = stonetread_core::store::ExpiredTeamLease;
        let error = Error::invalid_argument(expired.to_string());
        Err(
            if run.is_some_and(|r| r.lease_until.is_some_and(|end| end <= now)) {
                error.with_source(expired)
            } else {
                error
            },
        )
    }
}
