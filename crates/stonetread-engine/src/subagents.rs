//! Sub-agents (subagents.md): the `delegate_task` tool a run offers for its agent's sub-agents, the
//! `subagent` questions its calls are parked with, the child runs they admit, the stop of the
//! children nobody waits for any more, what the run that carries a parent on tells its stream,
//! and the internal observer that delivers a finished child's result to its parent.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;
use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use stonetread_core::{
    Agent, AgentKey, Answer, AnswerKind, Author, CallOrigin, CancelTarget,
    DEFAULT_TOOL_RESULT_LIMIT, Error, ErrorCode, ExecutionScope, FinishedRun, Message, MessageId,
    MessageQuery, NewRun, ObserverError, Outcome, QuestionId, QuestionKind, QuestionQuery,
    QuestionRecord, QuestionStatus, Result, Role, RunEvent, RunFinishedHandler, RunId, RunQuery,
    RunRecord, RunRef, RunStatus, StoredRunRequest, SubagentContext, SubagentEnd, SubagentParent,
    SubagentResult, SubagentSnapshot, SubagentTask, ThreadMoment, ToolCallId, ToolCallQuery,
    ToolCallStatus, ToolSpec,
};

use crate::body::{OwnedRun, Ownership, StoreReads};
use crate::context::name_of;
use crate::engine::Inner;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{
    COMPACTION_PREFIX, EMPTY_TASK, SUBAGENT_BACKGROUND_PREFIX, SUBAGENT_EXPIRED,
    SUBAGENT_NO_ANSWER, SUBAGENT_STOPPED, delegate_description, delegate_line, subagent_failed,
    subagent_not_started, unknown_subagent,
};
use crate::tools::Exec;

/// The name of the tool that hands a task to a sub-agent.
pub(crate) const DELEGATE: &str = stonetread_core::DELEGATE_TOOL_NAME;

pub(crate) use stonetread_core::store::SUBAGENT_OBSERVER as OBSERVER;

/// Observer names that start with this are the engine's; an application cannot register one.
pub(crate) const OBSERVER_PREFIX: &str = "stonetread.";

/// Apply a single question batch. Retry decisions protect uncertain effects
/// and never count as a refusal of a new action.
pub(crate) fn question_limit(previous: u8, questions: &[QuestionRecord]) -> u8 {
    let mut refused = previous;
    for question in questions
        .iter()
        .filter(|q| q.gates_call && matches!(q.kind, QuestionKind::Approval | QuestionKind::Input))
    {
        match question.status {
            QuestionStatus::Expired => refused = 3,
            QuestionStatus::Answered => {
                let answer = question.answer.as_ref().and_then(|value| {
                    Answer::from_stored(question.question_id.clone(), value.clone()).ok()
                });
                match answer.map(|a| a.kind) {
                    Some(AnswerKind::Approve | AnswerKind::Reply(_)) => return 0,
                    Some(AnswerKind::Reject { .. }) => refused = refused.saturating_add(1),
                    None => refused = 3,
                }
            }
            QuestionStatus::Pending | QuestionStatus::Cancelled => {}
        }
    }
    refused.min(3)
}

/// Verify the immutable admission link and the parent's live wait, even if
/// the expiry sweep has not yet visited this conversation.
async fn parent_question(
    store: &StoreReads,
    record: &RunRecord,
    parent: &SubagentParent,
) -> Result<QuestionRecord> {
    let questions = store
        .questions(
            &QuestionQuery::new(parent.scope())
                .kind(QuestionKind::Subagent)
                .run(parent.run_id().clone())
                .ids([parent.question_id().clone()]),
        )
        .await?;
    let now = store.now().await?;
    questions
        .into_iter()
        .find(|q| {
            q.status == QuestionStatus::Pending
                && q.expires_at.is_some_and(|end| end > now)
                && q.body.requested_by == record.requested_by
                && q.tool_call_id.as_ref() == Some(parent.tool_call_id())
                && q.body.subagent.as_ref().is_some_and(|task| {
                    Some(&task.run_id) == record.scope.standalone_root()
                        && task.agent == record.agent
                })
        })
        .ok_or_else(|| Error::question_not_pending(parent.question_id()))
}

/// The parent can stop or time out while an application gate is rechecking
/// an approval. Never start a new batch of tools for a closed delegation.
pub(crate) async fn guard(live: &Live) -> Result<(), Exit> {
    let record = &live.owned.record;
    let Some(parent) = &record.request.subagent_parent else {
        return Ok(());
    };
    match read(|| parent_question(live.store(), record, parent)).await {
        Ok(_) => Ok(()),
        Err(Exit::Failed(error)) if error.code() == ErrorCode::QuestionNotPending => {
            Err(Exit::Cancelled)
        }
        Err(exit) => Err(exit),
    }
}

/// The root of a child journal is stable even when a new run carries the
/// answer. Only the original parked parent question defines its deadline.
pub(crate) async fn approval_context(
    inner: &Inner,
    record: &RunRecord,
    parent: &SubagentParent,
) -> Result<crate::run_loop::ApprovalContext> {
    let store = StoreReads::new(inner.store.clone());
    let parked = parent_question(&store, record, parent).await?;
    let mut origin = CallOrigin::direct(parent.scope(), &parked.agent);
    origin.subagent = record.scope.standalone_root().cloned();
    origin.path.push(record.agent.clone());
    let deadline_ms = parked
        .expires_at
        .map(|at| i64::try_from(at.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX));
    let ask = parent.allows_questions() && inner.delegated_approvals && deadline_ms.is_some();
    let limit_hit = if ask && record.continues.is_some() {
        // One child per journal. RD3 orders its questions by creation, so a
        // step's decisions remain together even when the answers raced.
        let questions = store
            .questions(&QuestionQuery::new(&record.scope).blocking(true))
            .await?;
        questions
            .chunk_by(|a, b| a.run_id == b.run_id)
            .fold(0, question_limit)
            >= 3
    } else {
        false
    };
    Ok(crate::run_loop::ApprovalContext {
        origin,
        ask,
        deadline_ms,
        limit_hit,
        ..crate::run_loop::ApprovalContext::default()
    })
}

pub(crate) fn approvals_enabled(owned: &OwnedRun) -> bool {
    owned
        .engine
        .upgrade()
        .is_some_and(|inner| inner.delegated_approvals)
}

/// Pin target permissions and timeouts. A sub-agent's run cannot delegate
/// again (subagents.md "깊이").
pub(crate) fn snapshots(agent: &Agent, owned: &OwnedRun) -> Vec<SubagentSnapshot> {
    if owned.record.request.subagent_parent.is_some() {
        return Vec::new();
    }
    let default = owned.settings.limits.subagent_timeout;
    let enabled = approvals_enabled(owned);
    agent
        .subagents()
        .iter()
        .map(|subagent| SubagentSnapshot {
            key: subagent.key.clone(),
            description: subagent.description.clone(),
            timeout_ms: u64::try_from(subagent.timeout.unwrap_or(default).as_millis())
                .unwrap_or(u64::MAX),
            context: subagent.context,
            refuse_questions: subagent.refuse_questions || !enabled,
        })
        .collect()
}

/// The `delegate_task` tool for these sub-agents (subagents.md "모델이 받는 도구").
pub(crate) fn delegate_spec(subagents: &[SubagentSnapshot]) -> ToolSpec {
    let can_ask = subagents.iter().any(|subagent| !subagent.refuse_questions);
    let mut description = delegate_description(can_ask);
    for subagent in subagents {
        description.push('\n');
        description.push_str(&delegate_line(subagent.key.as_str(), &subagent.description));
        if can_ask && subagent.refuse_questions {
            description.push_str(" (Cannot request approval.)");
        }
    }
    ToolSpec::builder(DELEGATE)
        .description(description)
        .parameters(delegate_parameters(subagents))
        .build()
}

/// The JSON Schema of `delegate_task`'s arguments: the sub-agent, one of `subagents`, and the task.
fn delegate_parameters(subagents: &[SubagentSnapshot]) -> Value {
    let keys: Vec<&str> = subagents
        .iter()
        .map(|subagent| subagent.key.as_str())
        .collect();
    json!({
        "type": "object",
        "properties": {
            "agent": { "type": "string", "enum": keys },
            "task": { "type": "string" }
        },
        "required": ["agent", "task"],
        "additionalProperties": false
    })
}

/// A `delegate_task` call's arguments against the tool's declared schema, as any tool's are checked
/// (subagents.md step 2). `Err`: the sentence of its failed result. A string `agent` that names
/// none of the sub-agents gets the sentence that lists them, more use to the model than the
/// schema's `enum` failure.
pub(crate) fn check_arguments(live: &Live, args: &Value) -> std::result::Result<(), String> {
    let schema = delegate_parameters(&live.snapshot.subagents);
    let Err(error) = stonetread_core::limits::check_schema_value(&schema, args) else {
        return Ok(());
    };
    if let Some(agent) = args["agent"].as_str()
        && !live
            .snapshot
            .subagents
            .iter()
            .any(|subagent| subagent.key.as_str() == agent)
    {
        return Err(unknown_subagent(agent, &known_keys(live)));
    }
    Err(crate::sentences::invalid_arguments(error.message()))
}

fn known_keys(live: &Live) -> Vec<&str> {
    live.snapshot
        .subagents
        .iter()
        .map(|subagent| subagent.key.as_str())
        .collect()
}

/// The child run of a `delegate_task` call: `sub-` and the first 32 hex digits of the SHA-256 of the
/// parent's scope, the run that made the call and the call (subagents.md "범위와 ID"). The same
/// call always gives the same child.
pub(crate) fn child_run_id(scope: &ExecutionScope, run: &RunId, call: &ToolCallId) -> RunId {
    let mut hash = Sha256::new();
    for part in [scope.storage_key().as_ref(), run.as_str(), call.as_str()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut id = String::from("sub-");
    for byte in &hash.finalize()[..16] {
        let _ = write!(id, "{byte:02x}");
    }
    RunId::from(id)
}

/// The child's own scope and run.
fn child_ref(child: &RunId) -> RunRef {
    RunRef {
        scope: ExecutionScope::standalone(child),
        run_id: child.clone(),
    }
}

/// A `delegate_task` call its gate let through, with the sub-agent it names and the task.
pub(crate) struct Delegation {
    pub(crate) exec: Exec,
    pub(crate) subagent: SubagentSnapshot,
    pub(crate) task: String,
}

/// The sub-agent and the task a `delegate_task` call names; `Err`: the sentence of its failed result.
pub(crate) fn named(
    live: &Live,
    args: &Value,
) -> std::result::Result<(SubagentSnapshot, String), String> {
    let agent = args["agent"].as_str().unwrap_or_default();
    let Some(subagent) = live
        .snapshot
        .subagents
        .iter()
        .find(|subagent| subagent.key.as_str() == agent)
    else {
        return Err(unknown_subagent(agent, &known_keys(live)));
    };
    let task = args["task"].as_str().unwrap_or_default();
    if task.trim().is_empty() {
        return Err(EMPTY_TASK.to_owned());
    }
    Ok((subagent.clone(), task.to_owned()))
}

/// A child to admit.
struct Child {
    call: ToolCallId,
    run: RunId,
    subagent: SubagentSnapshot,
    task: String,
    /// Where the `delegate_task` call's assistant message is in the thread.
    seq: u64,
}

/// Parks the step's `delegate_task` calls in one write (core SP1) with `SUBAGENT_STARTED` for each,
/// then admits their children (subagents.md steps 3 and 4).
pub(crate) async fn park(live: &mut Live, delegations: Vec<Delegation>) -> Result<(), Exit> {
    if delegations.is_empty() {
        return Ok(());
    }
    let scope = live.owned.record.scope.clone();
    let run_id = live.owned.record.run_id.clone();
    let made = made_by(live).await?;
    let mut questions = Vec::new();
    let mut events = Vec::new();
    let mut children = Vec::new();
    for delegation in delegations {
        let Some((message, seq)) = made.get(&delegation.exec.key).cloned() else {
            return Err(Exit::Failed(Error::internal(format!(
                "the message of the call `{}` was not found",
                delegation.exec.key
            ))));
        };
        let child = child_run_id(&scope, &run_id, &delegation.exec.key);
        let subagent = &delegation.subagent;
        questions.push(crate::questions::subagent(
            &delegation.exec.shown(),
            SubagentTask {
                agent: subagent.key.clone(),
                run_id: child.clone(),
                description: subagent.description.clone(),
                message: message.clone(),
                steps: live.progress.counted_steps(),
            },
            delegation.exec.requested_by.as_ref(),
            subagent.timeout(),
        ));
        events.push(RunEvent::SubagentStarted {
            run: child.clone(),
            agent: subagent.key.clone(),
            name: subagent.key.to_string(),
            description: subagent.description.clone(),
            tool_call: delegation.exec.key.clone(),
            message,
        });
        children.push(Child {
            call: delegation.exec.key,
            run: child,
            subagent: delegation.subagent,
            task: delegation.task,
            seq,
        });
    }
    live.owned.port.park_subagents(questions, events).await?;
    live.delegation.delegated = true;
    live.delegation.parked.extend(
        children
            .iter()
            .map(|child| (child.run.clone(), child.subagent.key.clone())),
    );
    admit(live, children).await
}

/// The run's assistant messages, by the calls they made: the message's id and place.
async fn made_by(live: &Live) -> Result<HashMap<ToolCallId, (MessageId, u64)>, Exit> {
    let record = &live.owned.record;
    let query = MessageQuery::new(&record.scope)
        .run(record.run_id.clone())
        .roles([Role::Assistant]);
    Ok(read(|| live.store().messages(&query))
        .await?
        .into_iter()
        .flat_map(|stored| {
            let (id, seq) = (stored.message.id.clone(), stored.seq);
            stored
                .message
                .tool_calls
                .into_iter()
                .map(move |call| (call.id, (id.clone(), seq)))
        })
        .collect())
}

/// At a takeover: whether this run parked `delegate_task` calls, and the children of those still
/// waiting admitted again (subagents.md "죽었을 때": "세워 둔 호출마다 자식을 다시 접수하고").
/// A child that exists is not admitted again.
pub(crate) async fn resume(live: &mut Live) -> Result<(), Exit> {
    let record = &live.owned.record;
    let query = QuestionQuery::new(&record.scope)
        .kind(QuestionKind::Subagent)
        .run(record.run_id.clone());
    let questions = read(|| live.store().questions(&query)).await?;
    if questions.is_empty() {
        return Ok(());
    }
    live.delegation.delegated = true;
    let waiting: Vec<&QuestionRecord> = questions
        .iter()
        .filter(|question| question.status == QuestionStatus::Pending)
        .collect();
    if waiting.is_empty() {
        return Ok(());
    }
    let made = made_by(live).await?;
    let mut children = Vec::new();
    for question in waiting {
        let (Some(call), Some(task)) = (&question.tool_call_id, &question.body.subagent) else {
            continue;
        };
        // The snapshot's sub-agent, as the call was parked with it.
        let pinned = live
            .owned
            .record
            .agent_snapshot
            .as_ref()
            .unwrap_or(&live.snapshot);
        let Some(subagent) = pinned
            .subagents
            .iter()
            .find(|subagent| subagent.key == task.agent)
        else {
            continue;
        };
        let Some((_, seq)) = made.get(call) else {
            continue;
        };
        let arguments = question.body.arguments.as_deref().unwrap_or_default();
        let task_text = crate::tools::parse_arguments(arguments)
            .ok()
            .and_then(|args| args["task"].as_str().map(str::to_owned))
            .unwrap_or_default();
        children.push(Child {
            call: call.clone(),
            run: task.run_id.clone(),
            subagent: subagent.clone(),
            task: task_text,
            seq: *seq,
        });
    }
    admit(live, children).await
}

/// Admits each child that is not there yet and offers it to this process's queue. A child
/// whose question was closed meanwhile (a stop that came before it existed) is stopped. A child
/// that cannot be admitted for a reason other than the store's failure fails its call at once
/// (subagents.md "접수하지 못할 때").
async fn admit(live: &Live, children: Vec<Child>) -> Result<(), Exit> {
    if children.is_empty() {
        return Ok(());
    }
    let Some(inner) = live.owned.engine.upgrade() else {
        return Err(Exit::Lost);
    };
    let scope = live.owned.record.scope.clone();
    let mut backgrounds: HashMap<u64, Option<String>> = HashMap::new();
    let open = |child: &Child| {
        let question = QuestionQuery::new(&scope).ids([QuestionId::for_call(&child.call)]);
        async move {
            Ok::<_, Exit>(
                read(|| live.store().questions(&question))
                    .await?
                    .iter()
                    .any(|question| question.status == QuestionStatus::Pending),
            )
        }
    };
    for child in children {
        // A call closed before its child exists (the thread archived, the parent stopped)
        // makes none.
        if !open(&child).await? {
            continue;
        }
        let run = child_ref(&child.run);
        if read(|| live.store().run(&run)).await?.is_none() {
            match admit_one(live, &inner, &child, &mut backgrounds).await {
                Ok(()) => {}
                Err(Exit::Failed(error)) => {
                    tracing::warn!(%error, run = %child.run, "a sub-agent's run could not be admitted; its call fails");
                    not_admitted(live, &inner, &child, &error).await;
                    continue;
                }
                Err(exit) => return Err(exit),
            }
        }
        if !open(&child).await? {
            stop_child(&inner, &child.run).await;
        }
    }
    Ok(())
}

/// Admits one child that is not there yet.
async fn admit_one(
    live: &Live,
    inner: &Arc<Inner>,
    child: &Child,
    backgrounds: &mut HashMap<u64, Option<String>>,
) -> Result<(), Exit> {
    let scope = &live.owned.record.scope;
    let background = if child.subagent.context == SubagentContext::Conversation {
        if let Entry::Vacant(entry) = backgrounds.entry(child.seq) {
            let text = read(|| {
                background(
                    live.store(),
                    scope,
                    live.key(),
                    &live.owned.record.run_id,
                    live.progress.boundary(),
                    child.seq,
                )
            })
            .await?;
            entry.insert(text);
        }
        backgrounds.get(&child.seq).cloned().flatten()
    } else {
        None
    };
    let new = child_request(live, child, background);
    let plan = |moment: &ThreadMoment| inner.translator.news(moment);
    let requested = read(|| inner.store.request_run(new.clone(), &plan)).await?;
    let replayed = requested.how == stonetread_core::RequestOutcome::Existing;
    if let Err(error) = crate::queue::admitted_handle(inner, requested.run, replayed).await {
        tracing::warn!(%error, run = %child.run, "a sub-agent's run could not be started now");
    }
    Ok(())
}

/// A child that could not be admitted: its call fails with the reason, delivered as a finished
/// child's result is. A delivery that fails leaves the question to its expiry.
async fn not_admitted(live: &Live, inner: &Arc<Inner>, child: &Child, error: &Error) {
    let record = &live.owned.record;
    let parent = SubagentParent::new(
        record.scope.clone(),
        record.run_id.clone(),
        child.call.clone(),
        child.subagent.context,
    );
    let content = crate::limits::tool_result(
        subagent_not_started(error.message()),
        live.snapshot.context_policy.tool_result_limit,
    );
    let end = End {
        status: ToolCallStatus::Failed,
        content,
    };
    let author = live.author.clone();
    if let Err(error) =
        write_end(inner, &parent, &child.subagent.key, &child.run, author, end).await
    {
        tracing::warn!(%error, run = %child.run, "a sub-agent that could not be admitted could not fail its call; it expires");
    }
}

/// The child's request: the background in `Conversation` mode, then the task from the parent
/// agent; the parent's requester exactly; the parent marked (subagents.md "입력", "자식의 문맥").
fn child_request(live: &Live, child: &Child, background: Option<String>) -> NewRun {
    let record = &live.owned.record;
    let mut messages = Vec::new();
    if let Some(text) = background {
        messages.push(Message::developer(text).id("background"));
    }
    messages.push(
        Message::user(child.task.clone())
            .id("task")
            .author(live.author.clone()),
    );
    NewRun {
        scope: ExecutionScope::standalone(&child.run),
        run_id: child.run.clone(),
        run_id_given: true,
        agent: child.subagent.key.clone(),
        requested_by: record.requested_by.clone(),
        messages,
        request: StoredRunRequest {
            agent_instance: record
                .request
                .delegate_instances
                .get(&child.subagent.key)
                .cloned(),
            delegate_instances: record.request.delegate_instances.clone(),
            requested_by_name: record.request.requested_by_name.clone(),
            subagent_parent: Some(
                SubagentParent::new(
                    record.scope.clone(),
                    record.run_id.clone(),
                    child.call.clone(),
                    child.subagent.context,
                )
                .with_questions(!child.subagent.refuse_questions),
            ),
            ..StoredRunRequest::default()
        },
        starts_after: None,
    }
}

/// The parent's conversation as the background of a `Conversation` child: the parent agent's
/// compaction summary and the person message it kept, then every message it reads before the
/// `delegate_task` call's message (`before`) that a person or an agent wrote with words, as
/// `[name] text`. Files are never inherited. `None` when there is nothing to copy.
/// Read from stored rows only, so a child admitted again gets the same request.
async fn background(
    store: &StoreReads,
    scope: &ExecutionScope,
    agent: &AgentKey,
    run: &RunId,
    boundary: u64,
    before: u64,
) -> Result<Option<String>> {
    let copied = |message: &Message| {
        matches!(message.role, Role::User | Role::Assistant)
            && message.visible
            && !message.incomplete
            && message.is_read_by(agent)
            && !message.content.trim().is_empty()
    };
    let entry = |message: &Message| format!("[{}] {}", name_of(message), message.content);
    let compaction = store.latest_compaction(scope, agent).await?;
    let mut entries = Vec::new();
    let mut after = 0;
    if let Some(compaction) = &compaction {
        after = compaction.through_seq.min(before.saturating_sub(1));
        entries.push(format!("{COMPACTION_PREFIX}{}", compaction.summary));
    }
    let mut messages = if before > after + 1 {
        store
            .messages(
                &MessageQuery::new(scope)
                    .after_seq(after)
                    .through_seq(before - 1)
                    .context_for(agent.clone()),
            )
            .await?
    } else {
        Vec::new()
    };
    // Match read_window: input appended while the parent model was responding is for
    // a later step. The parent's own earlier steps can lie past its input boundary.
    messages.retain(|stored| stored.seq <= boundary || stored.run_id.as_ref() == Some(run));
    if compaction.is_some()
        && !messages.iter().any(|stored| {
            stored.seq <= boundary
                && stored.message.role == Role::User
                && stored.message.visible
                && stored.message.is_read_by(agent)
        })
    {
        // As a step reads it: the newest person message, when the summary covers it.
        let kept = store
            .messages(
                &MessageQuery::new(scope)
                    .through_seq(after.min(boundary))
                    .roles([Role::User])
                    .visible_only(),
            )
            .await?
            .into_iter()
            .rfind(|stored| stored.message.is_read_by(agent));
        if let Some(kept) = kept.filter(|kept| copied(&kept.message)) {
            entries.push(entry(&kept.message));
        }
    }
    entries.extend(
        messages
            .iter()
            .filter(|stored| copied(&stored.message))
            .map(|stored| entry(&stored.message)),
    );
    Ok((!entries.is_empty())
        .then(|| format!("{SUBAGENT_BACKGROUND_PREFIX}{}", entries.join("\n\n"))))
}

/// Asks a child to stop. One that is gone or already finished is left as it is.
pub(crate) async fn stop_child(inner: &Arc<Inner>, child: &RunId) {
    match inner
        .questions
        .cancel(CancelTarget::Run(child_ref(child)))
        .await
    {
        Ok(outcome) => {
            crate::engine::stopped(inner, &outcome);
            inner
                .observers
                .deliver_cancelled_children(&outcome.cancelled)
                .await;
        }
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::RunNotFound | ErrorCode::ThreadNotFound | ErrorCode::ThreadDeleted
            ) => {}
        Err(error) => {
            tracing::warn!(%error, run = %child, "a sub-agent's run could not be asked to stop");
        }
    }
}

/// Whose children a stop reaches (subagents.md "부모의 중지").
#[derive(Debug, Clone, Copy)]
pub(crate) enum Stopped<'a> {
    /// A run that ended `failed` or `cancelled`: its own questions, which its finish closed
    /// (core F6).
    Ended(&'a RunRef),
    /// `cancel(run)`: the questions of the run (a merged run stands for the run it was merged
    /// into), of the run it continues and of the runs that continue it, as the stop reaches
    /// them (core X1).
    Run(&'a RunRef),
    /// `cancel_thread`, `archive_thread`, a plan's stop: the thread's questions.
    Thread(&'a ExecutionScope),
}

impl Stopped<'_> {
    fn scope(&self) -> &ExecutionScope {
        match self {
            Self::Ended(run) | Self::Run(run) => &run.scope,
            Self::Thread(scope) => scope,
        }
    }
}

/// How many of the target's `subagent` questions closed before a stop it looks at, the newest
/// first (subagents.md "부모의 중지").
const STOPPED_LOOKED_AT: usize = 64;

/// Stops every child of the target that has not ended (subagents.md "부모의 중지"): the children
/// of the `subagent` questions among `closed` (this stop closed them), and those of the target's
/// `subagent` questions that were `cancelled` or `expired` before, at most the newest 64, whose
/// child can still be running, waiting for approval or continuing. So a stop is idempotent for the children: one whose
/// follow-up was lost (the process died, a read or a child's stop failed) reaches them when it is
/// made again, and a child that ended is left alone. A read that fails is made again with the
/// engine's waits; still failing, the children run on (logged) until a stop reaches them.
pub(crate) async fn stop_children(inner: &Arc<Inner>, target: Stopped<'_>, closed: &[QuestionId]) {
    match children_to_stop(inner, target, closed).await {
        Ok(children) => {
            for child in children {
                stop_child(inner, &child).await;
            }
        }
        Err(error) => {
            tracing::warn!(%error, ?target, "the sub-agents a stop reaches could not be read; they run on until a stop reaches them");
        }
    }
}

/// The children [`stop_children`] stops.
async fn children_to_stop(
    inner: &Arc<Inner>,
    target: Stopped<'_>,
    closed: &[QuestionId],
) -> Result<Vec<RunId>> {
    let scope = target.scope();
    let mut query = QuestionQuery::new(scope).kind(QuestionKind::Subagent);
    if let Stopped::Ended(run) = target {
        query = query.run(run.run_id.clone());
    }
    let questions = retried(|| inner.store.questions(&query)).await?;
    if questions.is_empty() {
        return Ok(Vec::new());
    }
    let runs = match target {
        Stopped::Ended(run) => Some(vec![run.run_id.clone()]),
        Stopped::Run(run) => Some(reached_by_stop(inner, run, &questions).await?),
        Stopped::Thread(_) => None,
    };
    let (fresh, mut earlier): (Vec<QuestionRecord>, Vec<QuestionRecord>) = questions
        .into_iter()
        .filter(|question| {
            closed.contains(&question.question_id)
                || (matches!(
                    question.status,
                    QuestionStatus::Cancelled | QuestionStatus::Expired
                ) && runs
                    .as_ref()
                    .is_none_or(|runs| runs.contains(&question.run_id)))
        })
        .partition(|question| closed.contains(&question.question_id));
    let mut children = children_of(scope, &fresh);
    earlier.sort_by_key(|question| std::cmp::Reverse(question.created_at));
    earlier.truncate(STOPPED_LOOKED_AT);
    for child in children_of(scope, &earlier) {
        let run = child_ref(&child);
        match retried(|| inner.store.run(&run)).await {
            Ok(Some(record))
                if matches!(
                    record.status,
                    RunStatus::Queued | RunStatus::Running | RunStatus::Interrupted
                ) =>
            {
                children.push(child);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, run = %child, "a sub-agent's run could not be read; it runs on until a stop reaches it");
            }
        }
    }
    Ok(children)
}

/// The runs `cancel(run)` reaches (core X1): the run, or the run a merged run was merged into,
/// the run it continues and the runs that continue it.
async fn reached_by_stop(
    inner: &Arc<Inner>,
    run: &RunRef,
    questions: &[QuestionRecord],
) -> Result<Vec<RunId>> {
    // A standalone root's stop applies to its entire scope, however many continuations.
    if run.is_standalone_root() {
        return Ok(questions.iter().map(|q| q.run_id.clone()).collect());
    }
    let mut target = run.clone();
    // A chain of merges is short; the bound only guards against a store that loops.
    for _ in 0..64 {
        let Some(record) = retried(|| inner.store.run(&target)).await? else {
            return Ok(vec![target.run_id]);
        };
        if record.status == RunStatus::Merged
            && let Some(into) = record.merged_into.clone()
        {
            target.run_id = into;
            continue;
        }
        let query = RunQuery::new(&target.scope).agent(record.agent.clone());
        let mut runs = vec![target.run_id.clone()];
        runs.extend(record.continues.clone());
        let records = retried(|| inner.store.runs(&query)).await?;
        runs.extend(
            records
                .iter()
                .filter(|run| run.continues.as_ref() == Some(&target.run_id))
                .map(|run| run.run_id.clone()),
        );
        let delegated: std::collections::HashSet<_> = questions.iter().map(|q| &q.run_id).collect();
        let links = records.iter().filter_map(|run| {
            let asking = run.continues.as_ref()?;
            delegated
                .contains(asking)
                .then(|| (asking.clone(), run.run_id.clone()))
        });
        // The immediate continuations above include the chain's first link.
        let chain = stonetread_core::store::delegation_chain(&target.run_id, links);
        runs.extend(chain.into_iter().skip(1));
        return Ok(runs);
    }
    Err(Error::store("a run's merges do not end"))
}

/// A read outside a run: made again while it fails with `STORE_FAILED`, with the waits of the
/// writer's retries.
async fn retried<T, F, Fut>(call: F) -> Result<T>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut waits = crate::settings::WRITE_RETRY_WAITS.iter();
    loop {
        match call().await {
            Err(error) if error.code() == ErrorCode::StoreFailed => {
                let Some(wait) = waits.next() else {
                    return Err(error);
                };
                tokio::time::sleep(*wait).await;
            }
            done => return done,
        }
    }
}

/// The children of a thread's pending `subagent` questions, read before the thread is archived
/// or deleted.
pub(crate) async fn waiting_children(inner: &Arc<Inner>, scope: &ExecutionScope) -> Vec<RunId> {
    let query = QuestionQuery::new(scope)
        .kind(QuestionKind::Subagent)
        .status(QuestionStatus::Pending);
    match inner.store.questions(&query).await {
        Ok(questions) => children_of(scope, &questions),
        Err(error) => {
            tracing::warn!(%error, "the thread's sub-agents could not be read; they run on");
            Vec::new()
        }
    }
}

fn children_of(scope: &ExecutionScope, questions: &[QuestionRecord]) -> Vec<RunId> {
    questions
        .iter()
        .filter(|question| question.kind == QuestionKind::Subagent)
        .filter_map(|question| {
            let call = question.tool_call_id.as_ref()?;
            Some(child_run_id(scope, &question.run_id, call))
        })
        .collect()
}

/// The events that announce a sub-agent again and tell how it ended, as the run that carries
/// its parent on writes them before the call's result (subagents.md step 9).
pub(crate) fn told(task: &SubagentTask, call: &ToolCallId, end: SubagentEnd) -> [RunEvent; 2] {
    [
        RunEvent::SubagentStarted {
            run: task.run_id.clone(),
            agent: task.agent.clone(),
            name: task.agent.to_string(),
            description: task.description.clone(),
            tool_call: call.clone(),
            message: task.message.clone(),
        },
        RunEvent::SubagentFinished {
            run: task.run_id.clone(),
            agent: task.agent.clone(),
            end,
        },
    ]
}

/// The end of an expired sub-agent (`SUBAGENT_ERROR` with code `EXPIRED`).
pub(crate) fn expired() -> SubagentEnd {
    SubagentEnd::Expired {
        message: SUBAGENT_EXPIRED.to_owned(),
    }
}

/// The run that carries a parent on after its sub-agents reads their results: it inherits the
/// asking run's steps (subagents.md "단계 한도"), and announces each sub-agent whose result came
/// again, with how it ended and its call's result, in one write. Only the first run made to
/// continue the asking run reads them; a later one (the reader of an answer to a question that
/// did not wait, say) neither inherits nor announces. A taken-over run does not announce what
/// its earlier attempt did.
pub(crate) async fn carry(live: &mut Live) -> Result<(), Exit> {
    let Some(questions) = carried(live).await? else {
        return Ok(());
    };
    live.progress.inherited_steps = questions
        .iter()
        .filter_map(|question| question.body.subagent.as_ref())
        .map(|task| task.steps)
        .max()
        .unwrap_or_default();
    announce(live, &questions).await
}

/// The `subagent` questions of the run this run carries on, when this run is the first made to
/// continue it; `None` for any other run.
async fn carried(live: &Live) -> Result<Option<Vec<QuestionRecord>>, Exit> {
    let Some(asking) = live.owned.record.continues.clone() else {
        return Ok(None);
    };
    let scope = live.owned.record.scope.clone();
    let query = QuestionQuery::new(&scope)
        .kind(QuestionKind::Subagent)
        .run(asking.clone());
    let questions = read(|| live.store().questions(&query)).await?;
    if questions.is_empty() {
        return Ok(None);
    }
    let first = read(|| live.store().first_continuation(&scope, live.key(), &asking)).await?;
    Ok((first.as_ref() == Some(&live.owned.record.run_id)).then_some(questions))
}

/// Announces each sub-agent whose result came, with how it ended and its call's result.
async fn announce(live: &mut Live, questions: &[QuestionRecord]) -> Result<(), Exit> {
    let scope = live.owned.record.scope.clone();
    let told_before: &[RunId] = match &live.owned.ownership {
        Ownership::TakenOver(so_far) => &so_far.told_subagents,
        Ownership::Started => &[],
    };
    let answered: Vec<(&ToolCallId, &SubagentTask)> = questions
        .iter()
        .filter(|question| question.status == QuestionStatus::Answered)
        .filter_map(|question| {
            Some((
                question.tool_call_id.as_ref()?,
                question.body.subagent.as_ref()?,
            ))
        })
        .filter(|(_, task)| !told_before.contains(&task.run_id))
        .collect();
    if answered.is_empty() {
        return Ok(());
    }
    let scope = &scope;
    let query = ToolCallQuery::new(scope).ids(answered.iter().map(|(call, _)| (*call).clone()));
    let calls = read(|| live.store().tool_calls(&query)).await?;
    let mut calls: Vec<_> = calls
        .into_iter()
        .filter_map(|call| {
            let (_, task) = answered.iter().find(|(id, _)| **id == call.tool_call_id)?;
            Some((call, (*task).clone()))
        })
        .collect();
    calls.sort_by_key(|(call, _)| (call.message_seq, call.ordinal));
    let mut events = Vec::new();
    for (call, task) in calls {
        let Some(seq) = call.result_seq else {
            continue;
        };
        let end = match call.status {
            ToolCallStatus::Succeeded => SubagentEnd::Succeeded,
            // `SUBAGENT_ERROR` with code `CANCELLED`: a screen tells a stop from a failure.
            ToolCallStatus::Cancelled => SubagentEnd::Cancelled {
                message: SUBAGENT_STOPPED.to_owned(),
            },
            ToolCallStatus::Failed => {
                let child = child_ref(&task.run_id);
                let failed = RunQuery::new(&child.scope)
                    .agent(task.agent.clone())
                    .statuses([RunStatus::Failed])
                    .limit(1);
                // A failed approval continuation has its own run ID. There can
                // be only one terminal failure in this delegation's journal.
                let final_run = read(|| live.store().runs(&failed)).await?.pop();
                match final_run.and_then(|child| child.error) {
                    Some(error) => SubagentEnd::Failed {
                        code: Some(error.code()),
                        message: error.message().to_owned(),
                    },
                    None => SubagentEnd::Failed {
                        code: None,
                        message: call.error.clone().unwrap_or_default(),
                    },
                }
            }
            _ => continue,
        };
        let query = MessageQuery::new(scope)
            .after_seq(seq.saturating_sub(1))
            .through_seq(seq);
        let Some(result) = read(|| live.store().messages(&query)).await?.pop() else {
            continue;
        };
        events.extend(told(&task, &call.tool_call_id, end));
        events.push(RunEvent::ToolResult {
            message: result.message.id,
            call: call.tool_call_id.clone(),
            content: result.message.content,
            allowed_by: None,
            approved_by: None,
        });
    }
    if events.is_empty() {
        return Ok(());
    }
    live.owned
        .port
        .update_tool_calls(Vec::new(), events)
        .await?;
    Ok(())
}

/// The internal observer: a finished child's result, delivered to its parent's thread.
pub(crate) struct Delivery {
    pub(crate) inner: Weak<Inner>,
}

impl RunFinishedHandler for Delivery {
    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        Box::pin(async move {
            let Some(parent) = run.parent() else {
                return Ok(());
            };
            let Some(inner) = self.inner.upgrade() else {
                return Err(ObserverError::new("the engine has shut down"));
            };
            deliver(
                &inner,
                parent,
                &run.agent,
                run.scope.standalone_root().unwrap_or(&run.run_id),
                &run.outcome,
                run.text(),
            )
            .await
            .map_err(ObserverError::from_error)
        })
    }
}

/// Writes a child's end into its parent's thread (core A11) and starts the run that carries the
/// parent on. A thread that is archived, deleted or gone takes nothing, and that is no failure.
pub(crate) async fn deliver(
    inner: &Arc<Inner>,
    parent: &SubagentParent,
    agent: &AgentKey,
    child: &RunId,
    outcome: &Outcome,
    text: String,
) -> Result<()> {
    let asking = RunRef {
        scope: parent.scope().clone(),
        run_id: parent.run_id().clone(),
    };
    let Some(asking) = inner.store.run(&asking).await? else {
        return Ok(());
    };
    let limit = asking
        .agent_snapshot
        .as_ref()
        .map_or(DEFAULT_TOOL_RESULT_LIMIT, |snapshot| {
            snapshot.context_policy.tool_result_limit
        });
    let (status, content) = match outcome {
        Outcome::Succeeded if text.trim().is_empty() => {
            (ToolCallStatus::Succeeded, SUBAGENT_NO_ANSWER.to_owned())
        }
        Outcome::Succeeded => (ToolCallStatus::Succeeded, text),
        Outcome::Cancelled => (ToolCallStatus::Cancelled, SUBAGENT_STOPPED.to_owned()),
        Outcome::Failed(error) => (
            ToolCallStatus::Failed,
            subagent_failed(error.code(), error.message()),
        ),
        // A question is intermediate. The final carrier (or cancellation)
        // alone can resolve the parent's parked call.
        Outcome::Interrupted(_) => return Ok(()),
    };
    let end = End {
        status,
        content: crate::limits::tool_result(content, limit),
    };
    let author = crate::plans::run_author(&asking);
    write_end(inner, parent, agent, child, author, end).await
}

/// How a child's call ends: its status and the text the model reads.
struct End {
    status: ToolCallStatus,
    content: String,
}

/// Writes a child's end into its parent's thread, as a tool message from the parent agent
/// (`author`), (core A11) and starts the run that carries the parent on. The call's error is the
/// text cut to the store's bound, so a long one never makes the delivery fail.
async fn write_end(
    inner: &Arc<Inner>,
    parent: &SubagentParent,
    agent: &AgentKey,
    child: &RunId,
    author: Author,
    end: End,
) -> Result<()> {
    let End { status, content } = end;
    let error = (status != ToolCallStatus::Succeeded).then(|| crate::limits::error_text(&content));
    let result = SubagentResult {
        tool_call_id: parent.tool_call_id().clone(),
        status,
        message: Message::tool(parent.tool_call_id().clone(), content)
            .id(MessageId::for_subagent_result(child))
            .author(author),
        error,
    };
    match inner
        .questions
        .deliver_subagent(parent.scope(), Author::new(agent.as_str()), result)
        .await
    {
        Ok(outcome) => {
            crate::queue::start_continued(inner, outcome.continued).await;
            Ok(())
        }
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::ThreadArchived
                    | ErrorCode::ThreadDeleted
                    | ErrorCode::ThreadNotFound
                    | ErrorCode::ToolCallNotFound
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}
