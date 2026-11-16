//! `Runtime`: every method of api.md "`Runtime`" (phase 7 brief 2.2). It assembles the parts
//! and adds nothing to what they do (overview.md "조립은 `Runtime`이 한다").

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
use stonetread_engine::{Engine, Incoming, Received, RunHandle};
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
    engine: Engine,
    /// The raw store: the output part and the reads here use it; the engine writes through
    /// `Waking`.
    store: Arc<dyn Store>,
    subscriptions: Subscriptions,
    tailer: EventTailer,
    /// The one shutdown of this Runtime: a second call waits for the first (brief 2.2).
    shut_down: OnceCell<()>,
    /// Each observer whose last delivery here failed, with its error: what
    /// `testing::observers_delivered` reports (review F5).
    observer_failures: Mutex<BTreeMap<String, String>>,
}

impl Inner {
    pub(crate) fn new(
        engine: Engine,
        store: Arc<dyn Store>,
        subscriptions: Subscriptions,
        tailer: EventTailer,
    ) -> Self {
        Self {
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

/// The last `Runtime` is dropped (review F1, brief 2.10): the subscriptions end; the engine stops
/// at once without waiting (`Engine::shutdown_now`: nothing more starts or is taken over, the
/// bodies stop, the runs held here are let go for another process); the tailer is told to stop.
/// `shutdown()` stays the way to end gracefully; after it this does nothing.
impl Drop for Inner {
    fn drop(&mut self) {
        if self.shut_down.initialized() {
            return;
        }
        self.subscriptions.close();
        // The engine logs the one warning when runs were held here (brief 2.10).
        self.engine.shutdown_now();
        // `close()` cancels the tailer's token before its first await; its task then ends by
        // itself. Polled once, never awaited: a drop does not block.
        let _ = self.tailer.close().now_or_never();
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
    /// A builder with every setting at its default (api.md "`Runtime`").
    pub fn builder() -> RuntimeBuilder {
        RuntimeBuilder::new()
    }

    pub(crate) fn from_inner(inner: Arc<Inner>) -> Self {
        Self { inner }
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
    /// request's `tools` is empty (the dogfooding ruling D1b). A run started for the new
    /// messages takes `received.client_tools` as given with `RunRequest::client_tools(..)`, an
    /// empty list included; left out, a run inherits the client tools of the run it continues.
    pub async fn receive(
        &self,
        thread_id: &ThreadId,
        request: &RunAgentInput,
        by: &Author,
    ) -> Result<Received> {
        thread_id.validate()?;
        by.validate()?;
        let read =
            stonetread_agui::read_request(self.inner.store.as_ref(), thread_id, request).await?;
        let incoming = Incoming {
            answers: read.answers,
            tool_results: read.tool_results,
            messages: read.messages,
            client_tools: read.client_tools,
        };
        self.inner.engine.receive(thread_id, incoming, by).await
    }

    /// Starts a run, or queues it behind the thread's running run, or merges it into the same
    /// person's running run of the same agent. Returns at once; the run goes on whether the
    /// handle is kept or not.
    pub async fn run(&self, request: RunRequest) -> Result<RunHandle> {
        self.inner.engine.run(request).await
    }

    /// Adds messages without a run. Returns the thread's last message sequence number. A
    /// message that answers a question that does not wait must have an author.
    pub async fn append(
        &self,
        thread_id: &ThreadId,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<u64> {
        self.inner
            .engine
            .append(thread_id, messages.into_iter().collect())
            .await
    }

    /// Answers questions as `by`. Returns the handle of the run that carries the first answer
    /// on (or reads it). `QUESTION_NOT_PENDING` for a question that is closed or unknown,
    /// `ANSWER_NOT_ALLOWED` when `by` may not answer it; then nothing is stored.
    pub async fn answer(
        &self,
        thread_id: &ThreadId,
        answers: impl IntoIterator<Item = Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        self.inner
            .engine
            .answer(thread_id, answers.into_iter().collect(), by)
            .await
    }

    /// Hands in client tool results. Returns one handle per run that carries on. A second
    /// result for the same call is ignored.
    pub async fn submit_tool_results(
        &self,
        thread_id: &ThreadId,
        results: impl IntoIterator<Item = ClientToolResult>,
    ) -> Result<Vec<RunHandle>> {
        self.inner
            .engine
            .submit_tool_results(thread_id, results.into_iter().collect())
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

    /// Stops every running and queued run of the thread. A thread nobody wrote in yet is fine:
    /// there is nothing to stop.
    pub async fn cancel_thread(&self, thread_id: &ThreadId) -> Result<()> {
        self.inner.engine.cancel_thread(thread_id).await
    }

    /// The thread's events from `at`, in order; `agui::sse(subscription)` puts them on an SSE
    /// response. A stream: `next().await` is `Option<Result<Frame>>`.
    ///
    /// # Errors
    ///
    /// `SHUT_DOWN` once `shutdown()` has begun: while it runs (its first step closes the
    /// subscriptions) and after it returned.
    pub async fn subscribe(&self, thread_id: &ThreadId, at: Subscribe) -> Result<Subscription> {
        self.open()?;
        self.inner.subscriptions.subscribe(thread_id, at).await
    }

    /// One agent answers one AG-UI request: stores the request as [`receive`](Self::receive)
    /// does, starts a run of `agent` when the request brought a new message of the person, and
    /// returns the thread's events for the response. `agui::sse(events)` puts them on an SSE
    /// response; plain code reads them with `next().await`.
    ///
    /// It is these calls and nothing else:
    ///
    /// ```text
    /// let received = runtime.receive(thread_id, request, by).await?;
    /// if !received.messages.is_empty() {
    ///     runtime.run(RunRequest::new(thread_id, agent)
    ///         .client_tools(received.client_tools)
    ///         .requested_by(by.clone())).await?;
    /// }
    /// runtime.subscribe(thread_id, start.until_idle()).await   // start: after(n), or join
    /// ```
    ///
    /// - `thread_id` is the caller's. The request's own `threadId` is not read.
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
    /// - Storing the request and starting the run are two writes. If the process ends, or the
    ///   store fails, between them, `respond` returns the error (or nothing at all), the message
    ///   is stored, and no run answers it. The same request sent again brings no new message and
    ///   starts no run; the next run in the thread, when the person writes again, reads the
    ///   message. An application that must not leave a message unanswered calls `receive` and
    ///   `run` itself, and calls `run` again when it fails.
    ///
    /// For several agents, an agent chosen per message, an order between runs (`starts_after`),
    /// a filter on the screen's tools, picked skills, a run id of your own, or no stream, call
    /// `receive`, `run` and `subscribe` yourself.
    ///
    /// # Errors
    ///
    /// `INVALID_ID` for a malformed `agent` key, before anything is stored. Then what `receive`
    /// returns, with nothing of the request stored: among them `ANSWER_NOT_ALLOWED` and
    /// `REMEMBER_NOT_OFFERED`. Then what `run` and `subscribe` return (`SHUT_DOWN`,
    /// `THREAD_DELETED`, `STORE_FAILED`), with the request stored: a run that was queued goes on.
    pub async fn respond(
        &self,
        thread_id: &ThreadId,
        agent: impl Into<AgentKey>,
        request: &RunAgentInput,
        by: &Author,
        after: Option<u64>,
    ) -> Result<Subscription> {
        let agent = agent.into();
        // Before anything is stored: `run` would refuse the key after `receive` had stored the
        // request.
        agent.validate()?;
        let received = self.receive(thread_id, request, by).await?;
        if !received.messages.is_empty() {
            self.run(
                RunRequest::new(thread_id, agent)
                    .client_tools(received.client_tools)
                    .requested_by(by.clone()),
            )
            .await?;
        }
        let at = after.map_or_else(Subscribe::join, Subscribe::after);
        self.subscribe(thread_id, at.until_idle()).await
    }

    /// The conversation as people see it, with the questions still open and the shared
    /// state. Serializes to the AG-UI shape.
    pub async fn snapshot(&self, thread_id: &ThreadId) -> Result<ThreadSnapshot> {
        thread_id.validate()?;
        stonetread_agui::snapshot(self.inner.store.as_ref(), thread_id).await
    }

    /// Every stored message of the thread, hidden ones too, each with its `seq`, `visible` and
    /// `for_agent`.
    pub async fn stored_messages(&self, thread_id: &ThreadId) -> Result<Vec<StoredMessage>> {
        thread_id.validate()?;
        self.inner
            .store
            .messages(&MessageQuery::new(thread_id))
            .await
    }

    /// The thread's last event sequence number; 0 for a thread that does not exist.
    pub async fn last_event_seq(&self, thread_id: &ThreadId) -> Result<u64> {
        thread_id.validate()?;
        Ok(self
            .inner
            .store
            .thread(thread_id)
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
            .watch(threads.into_iter().map(Into::into).collect())
            .await
    }

    /// The run summaries that match.
    pub async fn run_summaries(&self, query: RunSummaryQuery) -> Result<Vec<RunSummary>> {
        if let Some(agent) = &query.agent {
            agent.validate()?;
        }
        for thread_id in query.threads.iter().flatten() {
            thread_id.validate()?;
        }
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
        self.inner.engine.archive_thread(thread_id).await
    }

    /// Deletes the thread: marks it and stops it, then removes its contents. Its id cannot be
    /// used again (`THREAD_DELETED`).
    pub async fn delete_thread(&self, thread_id: &ThreadId) -> Result<()> {
        self.inner.engine.delete_thread(thread_id).await
    }

    /// `SHUT_DOWN` once `shutdown()` has returned: the rule of the engine's calls, for the
    /// facade's own (`subscribe`, `watch`; brief 2.10).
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

    /// For `stonetread::testing::observers_delivered` (brief 2.8, review F5; the lead's ruling):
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
