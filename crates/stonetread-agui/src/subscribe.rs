//! `Subscriptions`, `Subscription`, `Frame`, `ThreadWatch` (output.md "구독"; api.md "메시지,
//! run, 구독").

#[path = "response.rs"]
mod response;
#[path = "task_events.rs"]
mod task_events;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use ag_ui::Event;
use futures::{Stream, StreamExt};
use stonetread_core::{
    Error, ErrorCode, ExecutionScope, MessageQuery, PendingQuestion, QuestionQuery, QuestionRecord,
    QuestionStatus, Result, RunRef, Store, Subscribe, SubscribeStart, ThreadId,
};
use tokio_util::sync::CancellationToken;

use crate::projection::{self, CatchUp, Stored};
use crate::reads::SubscriptionReads;
use crate::snapshot::{conversation, deleted};
use crate::tail::{EventTailer, Follow, Head, Logged};
use crate::{GAP_WAIT, PAGE, READ_RETRIES, wire};

/// One event for a subscriber (api.md "메시지, run, 구독").
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    /// The event sequence number the subscriber has applied everything up to once it has
    /// applied this frame: a stored event's own; `None` inside a catch-up, except its last
    /// frame, which carries the position the catch-up brings the subscriber to.
    pub seq: Option<u64>,
    kind: ag_ui::EventKind<'static>,
    payload: Arc<str>,
}

impl Frame {
    fn generated(seq: Option<u64>, event: &Event) -> Self {
        Self {
            seq,
            kind: ag_ui::EventKind::Known(event.event_type()),
            payload: wire::text(event).into(),
        }
    }

    /// The compact stored JSON, including unknown fields.
    #[must_use]
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(&self.payload)
    }
    /// Inspect the routing tag without decoding the payload again.
    #[must_use]
    pub fn kind(&self) -> ag_ui::EventKind<'_> {
        match &self.kind {
            ag_ui::EventKind::Known(tag) => ag_ui::EventKind::Known(*tag),
            ag_ui::EventKind::Unknown(tag) => ag_ui::EventKind::Unknown(tag.as_ref().into()),
        }
    }
    /// Decode a test fixture whose type is known in advance.
    ///
    /// # Panics
    /// Panics if a fixture is invalid or uses a future event type.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn known_event(&self) -> Event {
        self.event().expect("valid event").expect("known event")
    }

    /// An unrecognized event is a valid frame with no typed representation.
    pub fn event(&self) -> Result<Option<Event>> {
        match self.kind {
            ag_ui::EventKind::Known(_) => wire::decode_text(&self.payload)
                .map(Some)
                .map_err(|e| Error::store(e.to_string())),
            ag_ui::EventKind::Unknown(_) => Ok(None),
        }
    }
}

/// Makes subscriptions and watches. One per process. Cheap to clone.
#[derive(Clone)]
pub struct Subscriptions {
    store: SubscriptionReads,
    tailer: EventTailer,
    closed: CancellationToken,
    flush_interval: Duration,
}

impl std::fmt::Debug for Subscriptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscriptions")
            .field("flush_interval", &self.flush_interval)
            .finish_non_exhaustive()
    }
}

impl Subscriptions {
    /// Subscriptions that read `store` and follow threads with `tailer`; `until_idle` checks
    /// again every `flush_interval`.
    #[must_use]
    pub fn new(store: Arc<dyn Store>, tailer: EventTailer, flush_interval: Duration) -> Self {
        Self {
            store: SubscriptionReads::new(store),
            tailer,
            closed: CancellationToken::new(),
            flush_interval,
        }
    }

    /// api.md `subscribe(&thread, Subscribe)`. The catch-up is read here; events after it are
    /// read as the subscription is polled. A deleted thread is `THREAD_DELETED`; an unknown one
    /// is followed from nothing.
    pub async fn subscribe(
        &self,
        thread_id: &ExecutionScope,
        at: Subscribe,
    ) -> Result<Subscription> {
        let named = thread_id.validate_conversation()?.clone();
        if self.closed.is_cancelled() || !self.tailer.is_ready() {
            // A stream made now could say nothing useful.
            return Err(Error::shut_down());
        }
        let follow = self.tailer.follow(thread_id, true).await?;
        let (catch_up, position) = start(&self.store, thread_id, at.start()).await?;
        // The thread was already followed and the tailer has not read up to where this
        // subscriber starts: poll it at the next cycle rather than at its next idle poll.
        if follow.head().last_event_seq < position {
            self.tailer.wake(thread_id);
        }
        if !catch_up.refusals.is_empty() {
            self.tailer
                .report_catch_up(thread_id, position, &catch_up.refusals);
        }
        let count = catch_up.events.len();
        let frames: Vec<Frame> = catch_up
            .events
            .into_iter()
            .enumerate()
            .map(|(index, event)| {
                Frame::generated((index + 1 == count).then_some(position), &event)
            })
            .collect();
        let delivery = Delivery {
            store: self.store.clone(),
            thread_id: named.clone(),
            follow,
            position,
            until_idle: at.ends_when_idle(),
            flush_interval: self.flush_interval,
            closed: self.closed.clone(),
        };
        Ok(Subscription {
            thread_id: named,
            frames: Box::pin(delivery.frames(frames)),
        })
    }

    /// api.md `watch(threads)`: one `ThreadUpdated` each time a thread's last event sequence
    /// number rises above what was last yielded for it, from its head now. A thread
    /// listed twice is watched once; a deleted thread is dropped and the watch goes on; a watch of
    /// no threads stays open too. It reads only heads.
    pub async fn watch(&self, thread_ids: Vec<ExecutionScope>) -> Result<ThreadWatch> {
        let thread_ids = thread_ids
            .iter()
            .map(|scope| scope.validate_conversation().cloned())
            .collect::<Result<Vec<_>>>()?;
        if self.closed.is_cancelled() {
            return Err(Error::shut_down());
        }
        let mut seen = std::collections::HashSet::new();
        let mut follows = Vec::new();
        for thread_id in thread_ids {
            if seen.insert(thread_id.clone()) {
                let follow = self
                    .tailer
                    .follow(&ExecutionScope::from(&thread_id), false)
                    .await?;
                let head = follow.head();
                follows.push((thread_id, follow, head));
            }
        }
        let each = follows.into_iter().map(|(thread_id, mut follow, mut head)| {
            let mut last = head.last_event_seq;
            async_stream::stream! {
                loop {
                    if head.deleted {
                        // Said once, then the thread is dropped from the watch.
                        let last_event_seq = head.last_event_seq.max(last);
                        yield ThreadUpdated { thread_id: thread_id.clone(), last_event_seq, deleted: true };
                        break;
                    }
                    if head.last_event_seq > last {
                        last = head.last_event_seq;
                        yield ThreadUpdated { thread_id: thread_id.clone(), last_event_seq: last, deleted: false };
                    }
                    let Some(next) = follow.changed().await else { break };
                    head = next;
                }
            }
            .boxed()
        });
        // One stream that never ends keeps the watch open when it has no thread left.
        let open = futures::stream::pending().boxed();
        let mut all = futures::stream::select_all(each.chain(std::iter::once(open)));
        let closed = self.closed.clone();
        let updates = async_stream::stream! {
            loop {
                tokio::select! {
                    biased;
                    () = closed.cancelled() => {
                        // Once, then the end.
                        yield Err(Error::shut_down());
                        break;
                    }
                    update = all.next() => match update {
                        Some(update) => yield Ok(update),
                        None => break,
                    },
                }
            }
        };
        Ok(ThreadWatch {
            updates: Box::pin(updates),
        })
    }

    /// api.md `shutdown()`: subscriptions finish any prepared join snapshot, then say why
    /// they close (`stonetread.closing`, reason `shutdown`) and end. Every watch yields
    /// `Err(SHUT_DOWN)` once and ends. Later `subscribe` and `watch` calls are `Err(SHUT_DOWN)`.
    pub fn close(&self) {
        self.closed.cancel();
    }
}

/// The events of one thread, in order (output.md "구독"). A stream: `next().await` is
/// `Option<Result<Frame>>`.
///
/// Cancel safe through both [`next`](Self::next) and `Stream::poll_next`: one state machine, kept in the subscription, holds the position, the frames read
/// and not yet yielded, and any read or wait in progress; dropping a pending `next()` leaves it
/// where it was, and the next call yields exactly the frame the dropped one would have.
pub struct Subscription {
    thread_id: ThreadId,
    frames: Pin<Box<dyn Stream<Item = Result<Frame>> + Send>>,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("thread_id", &self.thread_id)
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// The next frame; `None` once the subscription has ended. Cancel safe.
    pub async fn next(&mut self) -> Option<Result<Frame>> {
        std::future::poll_fn(|cx| self.frames.as_mut().poll_next(cx)).await
    }

    /// The thread it follows.
    #[must_use]
    pub fn thread_id(&self) -> &ThreadId {
        &self.thread_id
    }
}

impl Stream for Subscription {
    type Item = Result<Frame>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.frames.as_mut().poll_next(cx)
    }
}

/// Threads that moved (api.md `watch`). Cancel safe through both [`next`](Self::next) and
/// `Stream::poll_next`, as a [`Subscription`] is: the last yielded sequence number of each thread
/// lives in the watch.
pub struct ThreadWatch {
    updates: Pin<Box<dyn Stream<Item = Result<ThreadUpdated>> + Send>>,
}

impl std::fmt::Debug for ThreadWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadWatch").finish_non_exhaustive()
    }
}

impl ThreadWatch {
    /// The next thread that moved; `None` once the watch has ended. Cancel safe.
    pub async fn next(&mut self) -> Option<Result<ThreadUpdated>> {
        std::future::poll_fn(|cx| self.updates.as_mut().poll_next(cx)).await
    }
}

impl Stream for ThreadWatch {
    type Item = Result<ThreadUpdated>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.updates.as_mut().poll_next(cx)
    }
}

/// A thread whose log moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadUpdated {
    /// The thread.
    pub thread_id: ThreadId,
    /// Its last event sequence number now.
    pub last_event_seq: u64,
    /// The thread was deleted: this is its last update, and the watch drops it.
    pub deleted: bool,
}

// ---- where a subscription starts (output.md "시작하는 방법") ----

/// What the thread row said when the start was read.
#[derive(Default)]
struct Position {
    /// `H`: the last event sequence number, the position a `join` stands for.
    head: u64,
    /// `P`: events up to and including this one are pruned.
    pruned: u64,
    /// `R`: the run in progress.
    running: Option<stonetread_core::RunId>,
}

/// Reads the store for a start and builds its catch-up; returns it with the position delivery
/// goes on from. Only a `join` reads the conversation; an `after(n)` reads it only when its
/// catch-up needs it.
async fn start(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
    at: SubscribeStart,
) -> Result<(CatchUp, u64)> {
    match at {
        SubscribeStart::Beginning => {
            let position = read_position(store, thread_id).await?;
            let from = beginning(store, thread_id, &position).await?;
            Ok((CatchUp::default(), from))
        }
        SubscribeStart::After(n) => {
            let position = read_position(store, thread_id).await?;
            // `n > H` and `n < P` are a `join` (output.md).
            if n <= position.head
                && n >= position.pruned
                && let Some(catch_up) = after(store, thread_id, n, &position).await?
            {
                return Ok((catch_up, n));
            }
            join(store, thread_id).await
        }
        SubscribeStart::Join => join(store, thread_id).await,
    }
}

/// Reads only the head for a replay: `THREAD_DELETED` for a deleted thread, zero for an
/// unknown one.
async fn read_position(store: &SubscriptionReads, thread_id: &ExecutionScope) -> Result<Position> {
    match store
        .thread_heads(std::slice::from_ref(thread_id))
        .await?
        .pop()
    {
        None => Ok(Position::default()),
        Some(thread) if thread.deleted_at.is_some() => Err(deleted(thread_id)),
        Some(thread) => Ok(Position {
            head: thread.last_event_seq,
            pruned: thread.last_pruned_event_seq,
            running: thread.running_run,
        }),
    }
}

/// The reads of a `join`: one `conversation` read, at one moment (core RD8):
/// the thread row gives `H`, `P`, the running run and the state; the messages are the
/// conversation and the `Applier`'s seed; the questions give the open interrupts and the cards.
/// Every event of what it holds is at or below `H`; what is stored after it comes live.
async fn read_stored(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
) -> Result<(Stored, Position)> {
    let Some(read) = conversation(store.conversation(thread_id).await, thread_id)? else {
        return Ok((Stored::default(), Position::default()));
    };
    let position = Position {
        head: read.thread.last_event_seq,
        pruned: read.thread.last_pruned_event_seq,
        running: read.thread.running_run.clone(),
    };
    let stored = Stored {
        conversation: read
            .messages
            .iter()
            .filter_map(|message| wire::message(message, Some(message.seq)))
            .collect(),
        state: read.thread.state,
        open_interrupts: read
            .questions
            .iter()
            .filter(|question| {
                question.status == QuestionStatus::Pending && question.is_interrupt()
            })
            .map(QuestionRecord::to_pending)
            .collect(),
        working_subagents: read
            .questions
            .iter()
            .filter(|question| {
                question.status == QuestionStatus::Pending
                    && question.kind == stonetread_core::QuestionKind::Subagent
            })
            .map(QuestionRecord::to_pending)
            .collect(),
    };
    Ok((stored, position))
}

/// The thread's open interrupts: its pending questions that are interrupts.
async fn open_interrupts(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
) -> Result<Vec<PendingQuestion>> {
    let pending = QuestionQuery::new(thread_id).status(QuestionStatus::Pending);
    Ok(store
        .questions(&pending)
        .await?
        .iter()
        .filter(|question| question.is_interrupt())
        .map(QuestionRecord::to_pending)
        .collect())
}

/// `join`: the catch-up for `H`, and delivery from `H + 1`.
async fn join(store: &SubscriptionReads, thread_id: &ExecutionScope) -> Result<(CatchUp, u64)> {
    let (stored, position) = read_stored(store, thread_id).await?;
    let head = position.head;
    let Some(running) = &position.running else {
        return Ok((
            projection::join_idle(thread_id.validate_conversation()?, head, &stored),
            head,
        ));
    };
    let run = RunRef::new(thread_id.clone(), running.clone());
    let first = store.run(&run).await?.and_then(|run| run.first_event_seq);
    let Some(first) = first else {
        // `start_run` always sets it (M-8): a missing run or `None` is a store fault.
        tracing::error!(thread = %thread_id, run = %running, "the running run has no first event; the catch-up is made as for an idle thread");
        return Ok((
            projection::join_idle(thread_id.validate_conversation()?, head, &stored),
            head,
        ));
    };
    // A running run's events are never pruned (core E1).
    let events = decoded(store, thread_id, first.saturating_sub(1), head).await?;
    let catch_up =
        projection::join_running(thread_id.validate_conversation()?, head, &stored, &events);
    Ok((catch_up, head))
}

/// `after(n)` with `P <= n <= H`: `Some` catch-up (possibly empty), or `None` when it becomes a
/// `join` because the run open at `n` lost its `RUN_STARTED` to pruning.
async fn after(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
    n: u64,
    position: &Position,
) -> Result<Option<CatchUp>> {
    let next_seq = n.checked_add(1);
    let around = store
        .events(thread_id, n.saturating_sub(1), next_seq, 2)
        .await?;
    // The first head read and this read are separate. A pruner can remove the cursor
    // and its successor between them. Build the same snapshot as for an older cursor.
    if around.is_empty() && n < position.head && n < read_position(store, thread_id).await?.pruned {
        return Ok(None);
    }
    let at_n = around.iter().find(|event| event.seq == n);
    let next = around.iter().find(|event| Some(event.seq) == next_seq);
    let open = match next {
        Some(next) if next.event_type == "RUN_STARTED" => return Ok(Some(CatchUp::default())),
        Some(next) => next,
        None => match at_n {
            // `n == 0`, or event `n` pruned (no run was open there: a running run's events are
            // never pruned), or `n` is a run's last event.
            None => return Ok(Some(CatchUp::default())),
            Some(at_n) if matches!(at_n.event_type.as_str(), "RUN_FINISHED" | "RUN_ERROR") => {
                return Ok(Some(CatchUp::default()));
            }
            Some(at_n) => at_n,
        },
    };
    let first = match &open.run_id {
        Some(run_id) => {
            let run = RunRef::new(thread_id.clone(), run_id.clone());
            let first = store.run(&run).await?.and_then(|run| run.first_event_seq);
            if first.is_none() {
                // A run with an event at `n` has started, and `start_run` always sets its first
                // event (M-8): a store fault, reported; the start becomes `join`.
                tracing::error!(thread = %thread_id, run = %run_id, position = n, "a run with events has no first event; the start becomes join");
            }
            first
        }
        // A wrapping run is written in one transaction: its RUN_STARTED is the nearest one at
        // or before `n`.
        None => nearest_run_started(store, thread_id, n, position.pruned).await?,
    };
    match first {
        Some(first) if first > position.pruned => {
            let events = match decoded(store, thread_id, first - 1, n).await {
                Ok(range) => range,
                Err(error) => {
                    // The run may have been pruned while its replay was being paged in.
                    if error.code() == ErrorCode::StoreFailed
                        && first <= read_position(store, thread_id).await?.pruned
                    {
                        return Ok(None);
                    }
                    return Err(error);
                }
            };
            // First without a seed: only a run that answers an earlier run's call needs the
            // conversation (J3, J6). That first refusal is not a failure.
            let mut reopened = projection::reopen(&[], &events);
            if reopened.unknown_id {
                let query = MessageQuery::new(thread_id).visible_only();
                let seed: Vec<ag_ui::Message> = store
                    .messages(&query)
                    .await?
                    .iter()
                    .filter_map(|message| wire::message(message, Some(message.seq)))
                    .collect();
                reopened = projection::reopen(&seed, &events);
            }
            Ok(Some(reopened.catch_up))
        }
        // The run lost its RUN_STARTED: replaying it would fail `OutOfOrder`.
        _ => Ok(None),
    }
}

/// Find the last `RUN_STARTED` in `(pruned, n]` by reading windows from newest to oldest.
async fn nearest_run_started(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
    n: u64,
    pruned: u64,
) -> Result<Option<u64>> {
    let mut through = n;
    let mut width = u64::from(PAGE);
    while through > pruned {
        let from = through.saturating_sub(width).max(pruned);
        let events = store
            .event_page(thread_id, from, Some(through), PAGE, crate::PAGE_BYTES)
            .await?;
        let Some(last) = events.last() else {
            return Ok(None);
        };
        // A byte-limited page is an ascending prefix. A newer start may be missing even
        // if this prefix has one. Keep the same right edge and halve the window until it
        // fits. A single event always fits, even when it exceeds the byte budget.
        if last.seq < through {
            width = (through - from) / 2;
            continue;
        }
        if let Some(start) = events
            .iter()
            .rfind(|event| event.event_type == "RUN_STARTED")
        {
            return Ok(Some(start.seq));
        }
        through = from;
        width = (width * 2).min(u64::from(PAGE));
    }
    Ok(None)
}

/// `beginning`: from the first `RUN_STARTED` after `P`; the remainder of a run whose head was
/// pruned is skipped. Returns the position delivery goes on from.
async fn beginning(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
    position: &Position,
) -> Result<u64> {
    if position.pruned == 0 {
        return Ok(0);
    }
    let mut after = position.pruned;
    while after < position.head {
        let events = store
            .event_page(
                thread_id,
                after,
                Some(position.head),
                PAGE,
                crate::PAGE_BYTES,
            )
            .await?;
        let Some(last) = events.last() else {
            break;
        };
        if let Some(started) = events
            .iter()
            .find(|event| event.event_type == "RUN_STARTED")
        {
            return Ok(started.seq - 1);
        }
        after = last.seq;
    }
    Ok(position.head)
}

/// Replay needs a contiguous range. Retry a gap once, since pruning may race a read.
/// Decode one byte-limited page at a time so the raw log is never held twice.
async fn decoded(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
    after: u64,
    through: u64,
) -> Result<Vec<Event>> {
    for _ in 0..2 {
        let mut events = Vec::new();
        let mut cursor = after;
        'pages: while cursor < through {
            let page = store
                .event_page(thread_id, cursor, Some(through), PAGE, crate::PAGE_BYTES)
                .await?;
            if page.is_empty() {
                break;
            }
            for row in page {
                if cursor.checked_add(1) != Some(row.seq) || row.seq > through {
                    break 'pages;
                }
                cursor = row.seq;
                let (logged, event) = Logged::read(thread_id, &row);
                match (logged.kind, event) {
                    (_, Some(event)) => events.push(event),
                    (Some(ag_ui::EventKind::Unknown(_)), None) => {
                        tracing::warn!(seq = cursor, "skipping an unknown event during projection");
                    }
                    _ => return Err(Error::store(format!("event {cursor} does not decode"))),
                }
            }
        }
        if cursor >= through {
            return Ok(events);
        }
    }
    Err(Error::store(format!(
        "thread `{thread_id}`: events {}..={through} are not all there",
        after + 1
    )))
}

// ---- delivering (output.md "보내는 규칙은 하나다") ----

struct Delivery {
    store: SubscriptionReads,
    thread_id: ThreadId,
    follow: Follow,
    position: u64,
    until_idle: bool,
    flush_interval: Duration,
    closed: CancellationToken,
}

/// What a step of delivery decided.
enum Next {
    Go,
    /// `Subscriptions::close`: say so, then end.
    Closed,
    /// The follow ended (the tailer stopped): end.
    End,
}

/// Why a subscription closes, when it says so.
#[derive(Debug, Clone, Copy)]
enum Closing {
    Shutdown,
    ThreadDeleted,
}

impl Closing {
    fn reason(self) -> &'static str {
        match self {
            Self::Shutdown => "shutdown",
            Self::ThreadDeleted => "thread_deleted",
        }
    }
}

/// Whether a run is open once a subscriber has applied `event`, after `open` before it.
fn leaves_open(open: bool, event: &ag_ui::EventKind<'_>) -> bool {
    use ag_ui::{EventKind::Known, EventType};
    match event {
        Known(EventType::RunStarted) => true,
        Known(EventType::RunFinished | EventType::RunError) => false,
        _ => open,
    }
}

/// What a read below the followed head gave.
enum Page {
    /// Frames to yield, in order; the position moves past each as it is yielded.
    Frames(Vec<Arc<Logged>>),
    /// The events after the position were pruned: the subscription ends.
    Pruned,
    /// The next event is missing and not pruned.
    Gap,
}

impl Delivery {
    /// The catch-up frames, then every stored event after the position, one sequence number at
    /// a time.
    #[allow(clippy::too_many_lines)] // One state machine; splitting it would scatter its state.
    fn frames(mut self, catch_up: Vec<Frame>) -> impl Stream<Item = Result<Frame>> + Send {
        async_stream::stream! {
            let mut yielded = false;
            // Whether the frames delivered leave a run open: where a closing stands.
            let mut open = false;
            // A join (including an after that fell back to one) only reaches the closing
            // cursor once its snapshot and open entities have all been sent. A plain
            // after(n) already has the content at n and can stop during the reopen.
            let joining = catch_up.iter().any(|frame| matches!(frame.kind(), ag_ui::EventKind::Known(ag_ui::EventType::MessagesSnapshot)));
            for frame in catch_up {
                if !joining && self.closed.is_cancelled() {
                    for frame in self.closing(Closing::Shutdown, open, yielded).await {
                        yield Ok(frame);
                    }
                    return;
                }
                yielded = true;
                open = leaves_open(open, &frame.kind());
                yield Ok(frame);
            }
            // Since when the next event has been missing although it is not pruned.
            let mut gap_since: Option<tokio::time::Instant> = None;
            'deliver: loop {
                if self.closed.is_cancelled() {
                    for frame in self.closing(Closing::Shutdown, open, yielded).await {
                        yield Ok(frame);
                    }
                    return;
                }
                let head = self.follow.head();
                if self.position < head.last_event_seq {
                    let read = tokio::select! {
                        biased;
                        () = self.closed.cancelled() => continue,
                        read = retrying(|| self.follow.read(self.position, PAGE)) => read,
                    };
                    let logged = match read {
                        Ok(logged) => logged,
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    };
                    match self.page(logged, &head) {
                        Page::Gap | Page::Pruned if head.deleted => {
                            for frame in self.closing(Closing::ThreadDeleted, open, yielded).await { yield Ok(frame); }
                            return;
                        }
                        Page::Pruned => {
                            tracing::info!(thread = %self.thread_id, position = self.position, "the subscriber's next event was pruned; the subscription ends");
                            return;
                        }
                        Page::Gap => {
                            let since = *gap_since.get_or_insert_with(tokio::time::Instant::now);
                            if since.elapsed() >= GAP_WAIT {
                                tracing::error!(thread = %self.thread_id, position = self.position, "the subscriber's next event is missing and not pruned; the subscription ends");
                                yield Err(gap_error(&self.thread_id, self.position));
                                return;
                            }
                            match self.wait(Some(self.flush_interval)).await {
                                Next::Go => {}
                                // Said at the loop's top.
                                Next::Closed => continue,
                                Next::End => return,
                            }
                        }
                        Page::Frames(logged) => {
                            gap_since = None;
                            for logged in logged {
                                if self.closed.is_cancelled() {
                                    continue 'deliver;
                                }
                                if let Some(kind) = &logged.kind {
                                    self.position = logged.seq;
                                    yielded = true;
                                    open = leaves_open(open, kind);
                                    yield Ok(Frame {
                                        seq: Some(logged.seq),
                                        kind:kind.clone(),
                                        payload: Arc::clone(&logged.text),
                                    });
                                } else {
                                    yield Err(Error::store(format!("invalid stored event at sequence {}; last safe cursor {}", logged.seq, self.position)));
                                    return;
                                }
                            }
                        }
                    }
                    continue;
                }
                // Caught up with what the tailer has read.
                if head.stuck && !head.deleted {
                    // The tailer waits at a hole that is not pruning.
                    yield Err(gap_error(&self.thread_id, self.position));
                    return;
                }
                if head.deleted {
                    // A deleted thread's subscriptions say so and end.
                    for frame in self.closing(Closing::ThreadDeleted, open, yielded).await {
                        yield Ok(frame);
                    }
                    return;
                }
                if self.until_idle && head.running_run.is_none() {
                    let since = self.follow.want_idle();
                    if head.idle.is_some_and(|(cycle, idle)| idle && cycle > since) {
                        if !yielded {
                            // An `until_idle` subscription never ends empty.
                            let interrupts = match open_interrupts(&self.store, &ExecutionScope::from(&self.thread_id)).await {
                                Ok(open) => open,
                                Err(error) => {
                                    yield Err(error);
                                    return;
                                }
                            };
                            let events = projection::catch_up_run(&self.thread_id, self.position, &interrupts);
                            let count = events.len();
                            for (index, event) in events.into_iter().enumerate() {
                                if self.closed.is_cancelled() {
                                    continue 'deliver;
                                }
                                yielded = true;
                                open = leaves_open(open, &ag_ui::EventKind::Known(event.event_type()));
                                yield Ok(Frame::generated((index + 1 == count).then_some(self.position), &event));
                            }
                        }
                        return;
                    }
                }
                match self.wait(None).await {
                    Next::Go | Next::Closed => {}
                    Next::End => return,
                }
            }
        }
    }

    /// The frames that say why the subscription closes: inside a run its own
    /// frames left open, the `CUSTOM` alone with the position; else a closing run that restates
    /// the open interrupts (none for a deleted thread, which the stop closed). A subscription
    /// that has yielded nothing sends the closing run: the standard client refuses a response
    /// whose first event is not `RUN_STARTED` (docs/reference/agui-client-probes.md X2). For `shutdown`, a failed read of
    /// the interrupts sends nothing: a `RUN_FINISHED` without them would clear them on screen.
    async fn closing(&self, why: Closing, open: bool, yielded: bool) -> Vec<Frame> {
        let closing = Event::custom(
            wire::CLOSING,
            serde_json::json!({ "reason": why.reason(), "lastEventSeq": self.position }),
        );
        let events = if open && yielded {
            vec![closing]
        } else {
            let interrupts = match why {
                Closing::ThreadDeleted => Vec::new(),
                Closing::Shutdown => {
                    match open_interrupts(&self.store, &ExecutionScope::from(&self.thread_id)).await
                    {
                        Ok(interrupts) => interrupts,
                        Err(error) => {
                            tracing::warn!(thread = %self.thread_id, %error, "the open interrupts could not be read; the stream ends without its closing run");
                            return Vec::new();
                        }
                    }
                }
            };
            let mut events = projection::catch_up_run(&self.thread_id, self.position, &interrupts);
            events.insert(1, closing);
            events
        };
        let count = events.len();
        events
            .into_iter()
            .enumerate()
            .map(|(index, event)| {
                Frame::generated((index + 1 == count).then_some(self.position), &event)
            })
            .collect()
    }

    /// The frames of a read that continue from the position; a hole is pruning when it lies at or
    /// below the pruned point, and a gap otherwise.
    fn page(&self, logged: Vec<Arc<Logged>>, head: &Head) -> Page {
        let pruned = head.last_pruned_event_seq;
        let frames: Vec<Arc<Logged>> = (self.position + 1..)
            .zip(logged)
            .take_while(|(expected, logged)| logged.seq == *expected)
            .map(|(_, logged)| logged)
            .collect();
        if !frames.is_empty() {
            return Page::Frames(frames);
        }
        if self.position < pruned {
            Page::Pruned
        } else {
            Page::Gap
        }
    }

    /// Waits for the followed head to move, or for `limit`; ends on close.
    async fn wait(&mut self, limit: Option<Duration>) -> Next {
        let sleep = async {
            match limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = self.closed.cancelled() => Next::Closed,
            changed = self.follow.changed() => match changed {
                Some(_) => Next::Go,
                // The tailer stopped: on `close` the subscription still says so.
                None if self.closed.is_cancelled() => Next::Closed,
                None => Next::End,
            },
            () = sleep => Next::Go,
        }
    }
}

/// `STORE_FAILED` for a hole in the log that is not pruning.
fn gap_error(thread_id: &ThreadId, position: u64) -> Error {
    Error::store(format!(
        "thread `{thread_id}`: the event after {position} is missing and was not pruned"
    ))
}

/// A subscription's read, tried again three times (50, 200, 800 ms); then `STORE_FAILED`.
async fn retrying<T, F, Fut>(mut read: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut waits = READ_RETRIES.iter();
    loop {
        match read().await {
            Ok(value) => return Ok(value),
            Err(error) => match waits.next() {
                Some(wait) => {
                    tracing::debug!(%error, "a subscription's read failed; it is tried again");
                    tokio::time::sleep(*wait).await;
                }
                None if error.code() == ErrorCode::StoreFailed => return Err(error),
                None => return Err(Error::store(error.to_string())),
            },
        }
    }
}
