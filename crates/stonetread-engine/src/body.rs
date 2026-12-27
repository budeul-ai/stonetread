//! `RunBody` defines how the lifecycle drives the agent loop. Tests can supply a scripted body.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    AgentKey, Author, CompactionRecord, Error, ExecutionScope, Grant, GrantId, GrantLookup,
    JsonObject, MessageId, MessageQuery, ModelCallRecord, QuestionQuery, QuestionRecord, RunFinish,
    RunQuery, RunRecord, RunRef, RunSummary, RunSummaryQuery, Store, StoreFuture, StoredMessage,
    ToolCallId, ToolCallQuery, ToolCallRecord,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::clock::LocalClock;
use crate::settings::EngineSettings;
use crate::writer::{Command, Key, RunPort};

/// What a run does once this process owns it, from where the store says it stands. The
/// lifecycle calls it when a run is started or taken over here. A body never calls a fenced
/// store method directly: it writes through [`OwnedRun::port`].
pub trait RunBody: Send + Sync + 'static {
    /// Runs the run until it ends, is handed over, or is lost.
    fn run(&self, run: OwnedRun) -> BoxFuture<'static, RunEnd>;
}

/// A run this process owns, as the lifecycle hands it to a [`RunBody`].
pub struct OwnedRun {
    /// As `start_run` or `take_over` returned it: the attempt is this process's.
    pub record: RunRecord,
    /// Started here, or taken over (with what the earlier owner's events say).
    pub ownership: Ownership,
    /// The run's handle on the engine's writer.
    pub port: RunPort,
    /// Stop, shutdown, loss, and this process's view of its lease.
    pub signals: RunSignals,
    /// The engine's settings.
    pub settings: Arc<EngineSettings>,
    /// For reads (messages, tool calls, questions, the asking run's snapshot). Read methods
    /// only: a direct fenced write by a body would make the writer's next write
    /// `AlreadyApplied` for a write it never made.
    pub store: StoreReads,
    /// The engine, for what a run admits outside itself: its sub-agents' runs.
    pub(crate) engine: std::sync::Weak<crate::engine::Inner>,
}

/// The store's read methods, and nothing else. Cheap to clone.
///
/// A body cannot reach a fenced method through it:
///
/// ```compile_fail
/// fn write(store: &stonetread_engine::StoreReads, run: &stonetread_core::RunRef) {
///     let _ = store.release_run(run, "pod", 1, stonetread_core::Release::HandOver);
/// }
/// ```
#[derive(Clone)]
pub struct StoreReads {
    store: Arc<dyn Store>,
}

impl std::fmt::Debug for StoreReads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreReads").finish_non_exhaustive()
    }
}

impl StoreReads {
    stonetread_core::forward_store_methods!((pub(crate) store); event_pages);

    pub(crate) fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    pub(crate) fn now(&self) -> StoreFuture<'_, time::UtcDateTime> {
        self.store.now()
    }

    pub(crate) fn tool_invocation<'a>(
        &'a self,
        root: &'a stonetread_core::RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::ToolInvocation>> {
        self.store.tool_invocation(root)
    }

    pub(crate) fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<Value>> {
        self.store.scope_state(scope)
    }

    pub(crate) fn grant_approver<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        grant_id: GrantId,
    ) -> StoreFuture<'a, Option<Author>> {
        self.store.grant_approver(scope, agent, grant_id)
    }

    /// A named conversation's row for a custom test body.
    #[cfg(feature = "testing")]
    pub fn thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<stonetread_core::ThreadRecord>> {
        self.store.thread(scope)
    }

    /// A run, or `None`.
    pub fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        self.store.run(run)
    }

    /// A thread's runs that match the query.
    pub fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        self.store.runs(query)
    }

    pub(crate) fn task_journal<'a>(
        &'a self,
        link: &'a stonetread_core::TeamLink,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<stonetread_core::store::TaskJournal>> {
        self.store.task_journal(&link.thread, &link.task, by)
    }

    pub(crate) async fn ensure_visible(&self, run: &RunRecord) -> stonetread_core::Result<()> {
        crate::visibility::ensure_run(self.store.as_ref(), run).await
    }

    pub(crate) fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a stonetread_core::RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::RunId>> {
        self.store.first_continuation(scope, agent, asking)
    }

    /// A thread's messages that match the query.
    pub fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        self.store.messages(query)
    }

    /// A thread's tool calls that match the query.
    pub fn tool_calls<'a>(
        &'a self,
        query: &'a ToolCallQuery,
    ) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        self.store.tool_calls(query)
    }

    /// A thread's questions that match the query.
    pub fn questions<'a>(
        &'a self,
        query: &'a QuestionQuery,
    ) -> StoreFuture<'a, Vec<QuestionRecord>> {
        self.store.questions(query)
    }

    pub(crate) fn dispatch_links<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        inputs: &'a [MessageId],
    ) -> StoreFuture<'a, Vec<(stonetread_core::RunId, MessageId)>> {
        self.store.dispatch_links(scope, inputs)
    }

    pub(crate) fn dispatch_snapshot<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        id: &'a MessageId,
    ) -> StoreFuture<'a, stonetread_core::DispatchSnapshot> {
        self.store.dispatch_snapshot(thread, id)
    }

    /// The latest compaction summary of the agent in the thread.
    pub fn latest_compaction<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        self.store.latest_compaction(scope, agent)
    }

    /// Run summaries that match the query.
    pub fn run_summaries<'a>(
        &'a self,
        query: &'a RunSummaryQuery,
    ) -> StoreFuture<'a, Vec<RunSummary>> {
        self.store.run_summaries(query)
    }

    /// A run's model calls, in order.
    pub fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        self.store.model_calls(run)
    }

    /// The live remembered approval that matches, if any.
    pub fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        self.store.find_grant(lookup)
    }
}

/// How this process came to own the run.
// One per run this process takes on: its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Ownership {
    /// Started here from the queue.
    Started,
    /// Taken over from another process; the output repair is done (runtime.md "담당과 인계").
    /// `record.agent_snapshot` is `None` when the earlier owner died before preparing the run:
    /// the body then prepares as at a start.
    TakenOver(OutputSoFar),
}

/// What a run's stored events say about its output, read back when it is taken over
/// (output.md "pod가 run을 인계받았을 때").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputSoFar {
    /// The shared state of the last `State` event; `None`: the run changed nothing.
    pub state: Option<Value>,
    /// The latest content of each activity message the run changed, on the stored base:
    /// message, kind, content.
    pub activities: Vec<(MessageId, String, JsonObject)>,
    /// A text message started and not finished on the wire, with the text that went out.
    pub open_text: Option<(MessageId, String)>,
    /// A reasoning message started and not finished on the wire, with the text that went out.
    pub open_reasoning: Option<(MessageId, String)>,
    /// Text messages finished on the wire whose step was not written.
    pub unstored_text: Vec<(MessageId, String)>,
    /// Reasoning messages finished on the wire whose step was not written.
    pub unstored_reasoning: Vec<(MessageId, String)>,
    /// Tool calls started and not finished on the wire.
    pub open_tool_calls: Vec<ToolCallId>,
    /// Steps started and not finished on the wire.
    pub open_steps: Vec<String>,
    /// Sub-agents announced and not closed on the wire, with their agents.
    pub open_subagents: Vec<(stonetread_core::RunId, AgentKey)>,
    /// Every sub-agent the run announced (`SUBAGENT_STARTED`), closed or not.
    pub told_subagents: Vec<stonetread_core::RunId>,
}

/// How a body ended.
// One per run's end: its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnd {
    /// Finish the run. The lifecycle sets `observers`, `observer_hold` and
    /// `client_tool_timeout`, puts the events still unwritten before `events`, and adds the
    /// terminal event.
    Finished(RunFinish),
    /// Shutdown: the step in progress is written; hand the run over.
    Released,
    /// A port call returned [`RunLost`], `signals.lost()` fired, or `may_start_work()` was
    /// false.
    Lost,
}

/// A port call found that the run is not this process's any more (`Lost`, `OutOfStep`, its
/// row is gone, or the store kept failing). Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLost;

impl std::fmt::Display for RunLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the run is no longer this process's")
    }
}

impl std::error::Error for RunLost {}

/// What tells a body to stop, hand over or give up, and how much of its lease is left.
/// Cheap to clone.
///
/// Bound to one attempt: signals of an attempt this engine no longer holds stay as
/// they were, and nothing done for a later attempt fires them.
#[derive(Clone)]
pub struct RunSignals {
    hook_timeout: Option<Duration>,
    cancel: CancellationToken,
    release: CancellationToken,
    lost: CancellationToken,
    /// What a tool's context carries: a stop, a loss here, the shutdown deadline (review C.3).
    tools: CancellationToken,
    /// A stop hurries the run's text at once.
    hurry: Option<(mpsc::UnboundedSender<Command>, Key)>,
    view: Arc<LeaseView>,
    /// A write the store refused with a code other than `STORE_FAILED`: the lifecycle ends the
    /// run as failed with `INTERNAL` once the body has stopped.
    refused: Arc<Mutex<Option<Error>>>,
    /// Whether the loss of this attempt has been logged (once, by whoever sees it first).
    lost_told: Arc<AtomicBool>,
    /// This process is deleting the run's thread: its loss is the delete's doing (D30).
    thread_deleted: Arc<AtomicBool>,
}

/// This process's own reckoning of one run's lease (runtime.md "run을 맡은 쪽도 자기 기한을
/// 본다").
struct LeaseView {
    clock: LocalClock,
    duration: Duration,
    margin: Duration,
    /// The local time the last successful renewal (or the start) was sent.
    renewed_at: Mutex<Instant>,
}

impl RunSignals {
    pub(crate) fn new(clock: LocalClock, settings: &EngineSettings, renewed_at: Instant) -> Self {
        Self {
            hook_timeout: settings.hook_timeout,
            cancel: CancellationToken::new(),
            release: CancellationToken::new(),
            lost: CancellationToken::new(),
            tools: CancellationToken::new(),
            hurry: None,
            view: Arc::new(LeaseView {
                clock,
                duration: settings.lease_duration,
                margin: settings.lease_margin(),
                renewed_at: Mutex::new(renewed_at),
            }),
            refused: Arc::new(Mutex::new(None)),
            lost_told: Arc::new(AtomicBool::new(false)),
            thread_deleted: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The writer's slot this run's stop hurries.
    pub(crate) fn with_writer(mut self, writer: mpsc::UnboundedSender<Command>, key: Key) -> Self {
        self.hurry = Some((writer, key));
        self
    }

    pub(crate) fn hook_timeout(&self) -> Option<Duration> {
        self.hook_timeout
    }

    /// A stop was requested (runtime.md "중지").
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Resolves when a stop is requested.
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    /// The token a tool's context carries (`cx.cancelled()`). It fires on a stop, at once when
    /// the run is lost on this engine, and when the shutdown deadline passes; not at the release
    /// signal itself, so tools get until the deadline (review C.3).
    #[must_use]
    pub fn cancel_token(&self) -> CancellationToken {
        self.tools.clone()
    }

    /// The engine shuts down: finish the step in progress, let it be written, then return
    /// [`RunEnd::Released`]. Start no new step (runtime.md "배포할 때").
    #[must_use]
    pub fn should_release(&self) -> bool {
        self.release.is_cancelled()
    }

    #[cfg(feature = "testing")]
    /// Resolves when the engine starts to shut down.
    pub async fn released(&self) {
        self.release.cancelled().await;
    }

    /// The run is someone else's now; nothing more may be written. Return [`RunEnd::Lost`].
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.is_cancelled()
    }

    /// Resolves when the run is lost.
    pub async fn lost(&self) {
        self.lost.cancelled().await;
    }

    /// At least the lease margin (a renewal interval) of the lease is left on this process's
    /// own reckoning. A body checks it before a model request or a tool; when it is false the
    /// body returns [`RunEnd::Lost`] without writing again.
    #[must_use]
    pub fn may_start_work(&self) -> bool {
        !self.is_lost() && self.lease_left() >= self.view.margin
    }

    /// What is left of the lease on this process's own reckoning.
    #[must_use]
    pub fn lease_left(&self) -> Duration {
        let renewed_at = *self
            .view
            .renewed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let passed = self.view.clock.now().saturating_duration_since(renewed_at);
        self.view.duration.saturating_sub(passed)
    }

    pub(crate) fn renewed(&self, at: Instant) {
        let mut renewed_at = self
            .view
            .renewed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if at > *renewed_at {
            *renewed_at = at;
        }
    }

    pub(crate) fn fire_cancel(&self) {
        self.cancel.cancel();
        self.tools.cancel();
        if let Some((writer, key)) = &self.hurry {
            let _ = writer.send(Command::Hurry(key.clone()));
        }
    }

    pub(crate) fn fire_release(&self) {
        self.release.cancel();
    }

    /// The attempt is not this process's any more: its body and tools are told, and one WARN line
    /// says why.
    pub(crate) fn fire_lost(&self, run: &RunRef, attempt: u32, why: &str) {
        self.tell_lost(run, attempt, why);
        self.lost.cancel();
        self.tools.cancel();
    }

    /// Marks (or, when the delete failed, unmarks) the attempt's thread as being deleted by this
    /// process (D30).
    pub(crate) fn mark_thread_deleted(&self, deleted: bool) {
        self.thread_deleted.store(deleted, Ordering::SeqCst);
    }

    /// The one WARN line of a lost attempt, unless it was logged already. An attempt this process
    /// lost by deleting its thread is a normal end: one INFO line says so (D30).
    pub(crate) fn tell_lost(&self, run: &RunRef, attempt: u32, why: &str) {
        if self.lost_told.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.thread_deleted.load(Ordering::SeqCst) {
            tracing::info!(
                thread = %run.scope,
                run = %run.run_id,
                attempt,
                "the run's thread was deleted; stopping its body"
            );
        } else {
            tracing::warn!(
                thread = %run.scope,
                run = %run.run_id,
                attempt,
                why,
                "run lease lost; stopping its body"
            );
        }
    }

    /// The shutdown deadline passed: the tools are told to stop.
    pub(crate) fn fire_deadline(&self) {
        self.tools.cancel();
    }

    /// A write was refused: the body is told to stop as if the run were lost, and the lifecycle
    /// keeps the error to finish the run with.
    pub(crate) fn fire_refused(&self, error: Error) {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(error);
        self.lost.cancel();
        self.tools.cancel();
    }

    /// The write that was refused, if one was.
    pub(crate) fn refusal(&self) -> Option<Error> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl std::fmt::Debug for RunSignals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunSignals")
            .field("cancelled", &self.is_cancelled())
            .field("released", &self.should_release())
            .field("lost", &self.is_lost())
            .field("lease_left", &self.lease_left())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use stonetread_core::ClockOffset;

    use super::*;

    #[test]
    fn work_may_start_only_with_a_renewal_interval_of_lease_left() {
        let offset = ClockOffset::new();
        let clock = LocalClock::new(offset.clone());
        let signals = RunSignals::new(clock.clone(), &EngineSettings::default(), clock.now());
        assert!(signals.may_start_work());
        offset.advance(Duration::from_secs(9));
        assert!(signals.may_start_work(), "6 s left");
        offset.advance(Duration::from_secs(2));
        assert!(!signals.may_start_work(), "4 s left");
        signals.renewed(clock.now());
        assert!(signals.may_start_work());
        let run = RunRef {
            scope: "t".into(),
            run_id: "r".into(),
        };
        signals.fire_lost(&run, 1, "a test");
        assert!(!signals.may_start_work());
    }
}
