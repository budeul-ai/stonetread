//! Public facade for agent execution, conversation input, and event subscriptions.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use stonetread_agui::{
    EventTailer, RunAgentInput, Subscription, Subscriptions, ThreadSnapshot, ThreadWatch,
};
use stonetread_core::{
    AgentKey, Answer, Author, ClientToolResult, Error, ErrorCode, Grant, GrantId, GrantQuery,
    Message, MessageQuery, NewGrant, Result, RunRef, RunRequest, RunSummary, RunSummaryQuery,
    Store, StoredMessage, Subscribe, ThreadId,
};
use stonetread_engine::{AcceptedMessage, Engine, ExternalMessage, Incoming, Received, RunHandle};
use tokio::sync::OnceCell;

use crate::builder::RuntimeBuilder;

/// What an application holds: the store, the model providers, the agents, and the work in the
/// background (writing events, renewing leases, taking over abandoned runs). Cheap to clone;
/// clones share everything (api.md "`Runtime`"). Dropping the last clone without `shutdown()`
/// stops the work at once: the runs held here are let go, and another process takes them over;
/// a [`RunHandle`](crate::RunHandle) it gave out answers `SHUT_DOWN` from then on.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

/// What every clone of a Runtime shares.
pub(crate) struct Inner {
    definitions: Option<Arc<crate::definition::Definitions>>,
    engine: Engine,
    /// The raw store: the output part and the reads here use it; the engine writes through
    /// `Waking`.
    store: Arc<dyn Store>,
    subscriptions: Subscriptions,
    tailer: EventTailer,
    /// The one shutdown of this Runtime: a second call waits for the first.
    shut_down: OnceCell<()>,
    /// Each observer whose last delivery here failed, with its error: what
    /// `testing::observers_delivered` reports.
    observer_failures: Mutex<BTreeMap<String, String>>,
}

impl Inner {
    pub(crate) fn new(
        engine: Engine,
        store: Arc<dyn Store>,
        subscriptions: Subscriptions,
        tailer: EventTailer,
        definitions: Option<Arc<crate::definition::Definitions>>,
    ) -> Self {
        Self {
            definitions,
            engine,
            store,
            subscriptions,
            tailer,
            shut_down: OnceCell::new(),
            observer_failures: Mutex::new(BTreeMap::new()),
        }
    }

    /// An observer's delivery failed with `error`.
    pub(crate) fn observer_failed(&self, observer: &str, error: &str) {
        self.observer_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(observer.to_owned(), error.to_owned());
    }

    /// An observer's delivery succeeded.
    pub(crate) fn observer_delivered(&self, observer: &str) {
        self.observer_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(observer);
    }
}

/// The last `Runtime` is dropped: the subscriptions end; the engine stops
/// at once without waiting (`Engine::shutdown_now`: nothing more starts or is taken over, the
/// bodies stop, the runs held here are let go for another process); the tailer is told to stop.
/// `shutdown()` stays the way to end gracefully; after it this does nothing.
impl Inner {
    fn shutdown_now(&self) {
        if self.shut_down.initialized() {
            return;
        }
        self.subscriptions.close();
        // The engine logs the one warning when runs were held here.
        self.engine.shutdown_now();
        // `close()` cancels the tailer's token before its first await; its task then ends by
        // itself. Polled once, never awaited: a drop does not block.
        let _ = self.tailer.close().now_or_never();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown_now();
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("worker_name", &self.inner.engine.worker_name())
            .finish_non_exhaustive()
    }
}

fn input_scope(thread: &ThreadId, by: &Author) -> Result<crate::ExecutionScope> {
    thread.validate()?;
    by.validate()?;
    Ok(crate::ExecutionScope::from(thread))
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
        scope: &'a crate::ExecutionScope,
        request: &'a crate::RunId,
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

impl Runtime {
    /// End work immediately when the application's execution environment disappears.
    #[doc(hidden)]
    pub fn shutdown_now(&self) {
        self.inner.shutdown_now();
    }

    /// A builder with every setting at its default (api.md "`Runtime`").
    pub fn builder() -> RuntimeBuilder {
        RuntimeBuilder::new()
    }

    pub(crate) fn definitions(&self) -> Option<&Arc<crate::definition::Definitions>> {
        self.inner.definitions.as_ref()
    }
    pub(crate) fn from_inner(inner: Arc<Inner>) -> Self {
        Self { inner }
    }

    /// Whether this worker can execute runs and deliver their events.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.inner.engine.is_ready() && self.inner.tailer.is_ready()
    }

    /// This process's readiness, queue and write counters, and the shared observer backlog.
    pub async fn worker_status(&self) -> Result<crate::WorkerStatus> {
        let mut status = self.inner.engine.worker_status().await?;
        status.ready &= self.inner.tailer.is_ready();
        status.tail_read_retries = self.inner.tailer.read_retries();
        Ok(status)
    }

    /// Takes one AG-UI request whole (api.md "AG-UI 요청 받기"): stores the answers of
    /// `resume`, the results of client tool calls the thread waits for and the person's new
    /// messages, with `by` as their author, all or nothing; queues the runs the answers and
    /// results carry on. Which agent answers the new messages is the application's choice
    /// (`received.messages`). Read the body with `agui::Input` or `agui::decode`.
    ///
    /// The request's `tools` are what the screen offers now (`received.client_tools`). A run it
    /// carries on only narrows the client tools of the run it continues: it offers those of that
    /// run's tools the screen still offers, with that run's definitions, and none when the
    /// request's `tools` is empty. A run started for the new
    /// messages takes `received.client_tools` as given with `RunRequest::client_tools(..)`, an
    /// empty list included; left out, a run inherits the client tools of the run it continues.
    pub async fn receive(
        &self,
        thread_id: &ThreadId,
        request: &RunAgentInput,
        by: &Author,
    ) -> Result<Received> {
        match self.read_input(thread_id, request, by, None).await? {
            Admission::Ordinary(input) => {
                self.inner
                    .engine
                    .receive(&crate::ExecutionScope::from(thread_id), input, by)
                    .await
            }
            Admission::Resumed(received) => Ok(received),
        }
    }

    async fn read_input(
        &self,
        thread_id: &ThreadId,
        request: &RunAgentInput,
        by: &Author,
        agent: Option<&AgentKey>,
    ) -> Result<Admission> {
        let scope = input_scope(thread_id, by)?;
        let (read, receipt) =
            stonetread_agui::read_for_admission(self.inner.store.as_ref(), &scope, request).await?;
        let Some((parent, submission)) = receipt else {
            return Ok(Admission::Ordinary(incoming(read)));
        };
        if request.thread_id.as_str() != thread_id.as_str()
            || agent.is_some_and(|key| key != &parent)
        {
            return Err(Error::invalid_argument(
                "delegated answer does not belong to this route",
            ));
        }
        let request_id = crate::RunId::parse(request.run_id.as_str())?;
        let client_tools = read.client_tools.clone();
        let runs = self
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
        let mut continued = Vec::new();
        for run in runs {
            continued.push(self.run_handle(&RunRef::new(&scope, run)).await?);
        }
        Ok(Admission::Resumed(Received {
            messages: Vec::new(),
            answers: Vec::new(),
            client_tools,
            continued,
            skipped_answers: Vec::new(),
        }))
    }

    /// Starts a run, or queues it behind the thread's running run, or merges it into the same
    /// person's running run of the same agent. Returns at once; the run goes on whether the
    /// handle is kept or not.
    pub async fn run(&self, request: RunRequest) -> Result<RunHandle> {
        self.inner.engine.run(request).await
    }

    /// Execute one host-selected server tool or toolset member in a private
    /// scope without a model step. Authenticate the requester and authorize
    /// the operation before submitting it. Identical submissions reattach.
    /// The handle reports status only. Read the question and verified reply
    /// through [`Self::tool_invocation`] for the authenticated viewer.
    /// Answer an interruption with [`Self::answer_run`], using the asking run.
    pub async fn invoke_tool(&self, request: crate::ToolInvocation) -> Result<RunHandle> {
        self.inner.engine.invoke_tool(request).await
    }

    /// Current evidence and pending decision for a private invocation. Only
    /// the authenticated account owner (or requester for unowned tools) can
    /// read this view. Apply application access checks before disclosure.
    pub async fn tool_invocation(
        &self,
        root: &crate::RunId,
        by: &Author,
    ) -> Result<crate::ToolInvocationSnapshot> {
        self.inner.engine.tool_invocation(root, by).await
    }

    /// Start an independent task in a conversation. The application authorizes
    /// the requester and chooses a lead configured with [`crate::Collaboration`].
    /// Retry the same request ID with the original agent, requester and instruction.
    /// A second task in this conversation has its own journal and cancellation scope.
    pub async fn start_task(
        &self,
        thread: &ThreadId,
        agent: impl Into<AgentKey>,
        by: &Author,
        request_id: &str,
        instruction: &str,
    ) -> Result<crate::TaskHandle> {
        self.inner
            .engine
            .start_task(thread, agent.into(), by, request_id, instruction)
            .await
    }

    /// Start a task with explicit context inheritance and result sharing.
    /// Retry with the original instruction and the same options.
    pub async fn start_task_with(
        &self,
        thread: &ThreadId,
        agent: impl Into<AgentKey>,
        by: &Author,
        request_id: &str,
        instruction: &str,
        options: crate::TaskOptions,
    ) -> Result<crate::TaskHandle> {
        self.inner
            .engine
            .start_task_with(thread, agent.into(), by, request_id, instruction, options)
            .await
    }

    /// Submit one public user message and its independent task atomically.
    /// Retry with the same message ID, body, requester and options.
    pub async fn start_task_for_message(
        &self,
        thread: &ThreadId,
        agent: impl Into<AgentKey>,
        by: &Author,
        message: Message,
        options: crate::TaskOptions,
    ) -> Result<crate::TaskHandle> {
        self.inner
            .engine
            .start_task_for_message(thread, agent.into(), by, message, options)
            .await
    }

    /// Wait for the selected tasks of one requester, in request order.
    /// Returns terminal snapshots including failed, expired and cancelled tasks.
    pub async fn wait_tasks(
        &self,
        thread: &ThreadId,
        tasks: impl IntoIterator<Item = impl AsRef<str>>,
        by: &Author,
    ) -> Result<Vec<crate::TaskSnapshot>> {
        let ids: Vec<_> = tasks.into_iter().map(|id| id.as_ref().to_owned()).collect();
        self.inner.engine.wait_tasks(thread, &ids, by).await
    }

    /// Find the root task submitted with this request ID, including a finished
    /// task. For [`Self::start_task_for_message`], pass the message ID.
    ///
    /// Authorize the conversation and pass the authenticated requester. This
    /// read returns `None` for an unknown request or a different requester ID.
    /// It does not submit, resume or cancel anything. A concurrent submission
    /// may still commit after the read. Serialize cancellation with submission
    /// in the application when a missing reservation must stay cancelled.
    pub async fn task_for_request(
        &self,
        thread: &ThreadId,
        request_id: &str,
        by: &Author,
    ) -> Result<Option<crate::TaskHandle>> {
        self.inner
            .engine
            .task_for_request(thread, request_id, by)
            .await
    }

    /// Reconnect to a persisted task without starting another run. The caller
    /// must check access to the conversation before returning a handle.
    pub async fn task_handle(&self, thread: &ThreadId, task_id: &str) -> Result<crate::TaskHandle> {
        self.inner.engine.task_handle(thread, task_id).await
    }

    /// Read the conversation's root tasks and their children. This includes
    /// private instructions and results, so check access before exposing it.
    pub async fn tasks(&self, thread: &ThreadId) -> Result<Vec<crate::TaskSnapshot>> {
        self.inner.engine.tasks(thread).await
    }

    // A watch must not keep the last Runtime handle alive. The engine can
    // still read tasks while ThreadWatch owns the subscription lifetime.
    pub(crate) fn task_watch_engine(&self) -> Engine {
        self.inner.engine.clone()
    }

    /// Read the authenticated requester's execution status and committed token counts.
    /// Includes synchronous children and asynchronous team turns. The application must
    /// check access to the conversation and supply the authenticated author.
    pub async fn thread_usage(&self, thread: &ThreadId, by: &Author) -> Result<crate::ThreadUsage> {
        self.inner.store.thread_usage(thread, by).await
    }

    /// Read an asynchronous task's direct and subtree token usage for its requester.
    /// Check conversation access before calling. A task outside this requester's
    /// conversation is indistinguishable from an unknown task.
    pub async fn task_usage(
        &self,
        thread: &ThreadId,
        task_id: &str,
        by: &Author,
    ) -> Result<crate::TaskUsage> {
        self.inner.store.task_usage(thread, task_id, by).await
    }

    /// Atomically admit a single agent's AG-UI input without opening a subscription.
    pub async fn accept_agui(
        &self,
        thread: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
    ) -> Result<()> {
        let agent = agent.into();
        let Admission::Ordinary(incoming) =
            self.read_input(thread, request, by, Some(&agent)).await?
        else {
            return Ok(());
        };
        self.inner
            .engine
            .respond(&crate::ExecutionScope::from(thread), agent, incoming, by)
            .await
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
    pub async fn accept_agui_with(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
        options: crate::AguiRunOptions,
    ) -> Result<Vec<crate::RunId>> {
        self.record_submission(thread_id, agent.into(), request, by, options)
            .await
            .map(|(runs, _)| runs)
    }

    async fn record_submission(
        &self,
        thread_id: &ThreadId,
        agent: AgentKey,
        request: &RunAgentInput,
        by: &Author,
        options: crate::AguiRunOptions,
    ) -> Result<(Vec<crate::RunId>, bool)> {
        if request.thread_id.as_str() != thread_id.as_str() {
            return Err(crate::Error::invalid_argument(
                "request threadId differs from the route",
            ));
        }
        let id = crate::RunId::parse(request.run_id.as_str())?;
        agent.validate()?;
        options.validate()?;
        let scope = input_scope(thread_id, by)?;
        let (read, submission, delegated) =
            stonetread_agui::read_tracked(self.inner.store.as_ref(), &scope, request).await?;
        let runs = self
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
    pub async fn dispatch_agui<P: Into<Option<crate::DispatchPlan>>>(
        &self,
        thread: &ThreadId,
        request: &RunAgentInput,
        by: &Author,
        mut route: impl FnMut(&Message, &[crate::agui::Tool]) -> P,
    ) -> Result<Vec<crate::DispatchHandle>> {
        let Admission::Ordinary(incoming) = self.read_input(thread, request, by, None).await?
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
        self.inner
            .engine
            .dispatch_input(thread, incoming, by, routes)
            .await
    }

    /// Reserve an ordered plan with one public user message. Reuse its ID on retry.
    pub async fn dispatch(
        &self,
        thread: &ThreadId,
        message: Message,
        plan: crate::DispatchPlan,
    ) -> Result<crate::DispatchHandle> {
        self.inner.engine.dispatch(thread, message, plan).await
    }

    /// Find the plan that owns this run, including a blocking continuation.
    /// An observer can check this before scheduling another agent.
    pub async fn dispatch_for_run(&self, run: &RunRef) -> Result<Option<crate::DispatchHandle>> {
        let Some(thread) = run.scope.conversation_id() else {
            return Ok(None);
        };
        let Some(record) = self.inner.store.run(run).await? else {
            return Err(crate::Error::run_not_found(&run.scope, &run.run_id));
        };
        let Some(id) = record.request.dispatch_id else {
            return Ok(None);
        };
        self.dispatch_handle(thread, id).await.map(Some)
    }

    /// Reopen an existing plan by its original user message ID.
    pub async fn dispatch_handle(
        &self,
        thread: &ThreadId,
        id: impl Into<crate::MessageId>,
    ) -> Result<crate::DispatchHandle> {
        self.inner.engine.dispatch_handle(thread, id.into()).await
    }

    /// Accepts one user message from an external service. The host authenticates `by` and
    /// chooses the conversation, agent and source namespace. StoneTread stores the message and
    /// its execution reservation atomically, choosing a run ID when it needs a new run.
    ///
    /// Retry with the original source, key and text. A replay returns the original
    /// `message_seq` and a handle to the run responsible for it. Reusing the key for different
    /// text, a different requester or a different agent is `INVALID_ARGUMENT`.
    ///
    /// ```no_run
    /// use stonetread::prelude::*;
    ///
    /// # async fn handle(runtime: &Runtime, thread: &ThreadId, owner: &Author) -> stonetread::Result<RunRef> {
    /// let received = runtime.accept_message(
    ///     thread, "assistant", owner,
    ///     ExternalMessage::new("inbox", "event-108", "오늘 할 일을 알려줘"),
    /// ).await?;
    /// Ok(received.run.run_ref())
    /// # }
    /// ```
    pub async fn accept_message(
        &self,
        thread: &ThreadId,
        agent: impl Into<AgentKey>,
        by: &Author,
        message: ExternalMessage,
    ) -> Result<AcceptedMessage> {
        self.inner
            .engine
            .accept_message(thread, agent.into(), by, message)
            .await
    }

    /// Adds messages without a run. Returns the thread's last message sequence number,
    /// which can be later than a repeated message. Use [`Self::public_message`] to verify
    /// the original visible row by ID after a lost response. A message that answers a
    /// question that does not wait must have an author.
    pub async fn append(
        &self,
        thread_id: &ThreadId,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<u64> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner
            .engine
            .append(&scope, messages.into_iter().collect())
            .await
    }

    /// The open tool approvals, policy inputs and retries visible to `by` in
    /// this conversation and its delegated work. Authenticate `by` and check
    /// access before calling. Submitting an answer checks permission again.
    pub async fn questions_for(
        &self,
        thread: &ThreadId,
        by: &Author,
    ) -> Result<Vec<stonetread_core::PendingQuestion>> {
        self.inner.engine.questions_for(thread, by).await
    }

    /// Answers questions as `by`. Conversation answers return the handle of
    /// the run that carries the first answer on (or reads it).
    /// Delegated answers must all belong to one asking run. A sub-agent
    /// answer returns its waiting parent's handle. Task continuations stay
    /// in the private journal. A closed or unknown question returns
    /// `QUESTION_NOT_PENDING`. Unauthorized answers return `ANSWER_NOT_ALLOWED`.
    /// Neither error stores an answer.
    pub async fn answer(
        &self,
        thread_id: &ThreadId,
        answers: impl IntoIterator<Item = Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner
            .engine
            .answer(&scope, answers.into_iter().collect(), by)
            .await
    }

    /// Acknowledge an answer batch exactly once, including delegated questions.
    ///
    /// The request ID belongs to this caller in the owning conversation. It
    /// is shared across root and child tasks with [`crate::TaskHandle::steer_once`].
    /// While the original questions and journals are retained, replaying the
    /// same ordered answers returns `Ok(())` without additional work. A purged
    /// source can leave a reserved key without a verifiable replay.
    /// Changing the questions, decision, reply or remember scope fails.
    /// A fresh request to a closed question still fails. Authorization and
    /// all other checks are the same as for [`Self::answer`].
    ///
    /// Requires a store implementing atomic keyed answers.
    pub async fn answer_once(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
        answers: impl IntoIterator<Item = Answer>,
        by: &Author,
    ) -> Result<()> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner
            .engine
            .answer_once(&scope, request_id, answers.into_iter().collect(), by)
            .await
    }

    /// Close one unstarted tool approval because host policy has changed.
    /// This is a trusted host action. Authorize the policy change first and
    /// use the original run and server-held question, never client input.
    /// A host may withdraw a question it can no longer display to a user.
    ///
    /// Returns true if this exact approval was withdrawn, including replay.
    /// An answered, expired, stopped, changed or unrelated question returns
    /// false. No user decision is recorded. Other questions and grants are
    /// untouched. The normal continuation waits for the remaining questions.
    /// An answer that won the race is still subject to the tool's current
    /// gate. Recheck live access before sending any external request.
    pub async fn withdraw_approval(
        &self,
        run: &RunRef,
        expected: &crate::PendingQuestion,
    ) -> Result<bool> {
        self.inner.engine.withdraw_approval(run, expected).await
    }

    /// Answers questions from this exact run, including an independent operation.
    /// A sub-agent answer returns its waiting parent's handle. Other
    /// continuations remain in the original execution scope.
    pub async fn answer_run(
        &self,
        run: &RunRef,
        answers: impl IntoIterator<Item = Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        self.inner
            .engine
            .answer_run(run, answers.into_iter().collect(), by)
            .await
    }

    /// [`Self::answer_once`] restricted to questions from this exact run.
    /// A linked private run shares its conversation's keys. An independent
    /// run shares keys only with continuations of its standalone root.
    pub async fn answer_run_once(
        &self,
        run: &RunRef,
        request_id: &str,
        answers: impl IntoIterator<Item = Answer>,
        by: &Author,
    ) -> Result<()> {
        self.inner
            .engine
            .answer_run_once(run, request_id, answers.into_iter().collect(), by)
            .await
    }

    /// Hands in client tool results. Returns one handle per run that carries on. A second
    /// result for the same call is ignored.
    pub async fn submit_tool_results(
        &self,
        thread_id: &ThreadId,
        results: impl IntoIterator<Item = ClientToolResult>,
    ) -> Result<Vec<RunHandle>> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner
            .engine
            .submit_tool_results(&scope, results.into_iter().collect())
            .await
    }

    /// Stops a run (`handle.run_ref()`), closes its open questions and its calls that wait.
    /// For a merged run, the run it was merged into is stopped.
    pub async fn cancel(&self, run: &RunRef) -> Result<()> {
        self.inner.engine.cancel(run).await
    }

    /// A handle on any run of the store, one this process started or not (another process's, or
    /// this one's before a restart): one read of the run's row. Its `status` is the status at
    /// that read; `wait()` follows a merged run to the run it was merged into, and
    /// `current_status()` reads the store again. A read: it works after `shutdown()` too, and
    /// `wait()` then gives a finished run's result, else `SHUT_DOWN`.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed id; `RUN_NOT_FOUND` when the thread or the run is not there
    /// (a purged thread included).
    pub async fn run_handle(&self, run: &RunRef) -> Result<RunHandle> {
        self.inner.engine.run_handle(run).await
    }

    /// Read progress for a conversation or standalone request owned by `by`.
    /// Accepts the original run, an alias merged into it, or a blocking continuation.
    /// The result follows the first carrier of each settled step and counts each
    /// finished run's usage once. Separate child runs, other dispatch steps and
    /// later readers of non-blocking replies do not contribute.
    ///
    /// This is a host read. Authorize access to the scope and recheck disclosure
    /// before returning any result. No model or observer is started. Each read may
    /// see newer state. Pending questions and the run should be checked again when
    /// answering. Use the dedicated task or invocation APIs for private operations.
    pub async fn run_progress(&self, run: &RunRef, by: &Author) -> Result<crate::RunProgress> {
        self.inner.engine.run_progress(run, by).await
    }

    /// Every task the thread handed to a sub-agent with `delegate_task`, oldest first: the call, the
    /// sub-agent, the parent's run, the child run and its status now (subagents.md "앱이 읽는
    /// 것"). `Runtime::run_handle` waits for a child; `Runtime::run_messages` reads what it wrote.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed thread ID; a store error.
    pub async fn subagent_runs(&self, thread_id: &ThreadId) -> Result<Vec<crate::SubagentRun>> {
        crate::subagent::runs(self.inner.store.as_ref(), thread_id).await
    }

    /// Whether the conversation still works, read at once: a run in progress, a queued run that
    /// could start, a finished run's observer not yet tried, a `delegate_task` call whose sub-agent
    /// works (subagents.md "앱이 읽는 것"). `ThreadActivity::is_idle` is `until_idle`'s verdict:
    /// none of the four. A conversation nobody wrote in yet is idle.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed thread ID; a store error.
    pub async fn thread_activity(&self, thread_id: &ThreadId) -> Result<crate::ThreadActivity> {
        thread_id.validate()?;
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner.store.thread_activity(&scope).await
    }

    /// The messages stored in a standalone run's scope, each with its `seq`: a sub-agent's task
    /// and what it wrote, to show its progress (`SubagentRun::run`), or a threadless run's.
    /// A host-selected invocation is private. Use [`Self::tool_invocation`]
    /// with the authenticated viewer instead.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed id; `INVALID_ARGUMENT` for a run in a conversation (read it
    /// with `stored_messages`); `RUN_NOT_FOUND` for a private invocation or an unknown run.
    pub async fn run_messages(&self, run: &RunRef) -> Result<Vec<StoredMessage>> {
        crate::subagent::messages(self.inner.store.as_ref(), run).await
    }

    /// Stop ordinary conversation work while leaving independent [`Self::start_task`]
    /// trees running. Use [`crate::TaskHandle::cancel`] to stop a specific tree.
    pub async fn cancel_foreground(&self, thread_id: &ThreadId) -> Result<()> {
        self.inner
            .engine
            .cancel_foreground(&crate::ExecutionScope::from(thread_id))
            .await
    }

    /// Stops every running and queued run of the thread, including background tasks.
    /// In a thread nobody has written to yet there is nothing to stop.
    pub async fn cancel_thread(&self, thread_id: &ThreadId) -> Result<()> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner.engine.cancel_thread(&scope).await
    }

    /// The thread's events from `at`, in order; `agui::sse(subscription)` puts them on an SSE
    /// response. A stream: `next().await` is `Option<Result<Frame>>`.
    ///
    /// # Errors
    ///
    /// Applies opt-in retention to older inactive grants and completed model call details.
    /// Each missing cutoff preserves that kind of row. Returns the number removed
    /// up to `max_rows`. A grant's audit references, an unsettled scope, and run/event
    /// identities needed for replay are preserved.
    ///
    /// # Errors
    /// Fails for a zero batch size, a closed runtime, or a store error.
    pub async fn prune_history(
        &self,
        inactive_grants_before: Option<time::UtcDateTime>,
        completed_model_calls_before: Option<time::UtcDateTime>,
        max_rows: u32,
    ) -> Result<u32> {
        self.open()?;
        self.inner
            .store
            .prune_history(
                inactive_grants_before,
                completed_model_calls_before,
                max_rows,
            )
            .await
    }

    /// Removes one batch of content from a settled standalone operation older than the
    /// cutoff. A true result asks for another batch. False includes an active or recent
    /// operation, a missing root, or completed cleanup. The root ID stays reserved. The
    /// operation's sub-agents go with it, and must be settled too. A sub-agent's run of a live
    /// conversation (`Runtime::subagent_runs`) can be removed earlier with its own run ID.
    ///
    /// # Errors
    /// Fails for an invalid ID, a zero batch size, a closed runtime or a store error.
    pub async fn purge_standalone(
        &self,
        root: &crate::RunId,
        finished_before: time::UtcDateTime,
        max_rows: u32,
    ) -> Result<bool> {
        self.open()?;
        self.inner
            .store
            .purge_standalone(root, finished_before, max_rows)
            .await
    }

    /// `SHUT_DOWN` once `shutdown()` has begun: while it runs (its first step closes the
    /// subscriptions) and after it returned.
    pub async fn subscribe(&self, thread_id: &ThreadId, at: Subscribe) -> Result<Subscription> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.open()?;
        self.inner.subscriptions.subscribe(&scope, at).await
    }

    /// Read the current requester's text from exactly one run in a conversation.
    ///
    /// Authenticate `by` and check access to the conversation first. Recheck access
    /// before disclosure. This can include drafts produced before tools or approvals.
    /// The stream omits tool payloads, reasoning, raw errors, and other runs' events.
    /// It never submits input, starts work or follows a merge or continuation.
    /// Local deletion stops buffered output. A different worker's deletion is
    /// observed on a page read or the tailer's next update.
    ///
    /// Pass `None` to read from the start or the last applied text event's
    /// [cursor](crate::RunTextEvent::cursor) to resume. A message open there starts
    /// with a synthetic Start without a cursor. Use [`Self::run_snapshot`] for
    /// committed output when history has expired. Dropping a stream leaves the run alone.
    ///
    /// # Errors
    /// Unknown runs and wrong or absent requesters return `INVALID_ARGUMENT`, as do
    /// stale or mismatched cursors. Deletion and shutdown end an open stream with
    /// `THREAD_DELETED` and `SHUT_DOWN` respectively. A gap while reading is `STORE_FAILED`.
    pub async fn subscribe_run_text(
        &self,
        thread: &ThreadId,
        run_id: &crate::RunId,
        by: &Author,
        after: Option<&crate::RunTextCursor>,
    ) -> Result<crate::RunTextStream> {
        self.open()?;
        self.inner
            .subscriptions
            .subscribe_run_text(thread, run_id, by, after)
            .await
    }

    /// Follow the private events of **one** independent task across turns. The application
    /// authenticates `by` and checks access to the conversation. Unknown tasks and tasks of
    /// another requester both give `INVALID_ARGUMENT`. Requires requester-scoped usage reads.
    ///
    /// `beginning()` and `join()` replay the retained journal. Resume with `after(seq)` from
    /// the same task. A stale or future cursor is rejected. No catch-up frames are synthesized.
    /// Even with `until_idle()`, the stream follows a waiting task until it is terminal and
    /// its last run has settled. Use [`Self::task_usage`] or [`Self::watch_tasks`] for status.
    ///
    /// Keep the private frames inside the trusted application. They may include
    /// tool payloads and reasoning, and do not have conversation `RUN_STARTED`/`RUN_FINISHED`
    /// wrappers. Project only permitted content before showing it. Dropping the subscription
    /// does not cancel the task.
    pub async fn subscribe_task(
        &self,
        thread: &ThreadId,
        task_id: &str,
        by: &Author,
        at: Subscribe,
    ) -> Result<Subscription> {
        self.open()?;
        self.inner
            .subscriptions
            .subscribe_task(thread, task_id, by, at)
            .await
    }

    /// One agent answers one AG-UI request: stores the request as [`receive`](Self::receive)
    /// does, starts a run of `agent` when the request brought a new message of the person, and
    /// returns the thread's events for the response. `agui::sse(events)` puts them on an SSE
    /// response; plain code reads them with `next().await`.
    ///
    /// Input and the reservation for newly accepted ordinary messages commit together.
    /// The worker starts committed work and opens the subscription afterwards.
    ///
    /// - An AG-UI 1.0 request without a cursor uses [`respond_run`](Self::respond_run).
    ///   Its thread must match the route. A cursor or an unversioned request selects
    ///   [`respond_thread`](Self::respond_thread) with the conversation semantics below.
    /// - `agent` is always named. It is found when the run starts: a fixed agent with that key,
    ///   else the resolver. A key that names no agent is not an error of this call: the run fails
    ///   with `AGENT_NOT_FOUND` and the stream carries its `RUN_ERROR`.
    /// - `by` is the person the application has checked. They are the author of the new
    ///   messages, the one who answers the questions in `resume`, and the one the run is
    ///   requested by.
    /// - `after` is the last event sequence number the client has applied: the stream starts
    ///   after it. `None` starts with a `join`, the whole state first. `Some(0)` is everything
    ///   from the thread's first event (a `join` when those events were pruned). The stream ends
    ///   when the thread is idle.
    /// - The run takes the tools the screen offers in the request, an empty list included.
    /// - A request that brings no new message starts no run. Answers and client tool results are
    ///   carried on by the runs `receive` queued, and a request sent twice is answered once. Such
    ///   a request still gets a stream.
    /// - While a run is in progress the request is stored and its run waits its turn, or is
    ///   merged into the same person's running run of the same agent. The stream then covers the
    ///   running run too.
    /// - If the process stops after commit, a worker sharing the store can start the queued
    ///   work. A retry carrying the same message IDs does not reserve it twice.
    ///
    /// Use [`Self::respond_with`] to select skills or a predecessor. For a separate
    /// subscription, [`Self::accept_agui_with`] commits the reservation before returning.
    /// Use [`Self::dispatch_agui`] for a plan chosen per message.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed `agent` key, before anything is stored. Then what `receive`
    /// returns, with nothing of the request stored: among them `ANSWER_NOT_ALLOWED` and
    /// `REMEMBER_NOT_OFFERED`. A lost commit reply or failure to open the stream can return an
    /// error after commit. Replay with the same message IDs in that case.
    pub async fn respond(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
        after: Option<u64>,
    ) -> Result<Subscription> {
        if request.protocol_version.as_deref() == Some("1.0") && after.is_none() {
            return self.respond_run(thread_id, agent, request, by).await;
        }
        self.respond_thread(thread_id, agent, request, by, after)
            .await
    }

    /// Admit a tracked request as in [`Self::accept_agui_with`] and open the same
    /// subscription as [`Self::respond`]. This method checks `threadId` and reserves
    /// `runId` also when a cursor selects the conversation stream.
    pub async fn respond_with(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
        after: Option<u64>,
        options: crate::AguiRunOptions,
    ) -> Result<Subscription> {
        if request.protocol_version.as_deref() == Some("1.0") && after.is_none() {
            return self
                .respond_run_with(thread_id, agent.into(), request, by, options)
                .await;
        }
        let (_, approval_only) = self
            .record_submission(thread_id, agent.into(), request, by, options)
            .await?;
        if approval_only {
            return self.approval_ack(thread_id, request);
        }
        let at = after.map_or_else(Subscribe::join, Subscribe::after);
        self.subscribe(thread_id, at.until_idle()).await
    }

    /// Submit a request and stream its own run outcome under the request's wire ID.
    /// Retries attach to previously committed work. Use subscribe for a conversation cursor.
    pub async fn respond_run(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
    ) -> Result<Subscription> {
        self.respond_run_with(
            thread_id,
            agent.into(),
            request,
            by,
            crate::AguiRunOptions::new(),
        )
        .await
    }

    async fn respond_run_with(
        &self,
        thread_id: &ThreadId,
        agent: AgentKey,
        request: &RunAgentInput,
        by: &Author,
        options: crate::AguiRunOptions,
    ) -> Result<Subscription> {
        let targets = self
            .accept_agui_with(thread_id, agent, request, by, options)
            .await?;
        let id = crate::RunId::from(request.run_id.as_str());
        let policy = self.inner.store.supports_delegated_approvals().then(|| {
            Arc::new(ResponseAccess {
                engine: self.inner.engine.clone(),
                by: by.clone(),
            }) as Arc<dyn stonetread_agui::ResponsePolicy>
        });
        self.inner.subscriptions.response_for(
            thread_id,
            id,
            targets,
            request.messages.clone(),
            policy,
        )
    }

    // An account owner may approve a tool without gaining access to the
    // requester's thread. Never open a conversation cursor for this case.
    fn approval_ack(&self, thread: &ThreadId, request: &RunAgentInput) -> Result<Subscription> {
        self.inner.subscriptions.response(
            thread,
            crate::RunId::from(request.run_id.as_str()),
            Vec::new(),
            Vec::new(),
        )
    }

    /// Submit input and follow the entire conversation through idle using its durable cursor.
    pub async fn respond_thread(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
        after: Option<u64>,
    ) -> Result<Subscription> {
        let agent = agent.into();
        agent.validate()?;
        match self
            .read_input(thread_id, request, by, Some(&agent))
            .await?
        {
            Admission::Ordinary(incoming) => {
                self.inner
                    .engine
                    .respond(&crate::ExecutionScope::from(thread_id), agent, incoming, by)
                    .await?;
            }
            Admission::Resumed(received) if received.continued.is_empty() => {
                return self.approval_ack(thread_id, request);
            }
            Admission::Resumed(_) => {}
        }
        let at = after.map_or_else(Subscribe::join, Subscribe::after);
        self.subscribe(thread_id, at.until_idle()).await
    }

    /// Whether a named conversation exists and has not been deleted. An empty
    /// conversation can be opened with `append(thread, [])` without invoking a model.
    pub async fn thread_exists(&self, thread_id: &ThreadId) -> Result<bool> {
        thread_id.validate()?;
        Ok(self
            .inner
            .store
            .thread(&crate::ExecutionScope::from(thread_id))
            .await?
            .is_some_and(|t| t.deleted_at.is_none()))
    }

    /// Read one conversation run immediately. Applications must authorize access
    /// to the conversation before exposing the returned text or open questions.
    pub async fn run_snapshot(
        &self,
        thread: &ThreadId,
        run: &crate::RunId,
    ) -> Result<crate::RunSnapshot> {
        stonetread_agui::run_snapshot(self.inner.store.as_ref(), thread, run).await
    }

    /// The conversation as people see it, with the questions still open and the shared
    /// state. Serializes to the AG-UI shape.
    pub async fn snapshot(&self, thread_id: &ThreadId) -> Result<ThreadSnapshot> {
        thread_id.validate()?;
        let scope = crate::ExecutionScope::from(thread_id);

        stonetread_agui::snapshot(self.inner.store.as_ref(), &scope).await
    }

    /// Every stored message of the thread, hidden ones too, each with its `seq`, `visible` and
    /// `for_agent`.
    pub async fn stored_messages(&self, thread_id: &ThreadId) -> Result<Vec<StoredMessage>> {
        thread_id.validate()?;
        let scope = crate::ExecutionScope::from(thread_id);

        let messages = self.inner.store.messages(&MessageQuery::new(scope)).await?;
        stonetread_engine::visibility::ensure_thread(&*self.inner.store, thread_id).await?;
        Ok(messages)
    }

    /// Read one stored message in an authorized conversation. Its ID must match
    /// exactly, `visible` must be true and `for_agent` must be absent. Returns
    /// `None` if the conversation or that public message does not exist.
    ///
    /// This is a host read. The row includes the store's projection of metadata
    /// and tool calls. Authorize access separately and compare the expected author,
    /// role, content and metadata before treating an append as acknowledged.
    /// The ID alone does not prove that this was your message.
    ///
    /// The built-in stores seek by key. Without [`Store::supports_public_id_hint`],
    /// the runtime scans bounded sequence ranges through [`Store::messages`],
    /// including ranges whose results the application filtered out.
    ///
    /// # Errors
    /// Returns `INVALID_ID` for an invalid ID, `THREAD_DELETED` for a deleted
    /// conversation and `SHUT_DOWN` after shutdown. Store failures propagate.
    pub async fn public_message(
        &self,
        thread_id: &ThreadId,
        id: impl Into<crate::MessageId>,
    ) -> Result<Option<StoredMessage>> {
        self.open()?;
        crate::output::public_message(self.inner.store.as_ref(), thread_id, id.into()).await
    }

    /// Read visible user and assistant text, with source metadata, for a trusted host.
    /// The application must authorize `by` for this thread on every read, then apply
    /// its disclosure policy. The reader ID scopes continuation cursors only. Neither a
    /// cursor nor a thread ID establishes membership in the application.
    ///
    /// Use [`crate::MessageCursor::after`] or [`crate::MessageCursor::before`] to start.
    /// Each page scans 1 to [`crate::MAX_OUTPUT_PAGE_SCAN`] source positions, omitting
    /// incomplete, empty, agent-only and tool-call messages. Follow `next` even after
    /// an empty page. Both directions return messages in ascending order. A new
    /// conversation is empty, and deleting one invalidates reads.
    pub async fn read_message_page(
        &self,
        thread: &ThreadId,
        by: &Author,
        cursor: crate::MessageCursor,
        scan_limit: u32,
    ) -> Result<crate::MessagePage> {
        self.open()?;
        crate::output::message_page(self.inner.store.as_ref(), thread, by, cursor, scan_limit).await
    }

    /// Reads committed public assistant text in a conversation the application has authorized.
    ///
    /// Start with `None`. Pass the returned cursor to continue through the same snapshot;
    /// once it is exhausted, passing it again begins a new scan after the saved position.
    /// `scan_limit` bounds source message positions, so a page can be empty and have more
    /// positions to scan. Save the cursor together with accepted output; retrying from an
    /// older cursor can deliver the same `(thread_id, message seq)` again. Message sequences
    /// are independent of AG-UI event retention.
    ///
    /// # Errors
    /// `SHUT_DOWN` on a closed runtime, `INVALID_ID` for a malformed thread ID,
    /// `THREAD_NOT_FOUND` or `THREAD_DELETED` for a missing or deleted thread;
    /// `INVALID_ARGUMENT` for a mismatched cursor or a scan limit outside
    /// `1..=MAX_OUTPUT_PAGE_SCAN`.
    pub async fn read_output_page(
        &self,
        thread_id: &ThreadId,
        cursor: Option<&crate::OutputCursor>,
        scan_limit: u32,
    ) -> Result<crate::OutputPage> {
        self.open()?;
        crate::output::read_page(self.inner.store.as_ref(), thread_id, cursor, scan_limit).await
    }

    /// The thread's last event sequence number; 0 for a thread that does not exist.
    pub async fn last_event_seq(&self, thread_id: &ThreadId) -> Result<u64> {
        thread_id.validate()?;
        let scope = crate::ExecutionScope::from(thread_id);

        Ok(self
            .inner
            .store
            .thread(&scope)
            .await?
            .map_or(0, |thread| thread.last_event_seq))
    }

    /// One `ThreadUpdated` each time one of the threads' last event sequence number rises. It
    /// ends only at `shutdown` or when dropped. `SHUT_DOWN` once `shutdown()` has begun: while
    /// it runs and after it returned.
    pub async fn watch<I, T>(&self, threads: I) -> Result<ThreadWatch>
    where
        I: IntoIterator<Item = T>,
        T: Into<ThreadId>,
    {
        self.open()?;
        self.inner
            .subscriptions
            .watch(
                threads
                    .into_iter()
                    .map(|t| crate::ExecutionScope::from(t.into()))
                    .collect(),
            )
            .await
    }

    /// The named conversation summaries that match.
    pub async fn run_summaries(&self, query: RunSummaryQuery) -> Result<Vec<RunSummary>> {
        query.validate()?;
        self.inner.store.run_summaries(&query).await
    }

    /// The remembered approvals that match.
    pub async fn grants(&self, query: GrantQuery) -> Result<Vec<Grant>> {
        self.inner.engine.grants(&query).await
    }

    /// Puts in a remembered approval without a question. An unknown thread is
    /// `THREAD_NOT_FOUND`, a deleted one `THREAD_DELETED`.
    pub async fn grant(&self, grant: NewGrant) -> Result<Grant> {
        self.inner.engine.grant(grant).await
    }

    /// Revokes a remembered approval; one that is revoked or unknown is fine.
    pub async fn revoke_grant(&self, grant_id: GrantId, by: &Author) -> Result<()> {
        self.inner.engine.revoke_grant(grant_id, by).await
    }

    /// Archives the thread: no run, message or answer is taken any more (`THREAD_ARCHIVED`).
    pub async fn archive_thread(&self, thread_id: &ThreadId) -> Result<()> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner.engine.archive_thread(&scope).await
    }

    /// Deletes the thread: marks it and stops it, then removes its contents, its sub-agents'
    /// runs included. Its id cannot be used again (`THREAD_DELETED`).
    pub async fn delete_thread(&self, thread_id: &ThreadId) -> Result<()> {
        let scope = crate::ExecutionScope::from(thread_id);
        self.inner.engine.delete_thread(&scope).await
    }

    /// `SHUT_DOWN` once `shutdown()` has returned: the rule of the engine's calls, for the
    /// facade's own (`subscribe`, `watch`).
    fn open(&self) -> Result<()> {
        if self.inner.shut_down.initialized() {
            Err(Error::shut_down())
        } else {
            Ok(())
        }
    }

    /// Ends this process's part (api.md "끝내기"): first its subscriptions, so open SSE
    /// responses end; then the engine, which lets go of its runs (another process takes them
    /// at once); then the tailer. Call it before the HTTP server stops. Calling it again is
    /// fine: a call while the first is running waits for it.
    pub async fn shutdown(&self) {
        let inner = &self.inner;
        inner
            .shut_down
            .get_or_init(|| async {
                // operations.md "`shutdown`이 하는 일": "먼저 이 pod의 구독을 끝낸다".
                inner.subscriptions.close();
                inner.engine.shutdown().await;
                inner.tailer.close().await;
            })
            .await;
    }

    /// The test's handle on this Runtime: the write cycle, the lease, the sweep and the tailer
    /// by hand, and a process that dies or freezes (feature `testing`).
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn test_control(&self) -> crate::testing::TestControl {
        crate::testing::TestControl::new(
            self.inner.engine.test_control(),
            self.inner.tailer.clone(),
            self.inner.subscriptions.clone(),
        )
    }

    /// Prompt the local worker to revisit known waits after application access changes.
    /// This schedules checks, without granting or cancelling anything. Other workers
    /// independently rediscover waits from durable task state.
    pub fn recheck_waiting_tasks(&self) {
        self.inner.engine.recheck_waiting_tasks();
    }

    /// For `stonetread::testing::observers_delivered`:
    /// the engine's `observers_delivered` (no observer row left undelivered), raced with the
    /// failures this Runtime's observers met. While rows are left and an observer's last
    /// delivery failed, it fails at once with `OBSERVER_FAILED`, naming the observer and its
    /// error, instead of waiting through the engine's back-off. After `shutdown()` nothing is
    /// delivered here any more, and it returns at once: `Ok(())` when no row is left,
    /// `SHUT_DOWN` when rows are left (an `Ok` would tell a test "delivered" when it was not).
    pub(crate) async fn observers_delivered(&self) -> Result<()> {
        let inner = &self.inner;
        let interval = inner.engine.settings().flush_interval;
        let mut delivered = std::pin::pin!(inner.engine.observers_delivered());
        loop {
            let left = inner.store.undelivered_observers().await?;
            if left == 0 {
                return Ok(());
            }
            let failed = inner
                .observer_failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .next()
                .map(|(observer, error)| (observer.clone(), error.clone()));
            if let Some((observer, error)) = failed {
                return Err(Error::observer_failed(&observer, &error));
            }
            if inner.shut_down.initialized() {
                return Err(Error::new(
                    ErrorCode::ShutDown,
                    format!(
                        "this runtime has been shut down with {left} observer deliveries left; \
                         another process, or this one after a restart, delivers them"
                    ),
                ));
            }
            if let Ok(result) = tokio::time::timeout(interval, &mut delivered).await {
                return result;
            }
        }
    }
}
