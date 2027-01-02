//! `EventTailer` follows the shared event log and checks each watched conversation's stream.
//! `Waking` notifies local subscribers after a store write commits.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ag_ui::Event;
use ag_ui::server::{RunProgress, VerificationError};
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use stonetread_core::{
    Error, ExecutionScope, MessageQuery, Result, RunId, Store, StoredEvent, ThreadHead,
};
use tokio::sync::{Notify, watch};
use tokio::task::{AbortHandle, JoinError, JoinHandle};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::reads::SubscriptionReads;
use crate::{
    GAP_WAIT, IDLE_POLL, PAGE, PAGES_PER_CYCLE, RECENT, RECENT_BYTES, TAIL_CONCURRENCY, wire,
};

/// How the tailer polls.
#[derive(Debug, Clone)]
pub struct TailerSettings {
    /// The Runtime's `flush_interval`: how often threads with a run in progress are polled.
    pub flush_interval: Duration,
    /// How often the other followed threads are polled. 1 s (overview.md "뒤에서 도는 일").
    pub idle_poll: Duration,
    /// Tests only: no background loop; [`EventTailer::tick`] polls once.
    #[cfg(feature = "testing")]
    pub manual: bool,
}

impl TailerSettings {
    /// Polls threads with a run every `flush_interval` and the others every second, in the
    /// background.
    #[must_use]
    pub fn new(flush_interval: Duration) -> Self {
        Self {
            flush_interval,
            idle_poll: IDLE_POLL,
            #[cfg(feature = "testing")]
            manual: false,
        }
    }

    #[cfg(feature = "testing")]
    fn manual(&self) -> bool {
        self.manual
    }

    /// Without `testing` there is no manual tailer.
    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)] // The same call as with `testing`.
    fn manual(&self) -> bool {
        false
    }
}

/// Where a followed thread's log stands, as the tailer last read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Head {
    /// The last event the tailer has read: every event up to it is in order, with no hole.
    pub last_event_seq: u64,
    /// Events up to and including this one are pruned.
    pub last_pruned_event_seq: u64,
    /// The run in progress.
    pub running_run: Option<RunId>,
    /// A committed deletion is known. Run readers stop immediately, even if
    /// conversation subscribers are still draining the events before closing.
    pub tombstoned: bool,
    /// The conversation reader can close after draining to the deleted head.
    pub deleted: bool,
    /// The tailer has been held at a gap above the pruned point for `GAP_WAIT`.
    pub stuck: bool,
    /// Cycle of a positive idle probe confirmed at exactly `last_event_seq`.
    pub idle_cycle: Option<u64>,
}

/// One event of the log as the tailer keeps it: the stored payload once, as the compact text that
/// SSE sends. The text keeps every field as stored, which a decoded
/// event would not (g11), and is the smallest form; a subscriber decodes the frames it yields.
#[derive(Debug)]
pub(crate) struct Logged {
    pub seq: u64,
    pub text: Arc<str>,
    pub kind: Option<ag_ui::EventKind<'static>>,
}

/// What one kept event costs besides its text: the `Logged`, its `Arc`'s counts, and its slot.
const ENTRY_OVERHEAD: usize = std::mem::size_of::<Logged>()
    + 2 * std::mem::size_of::<usize>()
    + std::mem::size_of::<Arc<Logged>>();

/// Header validity alone is insufficient for a known event. Validate its payload once
/// at the log boundary so raw SSE and Python consumers get the same safe cursor.
pub(crate) fn classify(text: &str) -> Result<(ag_ui::EventKind<'static>, Option<Event>)> {
    use ag_ui::EventKind::{Known, Unknown};
    let header = ag_ui::EventHeader::decode(text).map_err(|e| Error::store(e.to_string()))?;
    match header.kind {
        Known(tag) => Ok((
            Known(tag),
            Some(wire::decode_text(text).map_err(|e| Error::store(e.to_string()))?),
        )),
        Unknown(tag) => Ok((Unknown(tag.into_owned().into()), None)),
    }
}
impl Logged {
    /// A stored event as kept, and decoded once for the reader that needs it now (the check, a
    /// catch-up). An event that does not decode is logged here.
    pub(crate) fn read(thread_id: &ExecutionScope, stored: &StoredEvent) -> (Self, Option<Event>) {
        let text: Arc<str> = stored.payload.to_string().into();
        let (kind, event) = match classify(&text) {
            Ok((kind, event)) => (Some(kind), event),
            Err(error) => {
                tracing::warn!(thread = %thread_id, seq = stored.seq, event_type = %stored.event_type, %error, "a stored event does not decode as an AG-UI event");
                (None, None)
            }
        };
        (
            Self {
                seq: stored.seq,
                text,
                kind,
            },
            event,
        )
    }

    fn bytes(&self) -> usize {
        self.text.len()
            + ENTRY_OVERHEAD
            + match &self.kind {
                Some(ag_ui::EventKind::Unknown(t)) => t.len(),
                _ => 0,
            }
    }
}

/// A followed thread's recent events: one unbroken run of sequence numbers, bounded by
/// `RECENT` events and by `RECENT_BYTES`.
#[derive(Debug, Default)]
pub(crate) struct Recent {
    events: VecDeque<Arc<Logged>>,
    bytes: usize,
}

impl Recent {
    fn push(&mut self, logged: Arc<Logged>) {
        self.bytes += logged.bytes();
        self.events.push_back(logged);
        while self.events.len() > RECENT || self.bytes > RECENT_BYTES {
            let Some(oldest) = self.events.pop_front() else {
                break;
            };
            self.bytes -= oldest.bytes();
        }
    }

    fn clear(&mut self) {
        self.events.clear();
        self.bytes = 0;
    }

    fn front(&self) -> Option<&Arc<Logged>> {
        self.events.front()
    }

    fn iter(&self) -> impl Iterator<Item = &Arc<Logged>> {
        self.events.iter()
    }
}

/// The production check of one followed thread: a `RunProgress`
/// with `verify`, seeded with the thread's visible messages when it starts checking,
/// observing every event from that `RUN_STARTED` on. After a refusal it waits for the next
/// `RUN_STARTED` and starts again from a new read of the messages. Nothing is held while it waits.
enum Check {
    Waiting,
    Checking(Box<RunProgress>),
}

impl Check {
    fn waiting(&self) -> bool {
        matches!(self, Self::Waiting)
    }

    /// Observes one event. `seed` is the visible messages read for this batch, used when the
    /// check starts at this event.
    fn observe(
        &mut self,
        event: &Event,
        seed: Option<&[ag_ui::Message]>,
    ) -> Option<VerificationError> {
        match self {
            Self::Waiting => {
                if let (Event::RunStarted(_), Some(history)) = (event, seed) {
                    let mut progress = RunProgress::new();
                    progress.seed(history);
                    let refused = progress.observe(event).err();
                    if refused.is_none() {
                        *self = Self::Checking(Box::new(progress));
                    }
                    return refused;
                }
                None
            }
            Self::Checking(progress) => {
                let refused = progress.observe(event).err();
                if refused.is_some() {
                    *self = Self::Waiting;
                }
                refused
            }
        }
    }
}

struct Followed {
    followers: usize,
    /// The followers that read events (subscriptions); a thread followed only by watches needs
    /// only its head: no events read, no check, no seed.
    readers: usize,
    head: watch::Sender<Head>,
    /// Registered before the first snapshot, so local deletion and wakeups
    /// cannot be lost while that read is in flight.
    initialized: bool,
    /// The last event read into `recent` (the head at follow time before the first read).
    known: u64,
    recent: Recent,
    woken: bool,
    last_polled: Option<Instant>,
    retry: Option<(Instant, Duration)>,
    check: Check,
    /// Since when the tailer has been held at a gap above the pruned point, and whether it was
    /// reported.
    gap: Option<(Instant, bool)>,
    /// The thread was deleted and the events after `known` were purged before the tailer read
    /// them: what it read is all there is. It is not read again.
    gone: bool,
    idle: IdleWaiters,
}

struct Inner {
    store: SubscriptionReads,
    settings: TailerSettings,
    threads: Mutex<HashMap<ExecutionScope, Followed>>,
    wake: Notify,
    failures: AtomicU64,
    read_retries: AtomicU64,
    closed: CancellationToken,
    /// Cycles started, for the idle probe's verdicts.
    cycles: AtomicU64,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn threads(&self) -> MutexGuard<'_, HashMap<ExecutionScope, Followed>> {
        // Nothing under this lock can leave the map half changed: a panic in it leaves it whole.
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, thread_id: &ExecutionScope, seq: u64, error: &VerificationError) {
        self.failures.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            thread = %thread_id,
            seq,
            rule = %error.rule,
            %error,
            "an event of the thread breaks AG-UI's ordering rules; it is still delivered"
        );
    }
}

/// Follows the stored event log of every thread somebody on this process watches, and checks
/// each one. One per process. Cheap to clone.
#[derive(Clone)]
pub struct EventTailer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for EventTailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventTailer")
            .field("settings", &self.inner.settings)
            .finish_non_exhaustive()
    }
}

impl EventTailer {
    /// Starts the poll loop (unless manual). Must be called inside a tokio runtime.
    #[must_use]
    pub fn start(store: Arc<dyn Store>, settings: TailerSettings) -> Self {
        let manual = settings.manual();
        let inner = Arc::new(Inner {
            store: SubscriptionReads::new(store),
            settings,
            threads: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            failures: AtomicU64::new(0),
            read_retries: AtomicU64::new(0),
            closed: CancellationToken::new(),
            cycles: AtomicU64::new(0),
            task: Mutex::new(None),
        });
        if !manual {
            let background = Arc::clone(&inner);
            let task = tokio::spawn(async move {
                let result = std::panic::AssertUnwindSafe(poll_loop(background.clone()))
                    .catch_unwind()
                    .await;
                if result.is_err() || !background.closed.is_cancelled() {
                    tracing::error!("the event tailer stopped unexpectedly");
                    background.closed.cancel();
                }
            });
            *inner.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        }
        Self { inner }
    }

    /// Failed event reads scheduled for a later poll, across followed conversations.
    #[must_use]
    pub fn read_retries(&self) -> u64 {
        self.inner.read_retries.load(Ordering::Relaxed)
    }

    /// Whether this tailer can still deliver events.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.inner.closed.is_cancelled()
    }

    pub(crate) async fn stopped(&self) {
        self.inner.closed.cancelled().await;
    }

    /// This process just wrote events of the thread: poll it at once (output.md "같은 pod의
    /// 구독자는 방금 쓴 묶음을 바로 받는다").
    pub fn wake(&self, thread_id: &ExecutionScope) {
        let followed = {
            let mut threads = self.inner.threads();
            threads
                .get_mut(thread_id)
                .map(|followed| {
                    // A local run request can change activity without appending an event.
                    followed.idle.pending = None;
                    followed.woken = true;
                })
                .is_some()
        };
        if followed {
            self.inner.wake.notify_one();
        }
    }

    /// Invalidate buffered output before the local delete returns. A poll that
    /// started before this commit cannot clear the mark.
    pub(crate) fn mark_deleted(&self, scope: &ExecutionScope) {
        if let Some(followed) = self.inner.threads().get(scope) {
            followed.head.send_modify(|head| head.tombstoned = true);
        }
    }

    /// How many events the production check (and the check of each catch-up) has refused since
    /// start. For tests: each refusal is logged at `error` with the
    /// thread, the seq and the rule, which is what production reads.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn check_failures(&self) -> u64 {
        self.inner.failures.load(Ordering::Relaxed)
    }

    /// Stops the loop and waits for its task to end. Cancels an in-flight poll and notifies
    /// subscribers and watches that the tailer closed.
    /// `Subscriptions::close` does not stop the tailer: the facade calls both, subscriptions
    /// first.
    pub async fn close(&self) {
        self.inner.closed.cancel();
        let task = self
            .inner
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task
            && let Err(error) = task.await
            && error.is_panic()
        {
            tracing::error!(%error, "the tailer's loop panicked");
        }
    }

    /// Polls once, as one cycle of the loop does, and waits for its reads.
    #[cfg(feature = "testing")]
    pub async fn tick(&self) {
        let inner = &self.inner;
        let jobs = plan(inner, &HashSet::new()).await;
        futures::stream::iter(jobs)
            .for_each_concurrent(TAIL_CONCURRENCY, |job| job.run(inner))
            .await;
    }

    /// A catch-up whose making was refused somewhere: reported like a refusal of the production
    /// check, once per catch-up.
    pub(crate) fn report_catch_up(
        &self,
        thread_id: &ExecutionScope,
        position: u64,
        refusals: &[String],
    ) {
        self.inner.failures.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            thread = %thread_id,
            position,
            refusals = %refusals.join("; "),
            "a catch-up breaks AG-UI's ordering rules; it is still sent"
        );
    }

    /// The cycles started so far.
    fn cycles(&self) -> u64 {
        self.inner.cycles.load(Ordering::SeqCst)
    }

    /// Starts following a thread, or adds a follower to it. Reads the thread's head, and nothing
    /// else. `reads_events`: a subscription; a watch only needs the head.
    pub(crate) async fn follow(
        &self,
        thread_id: &ExecutionScope,
        reads_events: bool,
    ) -> Result<Follow> {
        let (mut follow, needs_head) = self.register(thread_id, reads_events);
        if needs_head {
            let head = self
                .inner
                .store
                .thread_heads(std::slice::from_ref(thread_id))
                .await?
                .pop();
            follow.initialize(head);
        }
        Ok(follow)
    }

    /// A reader that obtains its own fresh head can seed the first watch from
    /// that same read. A pending registration is removed on error or cancellation.
    pub(crate) fn register(
        &self,
        thread_id: &ExecutionScope,
        reads_events: bool,
    ) -> (Follow, bool) {
        let mut threads = self.inner.threads();
        let followed = threads
            .entry(thread_id.clone())
            .or_insert_with(|| Followed {
                followers: 0,
                readers: 0,
                head: watch::channel(Head::default()).0,
                initialized: false,
                known: 0,
                recent: Recent::default(),
                woken: false,
                last_polled: None,
                retry: None,
                check: Check::Waiting,
                gap: None,
                gone: false,
                idle: IdleWaiters::default(),
            });
        followed.followers += 1;
        followed.readers += usize::from(reads_events);
        let follow = Follow {
            thread_id: thread_id.clone(),
            head: followed.head.subscribe(),
            tailer: self.clone(),
            idle_since: None,
            reads_events,
        };
        (follow, !followed.initialized)
    }

    fn unfollow(&self, thread_id: &ExecutionScope, idle_waiter: bool, reader: bool) {
        let mut threads = self.inner.threads();
        if let Some(followed) = threads.get_mut(thread_id) {
            if idle_waiter {
                followed.idle.count = followed.idle.count.saturating_sub(1);
            }
            if reader {
                followed.readers = followed.readers.saturating_sub(1);
            }
            followed.followers = followed.followers.saturating_sub(1);
            if followed.followers == 0 {
                // The check goes with the thread's last follower.
                threads.remove(thread_id);
            }
        }
    }
}

fn head_of(head: ThreadHead) -> Head {
    Head {
        last_event_seq: head.last_event_seq,
        last_pruned_event_seq: head.last_pruned_event_seq,
        running_run: head.running_run,
        tombstoned: head.deleted_at.is_some(),
        deleted: head.deleted_at.is_some(),
        stuck: false,
        idle_cycle: None,
    }
}

/// The thread's visible messages as AG-UI messages, for the check's seed.
async fn seed(
    store: &SubscriptionReads,
    thread_id: &ExecutionScope,
) -> Result<Vec<ag_ui::Message>> {
    let query = MessageQuery::new(thread_id).visible_only();
    Ok(store
        .messages(&query)
        .await?
        .iter()
        .filter_map(|message| wire::message(message, Some(message.seq)))
        .collect())
}

/// A read in flight in the loop: its thread, and the read's task.
type InFlight = BoxFuture<'static, (ExecutionScope, std::result::Result<(), JoinError>)>;

/// The background loop: a cycle every `flush_interval` or on a wake; the moved threads' reads run
/// as their own tasks, at most `TAIL_CONCURRENCY` at once, the others queued and started as reads
/// complete; each is taken in as soon as it completes. A thread whose read is queued or in flight
/// is not planned again until it completes, and one slow read delays only its own thread.
async fn poll_loop(inner: Arc<Inner>) {
    let mut reads: FuturesUnordered<InFlight> = FuturesUnordered::new();
    let mut busy: HashMap<ExecutionScope, AbortHandle> = HashMap::new();
    let mut queued: VecDeque<Work> = VecDeque::new();
    let mut next_cycle = Instant::now() + inner.settings.flush_interval;
    loop {
        // Start queued reads while there is room.
        while busy.len() < TAIL_CONCURRENCY
            && let Some(job) = queued.pop_front()
        {
            let thread_id = job.thread_id().clone();
            let worker = Arc::clone(&inner);
            let task = tokio::spawn(async move { job.run(&worker).await });
            busy.insert(thread_id.clone(), task.abort_handle());
            reads.push(async move { (thread_id, task.await) }.boxed());
        }
        tokio::select! {
            () = inner.closed.cancelled() => break,
            Some((thread_id, read)) = reads.next(), if !reads.is_empty() => {
                busy.remove(&thread_id);
                if let Err(error) = read {
                    tracing::error!(thread = %thread_id, %error, "a tailer read failed; the thread is read again next cycle");
                    if let Some(followed) = inner.threads().get_mut(&thread_id) {
                        followed.woken = true;
                    }
                } else if inner.threads().get(&thread_id).is_some_and(|followed| {
                    followed.woken && followed.gap.is_none() && followed.retry.is_none()
                }) {
                    // A wake while queued or busy may already have been consumed by
                    // a cycle that skipped this thread. It is eligible again now.
                    inner.wake.notify_one();
                }
                continue;
            }
            () = tokio::time::sleep_until(next_cycle) => {}
            () = inner.wake.notified() => {}
        }
        let mut in_flight: HashSet<ExecutionScope> = busy.keys().cloned().collect();
        in_flight.extend(queued.iter().map(|job| job.thread_id().clone()));
        let jobs = tokio::select! {
            () = inner.closed.cancelled() => break,
            jobs = plan(&inner, &in_flight) => jobs,
        };
        next_cycle = Instant::now() + inner.settings.flush_interval;
        queued.extend(jobs);
    }
    // Reads in flight are dropped, not finished.
    for task in busy.values() {
        task.abort();
    }
}

/// Both kinds of store work use the same per-thread exclusion and concurrency limit.
enum Work {
    Events(EventQuery),
    Idle(ExecutionScope, IdleProbe),
}

impl Work {
    fn thread_id(&self) -> &ExecutionScope {
        match self {
            Self::Events(job) => &job.thread_id,
            Self::Idle(thread, _) => thread,
        }
    }

    async fn run(self, inner: &Inner) {
        match self {
            Self::Events(job) => take_in(inner, read_events(&inner.store, job).await),
            Self::Idle(thread, probe) => probe.run(inner, &thread).await,
        }
    }
}

/// One contiguous range to fetch for a conversation.
struct EventQuery {
    thread_id: ExecutionScope,
    /// The last event already read.
    known: u64,
    /// The thread's head in the store.
    head: Head,
    /// The check waits for a `RUN_STARTED`: read its seed if this read brings one.
    seed_needed: bool,
}

impl Followed {
    fn due(&self, now: Instant, idle_poll: Duration) -> bool {
        if !self.initialized || self.gone || self.retry.is_some_and(|(at, _)| now < at) {
            return false;
        }
        let head = self.head.borrow();
        self.woken
            || head.running_run.is_some()
            || self.idle.needs_probe(&head)
            || self
                .last_polled
                .is_none_or(|at| now.duration_since(at) >= idle_poll)
    }

    /// Choose work using the current followers, including any who joined while the
    /// batched query was in flight. Reading new events takes priority over closing.
    fn plan(
        &mut self,
        thread_id: ExecutionScope,
        mut head: Head,
        now: Instant,
        cycle: u64,
    ) -> Option<Work> {
        // A pending poll for the previous last follower can return after a
        // new registration. Only its own initial read can seed the watch.
        if !self.initialized {
            return None;
        }
        let pending = self.idle.pending.take();
        if head.last_event_seq > self.known {
            if self.readers > 0 {
                return Some(Work::Events(EventQuery {
                    thread_id,
                    known: self.known,
                    head,
                    seed_needed: self.check.waiting(),
                }));
            }
            // Only watches follow it: the head is all they need.
            self.known = head.last_event_seq;
            self.recent.clear();
            self.check = Check::Waiting;
        }
        self.last_polled = Some(now);
        if !head.deleted && head.running_run.is_none() {
            head.idle_cycle = pending
                .filter(|probe| probe.seq == head.last_event_seq)
                .map(|probe| probe.cycle);
        }
        publish(self, &head);
        if head.last_event_seq == self.known && self.idle.needs_probe(&head) {
            return Some(Work::Idle(
                thread_id,
                IdleProbe {
                    cycle,
                    seq: self.known,
                },
            ));
        }
        None
    }
}

/// Read all due heads in one batch. This also confirms completed idle probes.
/// A thread that did not move is published at once;
/// the moved ones are returned to be read (output.md "자기에게 붙은 구독자가 보는 thread들의 순번을 한
/// 번의 조회로 확인하고, 움직인 thread의 새 이벤트만 읽는다").
async fn plan(inner: &Inner, in_flight: &HashSet<ExecutionScope>) -> Vec<Work> {
    let cycle = inner.cycles.fetch_add(1, Ordering::SeqCst) + 1;
    let now = Instant::now();
    let ids: Vec<ExecutionScope> = inner
        .threads()
        .iter_mut()
        .filter(|(id, followed)| {
            !in_flight.contains(*id) && followed.due(now, inner.settings.idle_poll)
        })
        .map(|(id, followed)| {
            followed.woken = false;
            id.clone()
        })
        .collect();
    if ids.is_empty() {
        return Vec::new();
    }
    let heads = match inner.store.thread_heads(&ids).await {
        Ok(heads) => heads,
        Err(error) => {
            tracing::warn!(%error, threads = ids.len(), "the tailer could not read the threads' heads; it tries again next cycle");
            let mut threads = inner.threads();
            for thread_id in &ids {
                if let Some(followed) = threads.get_mut(thread_id) {
                    followed.woken = true;
                }
            }
            return Vec::new();
        }
    };
    let mut heads: HashMap<ExecutionScope, Head> = heads
        .into_iter()
        .map(|head| (head.scope.clone(), head_of(head)))
        .collect();
    let mut threads = inner.threads();
    ids.into_iter()
        .filter_map(|id| {
            // An unknown thread can be followed before its first event (core RD4).
            let head = heads.remove(&id).unwrap_or_default();
            threads.get_mut(&id)?.plan(id, head, now, cycle)
        })
        .collect()
}

/// Share checks across subscribers. A new waiter must get a newer check
/// even if the preceding one was positive at the very same sequence.
#[derive(Default)]
struct IdleWaiters {
    count: usize,
    since: u64,
    /// A positive result remains provisional until the next batched head read.
    pending: Option<IdleProbe>,
}

impl IdleWaiters {
    fn needs_probe(&self, head: &Head) -> bool {
        self.count > 0
            && !head.deleted
            && head.running_run.is_none()
            && head.idle_cycle.is_none_or(|cycle| cycle <= self.since)
    }
}

struct IdleProbe {
    cycle: u64,
    seq: u64,
}

impl IdleProbe {
    async fn run(self, inner: &Inner, thread: &ExecutionScope) {
        match inner.store.thread_activity(thread).await {
            Ok(activity) if activity.is_idle() => {
                if let Some(followed) = inner.threads().get_mut(thread)
                    && followed.idle.count > 0
                    && followed.known == self.seq
                    && !followed.woken
                {
                    followed.idle.pending = Some(self);
                    followed.woken = true;
                }
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%thread, %error, "the idle probe failed; it is tried again next cycle");
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadState {
    Complete,
    MorePages,
    Failed,
}

/// What one job read: each event as kept, and decoded once for the check.
struct Read {
    job: EventQuery,
    events: Vec<(Arc<Logged>, Option<Event>)>,
    state: ReadState,
    seed: Option<Vec<ag_ui::Message>>,
}

async fn read_events(store: &SubscriptionReads, mut job: EventQuery) -> Read {
    let (events, state) = read_new(store, &job).await;
    if state == ReadState::Complete && !job.head.deleted && holed(&job, &events) {
        // Events missing below the head are a hole only when the thread is still there: another
        // process may have deleted it and purged them since its head was read.
        match store
            .thread_heads(std::slice::from_ref(&job.thread_id))
            .await
        {
            Ok(heads) => {
                job.head.deleted = heads.first().is_none_or(|head| head.deleted_at.is_some());
            }
            Err(error) => {
                tracing::warn!(thread = %job.thread_id, %error, "the tailer could not read whether the thread still exists; it reads again next cycle");
            }
        }
    }
    let seed = if (job.seed_needed || events.iter().any(|(_, event)| event.is_none()))
        && events
            .iter()
            .any(|(_, event)| matches!(event, Some(Event::RunStarted(_))))
    {
        match seed(store, &job.thread_id).await {
            Ok(seed) => Some(seed),
            Err(error) => {
                tracing::warn!(thread = %job.thread_id, %error, "the check's seed could not be read; it starts at a later RUN_STARTED");
                None
            }
        }
    } else {
        None
    };
    Read {
        job,
        events,
        state,
        seed,
    }
}

/// Whether a complete read left events below the head missing: a jump in the sequence, or an end
/// short of the head, that pruning does not explain.
fn holed(job: &EventQuery, events: &[(Arc<Logged>, Option<Event>)]) -> bool {
    if job.head.last_pruned_event_seq >= job.head.last_event_seq {
        return false;
    }
    let mut expected = job.known + 1;
    for (logged, _) in events {
        if logged.seq != expected && logged.seq > job.head.last_pruned_event_seq + 1 {
            return true;
        }
        expected = logged.seq + 1;
    }
    expected <= job.head.last_event_seq
}

/// The events after `job.known` up to the head, at most `PAGES_PER_CYCLE` pages; `false` when
/// some are left for the next cycle.
async fn read_new(
    store: &SubscriptionReads,
    job: &EventQuery,
) -> (Vec<(Arc<Logged>, Option<Event>)>, ReadState) {
    let mut read = Vec::new();
    let mut after = job.known;
    let mut remaining = crate::PAGE_BYTES;
    for _ in 0..PAGES_PER_CYCLE {
        match store
            .event_page(
                &job.thread_id,
                after,
                Some(job.head.last_event_seq),
                PAGE,
                remaining,
            )
            .await
        {
            Ok(events) => {
                let empty = events.is_empty();
                for event in events {
                    after = event.seq;
                    let (logged, event) = Logged::read(&job.thread_id, &event);
                    remaining = remaining.saturating_sub(logged.text.len());
                    read.push((Arc::new(logged), event));
                }
                if empty || after >= job.head.last_event_seq {
                    return (read, ReadState::Complete);
                }
                if remaining == 0 {
                    break;
                }
            }
            Err(error) => {
                tracing::warn!(thread = %job.thread_id, %error, "the tailer could not read the thread's events; it tries again next cycle");
                return (read, ReadState::Failed);
            }
        }
    }
    (read, ReadState::MorePages)
}

/// Adds what a read brought to the thread's recent events and its check, then publishes the
/// new head. A gap above the pruned point stops it: `known` does not move past a hole that is not
/// pruning.
fn take_in(inner: &Inner, read: Read) {
    let now = Instant::now();
    let thread_id = &read.job.thread_id;
    let mut threads = inner.threads();
    let Some(followed) = threads.get_mut(thread_id).filter(|f| f.initialized) else {
        return;
    };
    followed.last_polled = Some(now);
    followed.retry = if read.state == ReadState::Failed {
        inner.read_retries.fetch_add(1, Ordering::Relaxed);
        let delay = followed
            .retry
            .map_or(Duration::from_millis(50), |(_, delay)| {
                (delay * 2).min(Duration::from_secs(2))
            });
        Some((now + delay, delay))
    } else {
        None
    };
    let pruned = read.job.head.last_pruned_event_seq;
    let mut gap = None;
    for (logged, event) in read.events {
        if logged.seq <= followed.known {
            continue;
        }
        if logged.seq != followed.known + 1 {
            if logged.seq > followed.known.max(pruned) + 1 {
                gap = Some(logged.seq);
                break;
            }
            // Pruned before it was read: the recent events stay one unbroken run.
            followed.recent.clear();
        }
        followed.known = logged.seq;
        if event.is_none() {
            followed.check = Check::Waiting;
        }
        if let Some(event) = &event
            && let Some(error) = followed.check.observe(event, read.seed.as_deref())
        {
            inner.report(thread_id, logged.seq, &error);
        }
        followed.recent.push(logged);
    }
    let unread = read.job.head.last_event_seq > followed.known;
    if read.job.head.deleted && read.state == ReadState::Complete && (gap.is_some() || unread) {
        // Deleted, and the rest purged: not a hole.
        gap = None;
        followed.gone = true;
    } else if gap.is_none() && read.state == ReadState::Complete && unread {
        if pruned >= read.job.head.last_event_seq {
            // Everything up to the head is pruned: nothing is left to read.
            followed.recent.clear();
            followed.known = read.job.head.last_event_seq;
        } else {
            // The read ended short of the head with no error: the next event is missing.
            gap = Some(read.job.head.last_event_seq);
        }
    }
    match gap {
        Some(next) => {
            let (since, reported) = followed.gap.get_or_insert((now, false));
            if now.duration_since(*since) >= GAP_WAIT && !*reported {
                *reported = true;
                tracing::error!(
                    thread = %thread_id,
                    after = followed.known,
                    next,
                    "the thread's events have a hole that is not pruning; the tailer waits at it"
                );
            }
            followed.woken = true;
        }
        None => followed.gap = None,
    }
    if read.state != ReadState::Complete || followed.idle.needs_probe(&read.job.head) {
        followed.woken = true;
    }
    publish(followed, &read.job.head);
}

/// Publishes the thread's head as the tailer has read it: up to `known`, with the store's pruned
/// point, run and deletion, the gap state and the idle verdict.
fn publish(followed: &mut Followed, store: &Head) {
    let stuck = followed
        .gap
        .is_some_and(|(since, _)| since.elapsed() >= GAP_WAIT);
    let mut published = Head {
        last_event_seq: followed.known,
        last_pruned_event_seq: store.last_pruned_event_seq,
        running_run: store.running_run.clone(),
        tombstoned: store.deleted,
        deleted: store.deleted && (followed.gone || followed.known >= store.last_event_seq),
        stuck,
        idle_cycle: store
            .idle_cycle
            .filter(|_| followed.known == store.last_event_seq),
    };
    followed.head.send_if_modified(|current| {
        published.tombstoned |= current.tombstoned;
        if *current == published {
            false
        } else {
            *current = published;
            true
        }
    });
}

/// A subscription's (or a watch's) hold on one thread; dropping the last one stops following
/// the thread.
pub(crate) struct Follow {
    thread_id: ExecutionScope,
    head: watch::Receiver<Head>,
    tailer: EventTailer,
    /// The cycle count when this follower began to wait for the idle probe.
    idle_since: Option<u64>,
    /// A subscription's follow (it reads events), not a watch's.
    reads_events: bool,
}

impl Follow {
    /// The first completed snapshot wins. A concurrent follower still uses
    /// its own snapshot for replay and never rewinds this shared watch.
    pub(crate) fn initialize(&mut self, snapshot: Option<ThreadHead>) {
        let mut threads = self.tailer.inner.threads();
        if let Some(followed) = threads.get_mut(&self.thread_id)
            && !followed.initialized
        {
            let head = snapshot.map_or_default(head_of);
            followed.initialized = true;
            followed.known = head.last_event_seq;
            publish(followed, &head);
            self.head.borrow_and_update();
            if followed.woken {
                self.tailer.inner.wake.notify_one();
            }
        }
    }

    /// The thread's head as the tailer last read it.
    pub(crate) fn head(&self) -> Head {
        self.head.borrow().clone()
    }

    /// Waits for the head to move; `None` once the tailer is closed.
    pub(crate) async fn changed(&mut self) -> Option<Head> {
        let closed = self.tailer.inner.closed.clone();
        tokio::select! {
            () = closed.cancelled() => None,
            changed = self.head.changed() => {
                changed.ok()?;
                Some(self.head.borrow_and_update().clone())
            }
        }
    }

    /// Register once. Only a probe started in a later cycle can close this follower.
    pub(crate) fn want_idle(&mut self) -> u64 {
        if let Some(since) = self.idle_since {
            return since;
        }
        let since = self.tailer.cycles();
        if let Some(followed) = self.tailer.inner.threads().get_mut(&self.thread_id) {
            // A later subscriber needs a fresh probe, but unlike a write it must
            // not invalidate the one already in flight for earlier subscribers.
            if followed.idle.count == 0 {
                followed.woken = true;
            }
            followed.idle.count += 1;
            followed.idle.since = followed.idle.since.max(since);
        }
        self.idle_since = Some(since);
        self.tailer.inner.wake.notify_one();
        since
    }

    /// Events after `after`, in order, at most `limit`: from the recent events the tailer read,
    /// or from the store when they reach further back.
    pub(crate) async fn read(&self, after: u64, limit: u32) -> Result<Vec<Arc<Logged>>> {
        {
            let threads = self.tailer.inner.threads();
            if let Some(followed) = threads.get(&self.thread_id)
                && let Some(first) = followed.recent.front()
                && first.seq <= after + 1
                && after < followed.known
            {
                return Ok(followed
                    .recent
                    .iter()
                    .filter(|logged| logged.seq > after)
                    .take(limit as usize)
                    .cloned()
                    .collect());
            }
        }
        let events = self
            .tailer
            .inner
            .store
            .event_page(&self.thread_id, after, None, limit, crate::PAGE_BYTES)
            .await?;
        Ok(events
            .into_iter()
            .map(|event| Arc::new(Logged::read(&self.thread_id, &event).0))
            .collect())
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.tailer.unfollow(
            &self.thread_id,
            self.idle_since.is_some(),
            self.reads_events,
        );
    }
}

#[cfg(all(test, feature = "testing"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;
    use stonetread_core::{
        EventDraft, ExecutionScope, Message, Store, Subscribe, ThreadInput, ThreadMoment,
    };
    use stonetread_store::MemoryStore;

    use super::{ENTRY_OVERHEAD, EventTailer, TailerSettings};
    use crate::{RECENT, RECENT_BYTES, Subscriptions};

    /// Writes `count` `CUSTOM` events of `bytes` value characters each, in one wrapping run, with
    /// a person's message `id`.
    async fn write(
        store: &dyn Store,
        thread: &ExecutionScope,
        id: &str,
        count: usize,
        bytes: usize,
    ) {
        let value = "x".repeat(bytes);
        let run = format!("news {id}");
        let thread_id = thread.to_string();
        let plan = move |_: &ThreadMoment| -> Vec<EventDraft> {
            let mut drafts = vec![EventDraft::new(
                "RUN_STARTED",
                json!({ "type": "RUN_STARTED", "threadId": thread_id, "runId": run }),
            )];
            drafts.extend((0..count).map(|n| {
                EventDraft::new(
                    "CUSTOM",
                    json!({ "type": "CUSTOM", "name": "big", "value": { "n": n, "text": value } }),
                )
            }));
            drafts.push(EventDraft::new(
                "RUN_FINISHED",
                json!({ "type": "RUN_FINISHED", "threadId": thread_id, "runId": run }),
            ));
            drafts
        };
        let input = ThreadInput::new(thread)
            .by("user:1")
            .messages([Message::user("hi").id(id)]);
        store.record_input(input, &plan).await.unwrap();
    }

    /// The recent events of a followed thread: how many, how many bytes, and their seqs.
    fn kept(tailer: &EventTailer, thread: &ExecutionScope) -> (usize, usize, Vec<u64>) {
        let threads = tailer.inner.threads();
        let recent = &threads.get(thread).unwrap().recent;
        let seqs: Vec<u64> = recent.iter().map(|logged| logged.seq).collect();
        let bytes = recent
            .iter()
            .map(|logged| logged.text.len() + ENTRY_OVERHEAD)
            .sum::<usize>();
        assert_eq!(bytes, recent.bytes, "the count of bytes kept is exact");
        (seqs.len(), bytes, seqs)
    }

    #[tokio::test]
    async fn delayed_watch_initialization_never_rewinds_or_revives_a_thread() {
        let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
        let thread = ExecutionScope::from("t-1");
        let mut settings = TailerSettings::new(Duration::from_millis(5));
        settings.manual = true;
        let tailer = EventTailer::start(Arc::clone(&store), settings);
        let (mut late, pending) = tailer.register(&thread, false);
        assert!(pending);
        write(store.as_ref(), &thread, "u1", 1, 1).await;
        let (mut early, pending) = tailer.register(&thread, false);
        assert!(pending);
        let head = store
            .thread_heads(std::slice::from_ref(&thread))
            .await
            .unwrap()
            .pop()
            .unwrap();
        let end = head.last_event_seq;
        tailer.mark_deleted(&thread);
        early.initialize(Some(head));
        late.initialize(None);
        assert_eq!(late.head().last_event_seq, end);
        assert!(late.head().tombstoned);
        assert!(early.head().tombstoned);
    }

    #[tokio::test]
    async fn reconnect_inside_a_wrapping_run_longer_than_one_page() {
        let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
        let thread = ExecutionScope::from("t-1");
        let count = crate::PAGE + 2;
        write(store.as_ref(), &thread, "u1", count as usize, 1).await;
        let interval = Duration::from_millis(5);
        let mut settings = TailerSettings::new(interval);
        settings.manual = true;
        let tailer = EventTailer::start(Arc::clone(&store), settings);
        let subscriptions = Subscriptions::new(store, tailer, interval);
        let cursor = u64::from(count);
        let mut stream = subscriptions
            .subscribe(&thread, Subscribe::after(cursor))
            .await
            .unwrap();
        let reopened = stream.next().await.unwrap().unwrap();
        assert_eq!(reopened.seq, Some(cursor));
        assert!(matches!(
            reopened.event().unwrap().unwrap(),
            ag_ui::Event::RunStarted(_)
        ));
        let next = stream.next().await.unwrap().unwrap();
        assert_eq!(next.seq, Some(cursor + 1));
        assert!(matches!(
            next.event().unwrap().unwrap(),
            ag_ui::Event::Custom(_)
        ));
    }

    /// A followed thread keeps at most `RECENT` events and
    /// `RECENT_BYTES` bytes of them, the newest, as one unbroken run; a subscriber still gets
    /// every event, the older ones read from the store.
    #[tokio::test]
    async fn the_recent_events_are_bounded_by_bytes_and_by_count() {
        let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
        let thread = ExecutionScope::from("t-1");
        let mut settings = TailerSettings::new(Duration::from_millis(5));
        settings.manual = true;
        let tailer = EventTailer::start(Arc::clone(&store), settings);
        let subscriptions =
            Subscriptions::new(Arc::clone(&store), tailer.clone(), Duration::from_millis(5));
        let mut subscription = subscriptions
            .subscribe(&thread, Subscribe::beginning())
            .await
            .unwrap();

        // 40 events of 20 KiB: 800 KiB written, at most 256 KiB kept.
        write(store.as_ref(), &thread, "u1", 40, 20 * 1024).await;
        // What `Waking` does after a write; an idle thread is otherwise polled every second.
        tailer.wake(&thread);
        tailer.tick().await;
        let head = store
            .thread_heads(std::slice::from_ref(&thread))
            .await
            .unwrap()[0]
            .last_event_seq;
        let (count, bytes, seqs) = kept(&tailer, &thread);
        assert!(bytes <= RECENT_BYTES, "{bytes} bytes kept");
        let one = 20 * 1024 + ENTRY_OVERHEAD;
        assert!(
            count >= RECENT_BYTES / one - 1 && count <= RECENT_BYTES / one + 1,
            "{count} kept"
        );
        assert_eq!(seqs.last(), Some(&head), "the newest");
        assert!(
            seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "one unbroken run"
        );

        // 1,500 small events: the count bounds it.
        write(store.as_ref(), &thread, "u2", 1_500, 10).await;
        tailer.wake(&thread);
        tailer.tick().await;
        let (count, bytes, _) = kept(&tailer, &thread);
        assert_eq!(count, RECENT);
        assert!(bytes <= RECENT_BYTES, "{bytes} bytes kept");

        // The subscriber, which has read nothing yet, gets every event, in order, as stored.
        let head = store
            .thread_heads(std::slice::from_ref(&thread))
            .await
            .unwrap()[0]
            .last_event_seq;
        let stored = store.events(&thread, 0, None, 10_000).await.unwrap();
        let mut seen = Vec::new();
        while seen.len() < stored.len() {
            let frame = tokio::time::timeout(Duration::from_secs(5), subscription.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            seen.push(frame);
        }
        assert_eq!(seen.last().unwrap().seq, Some(head));
        for (frame, stored) in seen.iter().zip(&stored) {
            assert_eq!(frame.seq, Some(stored.seq));
            assert_eq!(frame.text(), stored.payload.to_string());
        }
        tailer.close().await;
    }
}
