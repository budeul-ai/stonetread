//! Agent execution, task control, and conversation persistence.

pub mod agui;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use stonetread_agui::{EventTailer, Subscriptions};
use stonetread_core::{
    AgentKey, Answer, Author, ClientToolResult, Error, ErrorCode, Grant, GrantId, GrantQuery,
    Message, MessageQuery, NewGrant, Result, RunRef, RunRequest, RunSummary, RunSummaryQuery,
    Store, StoredMessage, ThreadId,
};
use stonetread_engine::{AcceptedMessage, Engine, ExternalMessage, RunHandle};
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
    /// Answer an interruption with [`RunHandle::answer`], using the asking run.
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

    /// Start or reattach to an independent task. Use [`crate::TaskRequest::new`]
    /// for a private instruction or [`crate::TaskRequest::for_message`] to also
    /// publish a user message atomically. Retry with the same caller, ID, input
    /// and options. Separate IDs create independent cancellation scopes.
    pub async fn start_task(&self, request: crate::TaskRequest) -> Result<crate::TaskHandle> {
        self.inner.engine.start_task(request).await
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
    /// task. For [`crate::TaskRequest::for_message`], pass the message ID.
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

    /// Open a task together with the snapshot used to validate the handle.
    /// As for [`Self::task_handle`], authorize the conversation first.
    pub async fn open_task(
        &self,
        thread: &ThreadId,
        id: &str,
    ) -> Result<(crate::TaskHandle, crate::TaskSnapshot)> {
        self.inner.engine.open_task(thread, id).await
    }

    /// Fetch only the trees attached to these submission IDs, including
    /// finished tasks. Duplicate and absent keys add no rows. Like [`Self::tasks`],
    /// the result is private to the trusted host and ordered by root and task.
    pub async fn tasks_for_requests(
        &self,
        thread: &ThreadId,
        ids: &[&str],
    ) -> Result<Vec<crate::TaskSnapshot>> {
        self.inner.engine.tasks_for_requests(thread, ids).await
    }

    /// Read the conversation's root tasks and their children. This includes
    /// private instructions and results, so check access before exposing it.
    pub async fn tasks(&self, thread: &ThreadId) -> Result<Vec<crate::TaskSnapshot>> {
        self.inner.engine.tasks(thread).await
    }

    /// Read the same private history as [`Self::tasks`] for up to 100 conversations.
    /// Authorize each conversation first and check access before sharing results.
    /// Each result occupies its input position, including empty and repeated threads.
    /// A deleted conversation fails the entire read with `THREAD_DELETED`.
    pub async fn tasks_by_thread(
        &self,
        threads: &[ThreadId],
    ) -> Result<Vec<Vec<crate::TaskSnapshot>>> {
        self.open()?;
        self.inner.engine.tasks_by_thread(threads).await
    }

    // A watch must not keep the last Runtime handle alive. The engine can
    // still read tasks while ThreadWatch owns the subscription lifetime.
    pub(crate) fn task_watch_parts(&self) -> (Engine, Arc<dyn Store>) {
        (self.inner.engine.clone(), self.inner.store.clone())
    }

    /// Read the authenticated requester's execution status and committed token counts.
    /// Includes synchronous children and asynchronous team turns. The application must
    /// check access to the conversation and supply the authenticated author.
    pub async fn thread_usage(&self, thread: &ThreadId, by: &Author) -> Result<crate::ThreadUsage> {
        self.inner.store.thread_usage(thread, by).await
    }

    /// Reserve an ordered plan with one public user message. Reuse its ID on retry.
    pub async fn dispatch(
        &self,
        thread: &ThreadId,
        message: Message,
        plan: crate::dispatch::DispatchPlan,
    ) -> Result<crate::dispatch::DispatchHandle> {
        self.inner.engine.dispatch(thread, message, plan).await
    }

    /// Reopen an existing plan by its original user message ID.
    pub async fn dispatch_handle(
        &self,
        thread: &ThreadId,
        id: impl Into<crate::MessageId>,
    ) -> Result<crate::dispatch::DispatchHandle> {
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
    /// use stonetread::ExternalMessage;
    ///     ///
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

    /// Pending approvals, policy inputs and retries for one authenticated user.
    /// The host checks tenant access and current audience before displaying
    /// each card. Additional filters only narrow that selection. Use an
    /// explicit thread or run with custom visibility or answer callbacks.
    /// The engine rechecks answer authority at submission.
    pub fn questions_for(&self, by: &Author) -> crate::QuestionsFor {
        self.inner.engine.questions_for(by)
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

    /// Read progress for selected (run, authenticated requester) pairs in
    /// input order. Unknown and inaccessible runs yield `None` in their
    /// position. As with [`RunHandle::progress`], authorize each scope first.
    pub async fn run_progress(
        &self,
        runs: &[(RunRef, Author)],
    ) -> Result<Vec<Option<crate::RunProgress>>> {
        self.inner.engine.run_progress(runs).await
    }

    /// Reattach by identity, including after a restart. This performs no I/O
    /// and does not establish existence or access. Its status snapshot is None.
    /// Call [`RunHandle::current_status`] to check this exact identity or
    /// [`RunHandle::progress`] to follow an authenticated caller's continuations.
    /// Reads validate the reference and report missing or deleted runs.
    #[must_use]
    pub fn run_handle(&self, run: &RunRef) -> RunHandle {
        self.inner.engine.run_handle(run)
    }

    /// Every task the thread handed to a sub-agent with `delegate_task`, oldest first: the call, the
    /// sub-agent, the parent's run, the child run and its status now (subagents.md "앱이 읽는
    /// 것"). `RunHandle::wait` waits for a child; `RunHandle::messages` reads what it wrote.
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
        let mut rows = self
            .public_messages(&[(thread_id.clone(), id.into())])
            .await?;
        Ok(rows.pop().flatten())
    }

    /// Read up to 100 exact conversation/message pairs, preserving order and duplicates.
    ///
    /// As with [`Self::public_message`], authorize every conversation first. This host
    /// read includes projected metadata and tool calls. Recheck access before disclosing
    /// content or files. Hidden, agent-only and missing messages each return `None`.
    /// An empty request returns an empty vector. Built-in stores batch these reads.
    ///
    /// # Errors
    /// A deleted conversation fails the entire request with `THREAD_DELETED`. Invalid
    /// IDs, more than 100 pairs, shutdown and store errors also fail the whole read.
    pub async fn public_messages(
        &self,
        keys: &[(ThreadId, crate::MessageId)],
    ) -> Result<Vec<Option<StoredMessage>>> {
        self.open()?;
        crate::output::public_messages(self.inner.store.as_ref(), keys).await
    }

    /// Read visible user and assistant text, with source metadata, for a trusted host.
    /// The application must authorize `by` for this thread on every read, then apply
    /// its disclosure policy. File references are reauthorized for this reader. Neither a
    /// cursor nor a thread ID establishes membership in the application.
    ///
    /// Use [`crate::output::MessageCursor::after`] or [`crate::output::MessageCursor::before`] to start.
    /// Each page scans 1 to [`crate::output::MAX_OUTPUT_PAGE_SCAN`] source positions, omitting
    /// incomplete, empty, agent-only and tool-call messages. Follow `next` even after
    /// an empty page. Both directions return messages in ascending order. A new
    /// conversation is empty, and deleting one invalidates reads.
    pub async fn read_message_page(
        &self,
        thread: &ThreadId,
        by: &Author,
        cursor: crate::output::MessageCursor,
        scan_limit: u32,
    ) -> Result<crate::output::MessagePage> {
        self.open()?;
        let page =
            crate::output::message_page(self.inner.store.as_ref(), thread, by, cursor, scan_limit)
                .await?;
        if self.check_page_files(thread, by, &page).await? {
            stonetread_engine::visibility::ensure_thread(self.inner.store.as_ref(), thread).await?;
        }
        Ok(page)
    }

    /// Inspect the last source position in up to 100 authorized conversations.
    /// Equivalent to [`Self::read_message_page`] with `MessageCursor::before(u64::MAX)`
    /// and a scan limit of one, in input order including duplicates. If the last
    /// position is hidden, use that page's `next` cursor to continue walking back.
    ///
    /// Authorize every thread for this reader before calling and recheck access
    /// before publishing. Deletion or a file access error fails the entire batch.
    pub async fn latest_message_pages(
        &self,
        threads: &[ThreadId],
        by: &Author,
    ) -> Result<Vec<crate::output::MessagePage>> {
        self.open()?;
        let store = self.inner.store.as_ref();
        let pages = crate::output::latest_pages(store, threads, by).await?;
        for (thread, page) in threads.iter().zip(&pages) {
            self.check_page_files(thread, by, page).await?;
        }
        stonetread_engine::visibility::ensure_threads(store, threads).await?;
        Ok(pages)
    }

    async fn check_page_files(
        &self,
        thread: &ThreadId,
        by: &Author,
        page: &crate::output::MessagePage,
    ) -> Result<bool> {
        let mut checked = false;
        for message in &page.messages {
            if !message.parts.is_empty() {
                let files = message.attachments().cloned().collect::<Vec<_>>();
                self.inner
                    .engine
                    .check_file_access(thread, by, &files)
                    .await?;
                checked |= !files.is_empty();
            }
        }
        Ok(checked)
    }

    /// Download one exact file edition after the host authorized this thread.
    /// The file store must verify membership, ownership and current read access.
    pub async fn read_file(
        &self,
        thread: &ThreadId,
        by: &Author,
        file: &crate::FileRef,
    ) -> Result<Vec<u8>> {
        self.open()?;
        self.inner.engine.read_file(thread, by, file).await
    }

    /// Reads committed public answers for a trusted host. Authorize the thread before
    /// calling and recheck file access before exposing references to a reader. For
    /// a reader-specific page use [`Self::read_message_page`].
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
        cursor: Option<&crate::output::OutputCursor>,
        scan_limit: u32,
    ) -> Result<crate::output::OutputPage> {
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
        let interval = inner.engine.settings().worker.flush_interval;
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
