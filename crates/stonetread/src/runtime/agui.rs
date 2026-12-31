//! AG-UI requests, snapshots and streams for HTTP handlers.
//!
//! Use [`respond`] for a single agent, [`dispatch`] for an application-selected route,
//! or [`receive`] to process the admitted messages yourself. [`subscribe`] reconnects
//! without submitting input. Authorize the thread and requester before streaming.
//!
//! ```no_run
//! use stonetread::{Author, Runtime, ThreadId, agui};
//! # async fn endpoint(runtime: &Runtime, thread: &ThreadId, by: &Author, input: &agui::RunAgentInput, after: Option<u64>) -> stonetread::Result<()> {
//! let events = agui::respond(runtime, thread, "guide", input, by, after).await?;
//! let response = agui::sse(events);
//! # Ok(())
//! # }
//! ```
//!
//! [`Input`] accepts up to 16 MiB by default. Override with `.layer(Extension(agui::InputLimit::mib(n)))`.
//! [`Message`] is the client's wire message. Dispatch callbacks receive [`crate::Message`].
//!
//! With a file store, send user media as `{"type":"document","source":{"type":"file",
//! "value":"upload-42"}}`. The application resolves each handle for the authenticated
//! requester to an immutable version before admission. Inline data and URLs are rejected.
//! Without a file store only the text is read. A `stonetread.attachments` event with
//! `messageId` or snapshot `metadata.stonetread.hasAttachments` signals that the
//! application should recheck access and fetch the ordered parts through
//! [`Runtime::read_message_page`]. Retry the original POST with its original file handles.

use super::Runtime;
use futures::FutureExt;
use std::sync::Arc;
#[cfg(feature = "testing")]
pub use stonetread_agui::StreamCheck;
pub use stonetread_agui::{
    Event, EventKind, EventType, Frame, Input, InputLimit, Message, RunAgentInput, RunSnapshot,
    RunTextCursor, RunTextEvent, RunTextStream, RunToolCall, Sse, Subscription, ThreadSnapshot,
    ThreadUpdated, ThreadWatch, Tool, ToolActivity, decode, frame, interrupt, last_event_id, media,
    sse,
};
use stonetread_core::{AgentKey, Author, Error, ExecutionScope, Result, RunId, RunRef, ThreadId};
pub use stonetread_core::{AguiRunOptions, Subscribe, SubscribeStart};
pub use stonetread_engine::Received;
use stonetread_engine::{Engine, Incoming};

fn input_scope(thread: &ThreadId, by: &Author) -> Result<ExecutionScope> {
    thread.validate()?;
    by.validate()?;
    Ok(ExecutionScope::from(thread))
}

fn file_resolver<'a>(
    runtime: &'a Runtime,
    scope: &'a ExecutionScope,
    by: &'a Author,
    agent: Option<&'a AgentKey>,
) -> Option<Box<media::FileResolver<'a>>> {
    let engine = &runtime.inner.engine;
    if !engine.has_file_store() {
        return None;
    }
    Some(Box::new(move |id| {
        engine.resolve_file(scope, by, agent, id).boxed()
    }))
}

// Only delegated answers require a receipt on the otherwise untracked paths.
enum Admission {
    Ordinary(Incoming),
    Resumed(Received),
}

struct ResponseAccess {
    engine: Engine,
    by: Author,
}

impl stonetread_agui::ResponsePolicy for ResponseAccess {
    fn requester(&self) -> &Author {
        &self.by
    }

    fn can_view<'a>(
        &'a self,
        question: &'a stonetread_core::PendingQuestion,
    ) -> futures::future::BoxFuture<'a, bool> {
        self.engine.may_view_question(question, &self.by).boxed()
    }

    fn finish<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
        end: stonetread_core::ResponseEnd,
    ) -> futures::future::BoxFuture<'a, Result<stonetread_core::ResponseEnd>> {
        self.engine.finish_response(scope, request, end).boxed()
    }
}

fn incoming(read: stonetread_agui::ReadRequest) -> Incoming {
    Incoming {
        answers: read.answers,
        tool_results: read.tool_results,
        messages: read.messages,
        client_tools: read.client_tools,
    }
}

/// Store new messages, answers and client tool results in one transaction.
/// This resumes existing runs. The application chooses who answers new messages.
/// Use [`accept`] or [`dispatch`] when reservation must commit with the input.
///
/// An explicit `client_tools` list applies even when empty. A continuation
/// can only narrow the original list and retains the original tool definitions.
pub async fn receive(
    runtime: &Runtime,
    thread_id: &ThreadId,
    request: &RunAgentInput,
    by: &Author,
) -> Result<Received> {
    match read_input(runtime, thread_id, request, by, None).await? {
        Admission::Ordinary(input) => {
            runtime
                .inner
                .engine
                .receive(&ExecutionScope::from(thread_id), input, by)
                .await
        }
        Admission::Resumed(received) => Ok(received),
    }
}

async fn read_input(
    runtime: &Runtime,
    thread_id: &ThreadId,
    request: &RunAgentInput,
    by: &Author,
    agent: Option<&AgentKey>,
) -> Result<Admission> {
    let scope = input_scope(thread_id, by)?;
    let (read, receipt) = stonetread_agui::read_for_admission(
        runtime.inner.store.as_ref(),
        &scope,
        request,
        file_resolver(runtime, &scope, by, agent).as_deref(),
    )
    .await?;
    let Some((parent, submission)) = receipt else {
        return Ok(Admission::Ordinary(incoming(read)));
    };
    if request.thread_id.as_str() != thread_id.as_str() || agent.is_some_and(|key| key != &parent) {
        return Err(Error::invalid_argument(
            "delegated answer does not belong to this route",
        ));
    }
    let request_id = RunId::parse(request.run_id.as_str())?;
    let client_tools = read.client_tools.clone();
    let runs = runtime
        .inner
        .engine
        .record_agent_response(
            &scope,
            parent,
            incoming(read),
            by,
            Some((request_id, submission)),
        )
        .await?;
    let mut continued = Vec::with_capacity(runs.len());
    for run in runs {
        let mut handle = runtime.run_handle(&RunRef::new(&scope, run));
        handle.status = Some(handle.current_status().await?);
        continued.push(handle);
    }
    Ok(Admission::Resumed(Received {
        messages: Vec::new(),
        answers: Vec::new(),
        client_tools,
        continued,
        skipped_answers: Vec::new(),
    }))
}

/// Atomically admit a single agent's AG-UI input without opening a subscription.
pub async fn accept(
    runtime: &Runtime,
    thread: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
) -> Result<()> {
    admit(runtime, thread, agent.into(), request, by)
        .await
        .map(|_| ())
}

// True means a delegated approval was accepted without a continuation. The
// approver may lack thread access, so the only safe response is an empty ack.
async fn admit(
    runtime: &Runtime,
    thread: &ThreadId,
    agent: AgentKey,
    request: &RunAgentInput,
    by: &Author,
) -> Result<bool> {
    agent.validate()?;
    match read_input(runtime, thread, request, by, Some(&agent)).await? {
        Admission::Ordinary(input) => {
            runtime
                .inner
                .engine
                .respond(&ExecutionScope::from(thread), agent, input, by)
                .await?;
            Ok(false)
        }
        Admission::Resumed(received) => Ok(received.continued.is_empty()),
    }
}

/// Atomically admit an AG-UI request with application-selected execution options.
/// Returns the actual runs reserved for new messages, answers or tool results. A new
/// request with no work may return an empty list. No subscription is opened.
///
/// `threadId` must match the route. Send a distinct `runId` per submission and reuse
/// that ID, the input IDs and options on a retry. The stored receipt recovers the
/// original run IDs, including when a concurrent worker accepted the request first.
/// The same `runId` with different options or new input fails without committing changes.
/// New ordinary messages use the selected skills and the request's client tools. An
/// answer alone continues the original run with its own settings.
pub async fn accept_with(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
    options: AguiRunOptions,
) -> Result<Vec<RunId>> {
    record_submission(runtime, thread_id, agent.into(), request, by, options)
        .await
        .map(|(runs, _)| runs)
}

async fn record_submission(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: AgentKey,
    request: &RunAgentInput,
    by: &Author,
    options: AguiRunOptions,
) -> Result<(Vec<RunId>, bool)> {
    if request.thread_id.as_str() != thread_id.as_str() {
        return Err(Error::invalid_argument(
            "request threadId differs from the route",
        ));
    }
    let id = RunId::parse(request.run_id.as_str())?;
    agent.validate()?;
    options.validate()?;
    let scope = input_scope(thread_id, by)?;
    let (read, submission, delegated) = stonetread_agui::read_tracked(
        runtime.inner.store.as_ref(),
        &scope,
        request,
        file_resolver(runtime, &scope, by, Some(&agent)).as_deref(),
    )
    .await?;
    let runs = runtime
        .inner
        .engine
        .record_agent_response_with(
            &scope,
            agent,
            incoming(read),
            by,
            Some((id, submission)),
            options,
        )
        .await?;
    let approval_only = delegated && runs.is_empty();
    Ok((runs, approval_only))
}

/// Route all candidate messages outside the transaction. The store atomically schedules
/// only newly accepted ordinary messages. Replies continue their existing runs.
pub async fn dispatch<P: Into<Option<crate::dispatch::DispatchPlan>>>(
    runtime: &Runtime,
    thread: &ThreadId,
    request: &RunAgentInput,
    by: &Author,
    mut route: impl FnMut(&crate::Message, &[Tool]) -> P,
) -> Result<Vec<crate::dispatch::DispatchHandle>> {
    let Admission::Ordinary(incoming) = read_input(runtime, thread, request, by, None).await?
    else {
        return Ok(Vec::new());
    };
    let mut routes = std::collections::BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for message in &incoming.messages {
        if seen.insert(&message.id)
            && let Some(plan) = route(message, &incoming.client_tools).into()
        {
            routes.insert(message.id.clone(), plan);
        }
    }
    runtime
        .inner
        .engine
        .dispatch_input(thread, incoming, by, routes)
        .await
}

/// Admit one agent's input and stream the response. Use [`sse`] for an HTTP response.
///
/// An AG-UI 1.0 request without a cursor uses [`respond_run`]. Other requests
/// use [`respond_thread`]. Pass the authenticated author as `by`. Authorize the
/// conversation before exposing any of its events.
///
/// New messages and their reservation commit together. A busy agent may merge
/// input into the same user's run. Answers resume existing runs. Input without
/// new work still opens a stream. Use [`respond_with`] for explicit skills or
/// a predecessor, [`accept_with`] to subscribe later, or [`dispatch`] for
/// message-specific routing.
///
/// # Errors
///
/// Invalid keys or unauthorized answers fail before admission. The agent is
/// resolved at execution, so an unknown key produces a streamed `RUN_ERROR`.
/// If a reply is lost or the stream cannot open after commit, retry with the
/// same input and IDs. Another worker can start already reserved work.
pub async fn respond(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
    after: Option<u64>,
) -> Result<Subscription> {
    if request.protocol_version.as_deref() == Some("1.0") && after.is_none() {
        return respond_run(runtime, thread_id, agent, request, by).await;
    }
    respond_thread(runtime, thread_id, agent, request, by, after).await
}

/// Apply [`accept_with`] and choose a stream as in [`respond`]. Even with a
/// conversation cursor, this checks `threadId` and reserves the request’s `runId`.
pub async fn respond_with(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
    after: Option<u64>,
    options: AguiRunOptions,
) -> Result<Subscription> {
    let (targets, approval_only) =
        record_submission(runtime, thread_id, agent.into(), request, by, options).await?;
    if request.protocol_version.as_deref() == Some("1.0") && after.is_none() {
        return run_stream(runtime, thread_id, request, by, targets);
    }
    thread_stream(runtime, thread_id, request, after, approval_only).await
}

/// Stream only this request under its wire ID. The route must match `threadId`.
/// Retrying the original request attaches to already committed work.
pub async fn respond_run(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
) -> Result<Subscription> {
    let targets = accept_with(
        runtime,
        thread_id,
        agent,
        request,
        by,
        AguiRunOptions::new(),
    )
    .await?;
    run_stream(runtime, thread_id, request, by, targets)
}

fn run_stream(
    runtime: &Runtime,
    thread_id: &ThreadId,
    request: &RunAgentInput,
    by: &Author,
    targets: Vec<RunId>,
) -> Result<Subscription> {
    let id = RunId::from(request.run_id.as_str());
    let policy = runtime.inner.store.supports_delegated_approvals().then(|| {
        Arc::new(ResponseAccess {
            engine: runtime.inner.engine.clone(),
            by: by.clone(),
        }) as Arc<dyn stonetread_agui::ResponsePolicy>
    });
    runtime.inner.subscriptions.response_for(
        thread_id,
        id,
        targets,
        request.messages.clone(),
        policy,
    )
}

/// Admit input and follow the conversation until idle. An absent cursor
/// joins with the current state. `Some(0)` replays from the start if retained.
/// Resume with the last applied sequence. An approval that does not continue
/// the requester's conversation returns an acknowledgement without history.
pub async fn respond_thread(
    runtime: &Runtime,
    thread_id: &ThreadId,
    agent: impl Into<AgentKey>,
    request: &RunAgentInput,
    by: &Author,
    after: Option<u64>,
) -> Result<Subscription> {
    let approval_only = admit(runtime, thread_id, agent.into(), request, by).await?;
    thread_stream(runtime, thread_id, request, after, approval_only).await
}

async fn thread_stream(
    runtime: &Runtime,
    thread: &ThreadId,
    request: &RunAgentInput,
    after: Option<u64>,
    approval_only: bool,
) -> Result<Subscription> {
    if approval_only {
        return runtime.inner.subscriptions.response(
            thread,
            RunId::from(request.run_id.as_str()),
            Vec::new(),
            Vec::new(),
        );
    }
    let at = after.map_or_else(Subscribe::join, Subscribe::after);
    subscribe(runtime, thread, at.until_idle()).await
}

/// Follow an authorized thread from `at` without submitting input.
/// Pass the stream to [`sse`] or read frames with `next().await`.
///
/// # Errors
/// Returns `SHUT_DOWN` once runtime shutdown has begun.
pub async fn subscribe(
    runtime: &Runtime,
    thread_id: &ThreadId,
    at: Subscribe,
) -> Result<Subscription> {
    let scope = ExecutionScope::from(thread_id);
    runtime.open()?;
    runtime.inner.subscriptions.subscribe(&scope, at).await
}

/// Read text from one foreground run in a conversation or an independent scope.
///
/// Authenticate `by` and check access to the run first. Recheck access
/// before disclosure. This can include drafts produced before tools or approvals.
/// The stream omits tool payloads, reasoning, raw errors, and other runs' events.
/// It never submits input, starts work or follows a merge or continuation.
/// Local deletion stops buffered output. A different worker's deletion is
/// observed on a page read or the tailer's next update.
///
/// Pass `None` to read from the start or the last applied text event's
/// [cursor](RunTextEvent::cursor) to resume. A message open there starts
/// with a synthetic Start without a cursor. If history expires, use [`run_snapshot`]
/// for a conversation or [`crate::RunHandle::wait`] for a standalone result.
/// Dropping a stream leaves the run alone.
///
/// # Errors
/// Unknown runs and wrong or absent requesters return `INVALID_ARGUMENT`, as do
/// stale or mismatched cursors. Deletion and shutdown end an open stream with
/// `THREAD_DELETED` and `SHUT_DOWN` respectively. A gap while reading is `STORE_FAILED`.
pub async fn subscribe_run_text(
    runtime: &Runtime,
    run: &RunRef,
    by: &Author,
    after: Option<&RunTextCursor>,
) -> Result<RunTextStream> {
    runtime.open()?;
    runtime
        .inner
        .subscriptions
        .subscribe_run_text(run, by, after)
        .await
}

/// Follow the private events of **one** independent task across turns. The application
/// authenticates `by` and checks access to the conversation. Unknown tasks and tasks of
/// another requester both give `INVALID_ARGUMENT`. Requires requester-scoped usage reads.
///
/// `beginning()` and `join()` replay the retained journal. Resume with `after(seq)` from
/// the same task. A stale or future cursor is rejected. No catch-up frames are synthesized.
/// Even with `until_idle()`, the stream follows a waiting task until it is terminal and
/// its last run has settled. Use [`crate::TaskHandle::usage`] or [`Runtime::watch_tasks`] for status.
///
/// Keep the private frames inside the trusted application. They may include
/// tool payloads and reasoning, and do not have conversation `RUN_STARTED`/`RUN_FINISHED`
/// wrappers. Project only permitted content before showing it. Dropping the subscription
/// does not cancel the task.
pub async fn subscribe_task(
    runtime: &Runtime,
    thread: &ThreadId,
    task_id: &str,
    by: &Author,
    at: Subscribe,
) -> Result<Subscription> {
    runtime.open()?;
    runtime
        .inner
        .subscriptions
        .subscribe_task(thread, task_id, by, at)
        .await
}

/// Read one conversation run immediately. Applications must authorize access
/// to the conversation before exposing the returned text or open questions.
pub async fn run_snapshot(
    runtime: &Runtime,
    thread: &ThreadId,
    run: &RunId,
) -> Result<RunSnapshot> {
    stonetread_agui::run_snapshot(runtime.inner.store.as_ref(), thread, run).await
}

/// The conversation as people see it, with the questions still open and the shared
/// state. Serializes to the AG-UI shape.
pub async fn snapshot(runtime: &Runtime, thread_id: &ThreadId) -> Result<ThreadSnapshot> {
    thread_id.validate()?;
    let scope = ExecutionScope::from(thread_id);

    stonetread_agui::snapshot(runtime.inner.store.as_ref(), &scope).await
}

/// Watch a set of conversations for [`ThreadUpdated`] notifications. The
/// watch ends when dropped or on runtime shutdown.
pub async fn watch<I, T>(runtime: &Runtime, threads: I) -> Result<ThreadWatch>
where
    I: IntoIterator<Item = T>,
    T: Into<ThreadId>,
{
    runtime.open()?;
    runtime
        .inner
        .subscriptions
        .watch(
            threads
                .into_iter()
                .map(|t| ExecutionScope::from(t.into()))
                .collect(),
        )
        .await
}
