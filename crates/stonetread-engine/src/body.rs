//! The boundary between the run lifecycle and what a run does: [`RunBody`] and what it is
//! handed. Phase 4's agent loop implements it; the lifecycle's tests give a scripted stand-in.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(feature = "testing")]
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    AgentKey, CompactionRecord, Error, Grant, GrantLookup, JsonObject, MessageId, MessageQuery,
    ModelCallRecord, QuestionQuery, QuestionRecord, RunFinish, RunQuery, RunRecord, RunRef,
    RunSummary, RunSummaryQuery, Store, StoreFuture, StoredMessage, ThreadId, ThreadRecord,
    ToolCallId, ToolCallQuery, ToolCallRecord,
};
// What only the lifecycle tests' scripted body reads.
#[cfg(feature = "testing")]
use stonetread_core::{GrantQuery, StoredConversation, StoredEvent};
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
    /// `AlreadyApplied` for a write it never made (review E15, 7A.76).
    pub store: StoreReads,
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
    pub(crate) fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    #[cfg(feature = "testing")]
    /// The store's clock.
    pub fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        self.store.now()
    }

    /// A thread's row.
    pub fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        self.store.thread(thread_id)
    }

    /// A run, or `None`.
    pub fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        self.store.run(run)
    }

    /// A thread's runs that match the query.
    pub fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        self.store.runs(query)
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

    #[cfg(feature = "testing")]
    /// Events with `after_seq < seq <= through_seq` (or to the end), in order, at most `limit`.
    pub fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        self.store.events(thread_id, after_seq, through_seq, limit)
    }

    /// The latest compaction summary of the agent in the thread.
    pub fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        self.store.latest_compaction(thread_id, agent)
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

    #[cfg(feature = "testing")]
    /// Remembered approvals that match the query.
    pub fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        self.store.grants(query)
    }

    #[cfg(feature = "testing")]
    /// A thread's row, visible messages and open questions, read at one moment.
    pub fn conversation<'a>(
        &'a self,
        thread_id: &'a ThreadId,
    ) -> StoreFuture<'a, StoredConversation> {
        self.store.conversation(thread_id)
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
/// Bound to one attempt (review E1): signals of an attempt this engine no longer holds stay as
/// they were, and nothing done for a later attempt fires them.
#[derive(Clone)]
pub struct RunSignals {
    cancel: CancellationToken,
    release: CancellationToken,
    lost: CancellationToken,
    /// What a tool's context carries: a stop, a loss here, the shutdown deadline (review C.3).
    tools: CancellationToken,
    /// A stop hurries the run's text at once (the phase 3 brief's 2.5 rule 9).
    hurry: Option<(mpsc::UnboundedSender<Command>, Key)>,
    view: Arc<LeaseView>,
    /// A write the store refused with a code other than `STORE_FAILED`: the lifecycle ends the
    /// run as failed with `INTERNAL` once the body has stopped.
    refused: Arc<Mutex<Option<Error>>>,
    /// Whether the loss of this attempt has been logged (once, by whoever sees it first;
    /// dogfooding D4, 7A.100).
    lost_told: Arc<AtomicBool>,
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
        }
    }

    /// The writer's slot this run's stop hurries.
    pub(crate) fn with_writer(mut self, writer: mpsc::UnboundedSender<Command>, key: Key) -> Self {
        self.hurry = Some((writer, key));
        self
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
    /// signal itself, so tools get until the deadline (review C.3, 7A.77).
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

    /// What is left of the lease on this process's own reckoning (7A.59).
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
    /// says why (the phase 3 brief's 2.5 rule 5; dogfooding D4, 7A.100).
    pub(crate) fn fire_lost(&self, run: &RunRef, attempt: u32, why: &str) {
        self.tell_lost(run, attempt, why);
        self.lost.cancel();
        self.tools.cancel();
    }

    /// The one WARN line of a lost attempt, unless it was logged already.
    pub(crate) fn tell_lost(&self, run: &RunRef, attempt: u32, why: &str) {
        if !self.lost_told.swap(true, Ordering::SeqCst) {
            tracing::warn!(
                thread = %run.thread_id,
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
            thread_id: "t".into(),
            run_id: "r".into(),
        };
        signals.fire_lost(&run, 1, "a test");
        assert!(!signals.may_start_work());
    }
}
