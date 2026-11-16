//! `EventTailer`, the production check per watched thread, and `Waking` (output.md "이벤트 기록";
//! overview.md "뒤에서 도는 일"; decisions.md C; phase 5 review §2; rulings item 4).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ag_ui::Event;
use ag_ui::server::{RunProgress, VerificationError};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use stonetread_core::{
    AgentKey, Author, CancelOutcome, CancelTarget, CompactionRecord, EventBatch, EventPlan,
    EventRange, ExpiredQuestion, Fence, Fenced, Grant, GrantId, GrantLookup, GrantQuery,
    InputOutcome, LeaseState, MessageQuery, ModelCallFinish, ModelCallRecord, ModelCallStart,
    NewCompaction, NewGrant, NewRun, ObserverRow, PostQuestion, PostedQuestion, Prepared,
    PruneOutcome, QuestionId, QuestionQuery, QuestionRecord, Release, Result, RunFinish,
    RunFinished, RunId, RunPreparation, RunQuery, RunRecord, RunRef, RunRequested, RunStartWrite,
    RunSummary, RunSummaryQuery, StartOutcome, StepInput, StepStart, StepWrite, StepWritten, Store,
    StoreFuture, StoredConversation, StoredEvent, StoredMessage, ThreadActivity, ThreadHead,
    ThreadId, ThreadInput, ThreadRecord, ToolCallQuery, ToolCallRecord, ToolCallStart,
    ToolCallStarted, ToolCallUpdate,
};
use tokio::sync::{Notify, watch};
use tokio::task::{AbortHandle, JoinError, JoinHandle};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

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
    /// The thread is deleted (review Q5).
    pub deleted: bool,
    /// The tailer has been held at a gap above the pruned point for `GAP_WAIT` (review F8).
    pub stuck: bool,
    /// The idle probe (review F14): the cycle that judged the thread, and whether it was idle with
    /// every event up to `last_event_seq` read. Judged only while someone waits for it.
    pub idle: Option<(u64, bool)>,
}

/// One event of the log as the tailer keeps it: the stored payload once, as the compact text that
/// SSE sends (the performance review F3). The text keeps every field as stored, which a decoded
/// event would not (g11), and is the smallest form; a subscriber decodes the frames it yields.
#[derive(Debug)]
pub(crate) struct Logged {
    pub seq: u64,
    pub text: Arc<str>,
}

/// What one kept event costs besides its text: the `Logged`, its `Arc`'s counts, and its slot.
const ENTRY_OVERHEAD: usize = std::mem::size_of::<Logged>()
    + 2 * std::mem::size_of::<usize>()
    + std::mem::size_of::<Arc<Logged>>();

impl Logged {
    /// A stored event as kept, and decoded once for the reader that needs it now (the check, a
    /// catch-up). An event that does not decode is logged here.
    pub(crate) fn read(thread_id: &ThreadId, stored: &StoredEvent) -> (Self, Option<Event>) {
        let event = match wire::decode(&stored.payload) {
            Ok(event) => Some(event),
            Err(error) => {
                tracing::warn!(thread = %thread_id, seq = stored.seq, event_type = %stored.event_type, %error, "a stored event does not decode as an AG-UI event");
                None
            }
        };
        let logged = Self {
            seq: stored.seq,
            text: stored.payload.to_string().into(),
        };
        (logged, event)
    }

    /// The event, decoded from its text; `None` when it does not decode (logged when read).
    pub(crate) fn event(&self) -> Option<Event> {
        wire::decode_text(&self.text).ok()
    }

    fn bytes(&self) -> usize {
        self.text.len() + ENTRY_OVERHEAD
    }
}

/// A followed thread's recent events: one unbroken run of sequence numbers, bounded by
/// `RECENT` events and by `RECENT_BYTES` (the performance review F3).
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

/// The production check of one followed thread (rulings item 4; brief 6.20): a `RunProgress`
/// with `verify`, seeded with the thread's visible messages when it starts checking (review F4),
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
    /// only its head: no events read, no check, no seed (review F7).
    readers: usize,
    head: watch::Sender<Head>,
    /// The last event read into `recent` (the head at follow time before the first read).
    known: u64,
    recent: Recent,
    woken: bool,
    last_polled: Option<Instant>,
    check: Check,
    /// Since when the tailer has been held at a gap above the pruned point, and whether it was
    /// reported.
    gap: Option<(Instant, bool)>,
    /// The thread was deleted and the events after `known` were purged before the tailer read
    /// them: what it read is all there is (dogfooding D30). It is not read again.
    gone: bool,
    /// How many subscriptions wait for the idle probe.
    idle_waiters: usize,
}

struct Inner {
    store: Arc<dyn Store>,
    settings: TailerSettings,
    threads: Mutex<HashMap<ThreadId, Followed>>,
    wake: Notify,
    failures: AtomicU64,
    closed: CancellationToken,
    /// Cycles started, for the idle probe's verdicts.
    cycles: AtomicU64,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn threads(&self) -> MutexGuard<'_, HashMap<ThreadId, Followed>> {
        // Nothing under this lock can leave the map half changed: a panic in it leaves it whole.
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, thread_id: &ThreadId, seq: u64, error: &VerificationError) {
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
            store,
            settings,
            threads: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            failures: AtomicU64::new(0),
            closed: CancellationToken::new(),
            cycles: AtomicU64::new(0),
            task: Mutex::new(None),
        });
        if !manual {
            let task = tokio::spawn(poll_loop(Arc::clone(&inner)));
            *inner.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        }
        Self { inner }
    }

    /// This process just wrote events of the thread: poll it at once (output.md "같은 pod의
    /// 구독자는 방금 쓴 묶음을 바로 받는다").
    pub fn wake(&self, thread_id: &ThreadId) {
        let followed = {
            let mut threads = self.inner.threads();
            threads
                .get_mut(thread_id)
                .map(|followed| followed.woken = true)
                .is_some()
        };
        if followed {
            self.inner.wake.notify_one();
        }
    }

    /// How many events the production check (and the check of each catch-up) has refused since
    /// start (rulings item 4: "a counter"). For tests: each refusal is logged at `error` with the
    /// thread, the seq and the rule, which is what production reads.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn check_failures(&self) -> u64 {
        self.inner.failures.load(Ordering::Relaxed)
    }

    /// Stops the loop and waits for its task to end; a poll in flight is dropped, not finished
    /// (review F13). Every subscription and watch on it sees the tailer closed.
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
            .map(|job| read_job(Arc::clone(&inner.store), job))
            .buffer_unordered(TAIL_CONCURRENCY)
            .for_each(|read| {
                take_in(inner, read);
                std::future::ready(())
            })
            .await;
    }

    /// A catch-up whose making was refused somewhere: reported like a refusal of the production
    /// check, once per catch-up (brief 2.5 "Checked once when built").
    pub(crate) fn report_catch_up(&self, thread_id: &ThreadId, position: u64, refusals: &[String]) {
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
    /// else (review F7). `reads_events`: a subscription; a watch only needs the head.
    pub(crate) async fn follow(&self, thread_id: &ThreadId, reads_events: bool) -> Result<Follow> {
        if let Some(follow) = self.join_followed(thread_id, reads_events) {
            return Ok(follow);
        }
        let head = self
            .inner
            .store
            .thread_heads(std::slice::from_ref(thread_id))
            .await?
            .into_iter()
            .next()
            .map_or_default(head_of);
        let mut threads = self.inner.threads();
        if let Some(followed) = threads.get_mut(thread_id) {
            followed.followers += 1;
            followed.readers += usize::from(reads_events);
            return Ok(self.follow_handle(thread_id, followed.head.subscribe(), reads_events));
        }
        let known = head.last_event_seq;
        let (sender, receiver) = watch::channel(head);
        threads.insert(
            thread_id.clone(),
            Followed {
                followers: 1,
                readers: usize::from(reads_events),
                head: sender,
                known,
                recent: Recent::default(),
                woken: false,
                last_polled: None,
                check: Check::Waiting,
                gap: None,
                gone: false,
                idle_waiters: 0,
            },
        );
        Ok(self.follow_handle(thread_id, receiver, reads_events))
    }

    fn join_followed(&self, thread_id: &ThreadId, reads_events: bool) -> Option<Follow> {
        let mut threads = self.inner.threads();
        let followed = threads.get_mut(thread_id)?;
        followed.followers += 1;
        followed.readers += usize::from(reads_events);
        Some(self.follow_handle(thread_id, followed.head.subscribe(), reads_events))
    }

    fn follow_handle(
        &self,
        thread_id: &ThreadId,
        head: watch::Receiver<Head>,
        reads_events: bool,
    ) -> Follow {
        Follow {
            thread_id: thread_id.clone(),
            head,
            tailer: self.clone(),
            idle_since: None,
            reads_events,
        }
    }

    fn unfollow(&self, thread_id: &ThreadId, idle_waiter: bool, reader: bool) {
        let mut threads = self.inner.threads();
        if let Some(followed) = threads.get_mut(thread_id) {
            if idle_waiter {
                followed.idle_waiters = followed.idle_waiters.saturating_sub(1);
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
        deleted: head.deleted_at.is_some(),
        stuck: false,
        idle: None,
    }
}

/// The thread's visible messages as AG-UI messages, for the check's seed.
async fn seed(store: &dyn Store, thread_id: &ThreadId) -> Result<Vec<ag_ui::Message>> {
    let query = MessageQuery::new(thread_id).visible_only();
    Ok(store
        .messages(&query)
        .await?
        .iter()
        .filter_map(|message| wire::message(message, Some(message.seq)))
        .collect())
}

/// A read in flight in the loop: its thread, and the read's task.
type InFlight = BoxFuture<'static, (ThreadId, std::result::Result<Read, JoinError>)>;

/// The background loop: a cycle every `flush_interval` or on a wake; the moved threads' reads run
/// as their own tasks, at most `TAIL_CONCURRENCY` at once, the others queued and started as reads
/// complete; each is taken in as soon as it completes. A thread whose read is queued or in flight
/// is not planned again until it completes, and one slow read delays only its own thread (review
/// F3).
async fn poll_loop(inner: Arc<Inner>) {
    let mut reads: FuturesUnordered<InFlight> = FuturesUnordered::new();
    let mut busy: HashMap<ThreadId, AbortHandle> = HashMap::new();
    let mut queued: VecDeque<Job> = VecDeque::new();
    let mut next_cycle = Instant::now() + inner.settings.flush_interval;
    loop {
        // Start queued reads while there is room.
        while busy.len() < TAIL_CONCURRENCY
            && let Some(job) = queued.pop_front()
        {
            let thread_id = job.thread_id.clone();
            let task = tokio::spawn(read_job(Arc::clone(&inner.store), job));
            busy.insert(thread_id.clone(), task.abort_handle());
            reads.push(async move { (thread_id, task.await) }.boxed());
        }
        tokio::select! {
            () = inner.closed.cancelled() => break,
            Some((thread_id, read)) = reads.next(), if !reads.is_empty() => {
                busy.remove(&thread_id);
                match read {
                    Ok(read) => take_in(&inner, read),
                    Err(error) => {
                        tracing::error!(thread = %thread_id, %error, "a tailer read failed; the thread is read again next cycle");
                        if let Some(followed) = inner.threads().get_mut(&thread_id) {
                            followed.woken = true;
                        }
                    }
                }
                continue;
            }
            () = tokio::time::sleep_until(next_cycle) => {}
            () = inner.wake.notified() => {}
        }
        let mut in_flight: HashSet<ThreadId> = busy.keys().cloned().collect();
        in_flight.extend(queued.iter().map(|job| job.thread_id.clone()));
        let jobs = tokio::select! {
            () = inner.closed.cancelled() => break,
            jobs = plan(&inner, &in_flight) => jobs,
        };
        next_cycle = Instant::now() + inner.settings.flush_interval;
        queued.extend(jobs);
    }
    // Reads in flight are dropped, not finished (review F13).
    for task in busy.values() {
        task.abort();
    }
}

/// What a cycle decided to read for one thread.
struct Job {
    thread_id: ThreadId,
    /// The last event already read.
    known: u64,
    /// The thread's head in the store.
    head: Head,
    /// The check waits for a `RUN_STARTED`: read its seed if this read brings one.
    seed_needed: bool,
}

struct Due {
    thread_id: ThreadId,
    known: u64,
    seed_needed: bool,
    probe: bool,
    /// Some subscription reads the thread's events.
    read: bool,
}

/// One cycle's planning: the due threads' heads in one read, after the idle probe of the threads
/// whose subscribers wait for it (review F14). A thread that did not move is published at once;
/// the moved ones are returned to be read (output.md "자기에게 붙은 구독자가 보는 thread들의 순번을 한
/// 번의 조회로 확인하고, 움직인 thread의 새 이벤트만 읽는다").
async fn plan(inner: &Inner, in_flight: &HashSet<ThreadId>) -> Vec<Job> {
    let cycle = inner.cycles.fetch_add(1, Ordering::SeqCst) + 1;
    let now = Instant::now();
    let due: Vec<Due> = {
        let mut threads = inner.threads();
        threads
            .iter_mut()
            .filter(|(thread_id, followed)| !in_flight.contains(*thread_id) && !followed.gone)
            .filter_map(|(thread_id, followed)| {
                let head = followed.head.borrow();
                let probe =
                    followed.idle_waiters > 0 && head.running_run.is_none() && !head.deleted;
                let due = followed.woken
                    || head.running_run.is_some()
                    || probe
                    || followed
                        .last_polled
                        .is_none_or(|at| now.duration_since(at) >= inner.settings.idle_poll);
                drop(head);
                due.then(|| {
                    followed.woken = false;
                    Due {
                        thread_id: thread_id.clone(),
                        known: followed.known,
                        seed_needed: followed.check.waiting(),
                        probe,
                        read: followed.readers > 0,
                    }
                })
            })
            .collect()
    };
    if due.is_empty() {
        return Vec::new();
    }
    // The idle probe comes before the heads: a write between the two moves the head, so an idle
    // verdict with an unchanged head means nothing was written since the probe.
    let probes = probe_idle(inner, &due).await;
    let ids: Vec<ThreadId> = due.iter().map(|due| due.thread_id.clone()).collect();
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
    let mut heads: HashMap<ThreadId, Head> = heads
        .into_iter()
        .map(|head| (head.thread_id.clone(), head_of(head)))
        .collect();
    let mut jobs = Vec::new();
    let mut threads = inner.threads();
    for due in due {
        // A thread the store does not know keeps the head (0, 0, none): it can be followed
        // before its first event (core RD4).
        let mut head = heads.remove(&due.thread_id).unwrap_or_default();
        head.idle = probes.get(&due.thread_id).map(|idle| (cycle, *idle));
        if head.last_event_seq > due.known && due.read {
            jobs.push(Job {
                thread_id: due.thread_id,
                known: due.known,
                head,
                seed_needed: due.seed_needed,
            });
        } else if let Some(followed) = threads.get_mut(&due.thread_id) {
            followed.last_polled = Some(now);
            if followed.readers == 0 && head.last_event_seq > followed.known {
                // Only watches follow it: the head is all they need (review F7).
                followed.known = head.last_event_seq;
                followed.recent.clear();
                followed.check = Check::Waiting;
            }
            publish(followed, &head);
        }
    }
    jobs
}

/// The idle verdict of each due thread whose subscribers wait for one: one `thread_activity`
/// read per thread, at most `TAIL_CONCURRENCY` at once (review F14).
async fn probe_idle(inner: &Inner, due: &[Due]) -> HashMap<ThreadId, bool> {
    let probing: Vec<ThreadId> = due
        .iter()
        .filter(|due| due.probe)
        .map(|due| due.thread_id.clone())
        .collect();
    futures::stream::iter(probing)
        .map(|thread_id| async move {
            let activity = inner.store.thread_activity(&thread_id).await;
            (thread_id, activity)
        })
        .buffer_unordered(TAIL_CONCURRENCY)
        .filter_map(|(thread_id, activity)| async move {
            match activity {
                Ok(activity) => Some((
                    thread_id,
                    !activity.running && !activity.startable && !activity.observers_untried,
                )),
                Err(error) => {
                    tracing::warn!(thread = %thread_id, %error, "the idle probe failed; it is tried again next cycle");
                    None
                }
            }
        })
        .collect()
        .await
}

/// What one job read: each event as kept, and decoded once for the check.
struct Read {
    job: Job,
    events: Vec<(Arc<Logged>, Option<Event>)>,
    /// Every page up to the head was read.
    complete: bool,
    seed: Option<Vec<ag_ui::Message>>,
}

async fn read_job(store: Arc<dyn Store>, mut job: Job) -> Read {
    let (events, complete) = read_new(store.as_ref(), &job).await;
    if complete && !job.head.deleted && holed(&job, &events) {
        // Events missing below the head are a hole only when the thread is still there: another
        // process may have deleted it and purged them since its head was read (dogfooding D30).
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
    let seed = if job.seed_needed
        && events
            .iter()
            .any(|(_, event)| matches!(event, Some(Event::RunStarted(_))))
    {
        match seed(store.as_ref(), &job.thread_id).await {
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
        complete,
        seed,
    }
}

/// Whether a complete read left events below the head missing: a jump in the sequence, or an end
/// short of the head, that pruning does not explain.
fn holed(job: &Job, events: &[(Arc<Logged>, Option<Event>)]) -> bool {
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
async fn read_new(store: &dyn Store, job: &Job) -> (Vec<(Arc<Logged>, Option<Event>)>, bool) {
    let mut read = Vec::new();
    let mut after = job.known;
    for _ in 0..PAGES_PER_CYCLE {
        match store
            .events(&job.thread_id, after, Some(job.head.last_event_seq), PAGE)
            .await
        {
            Ok(events) => {
                let full = events.len() >= PAGE as usize;
                for event in events {
                    after = event.seq;
                    let (logged, event) = Logged::read(&job.thread_id, &event);
                    read.push((Arc::new(logged), event));
                }
                if !full || after >= job.head.last_event_seq {
                    return (read, true);
                }
            }
            Err(error) => {
                tracing::warn!(thread = %job.thread_id, %error, "the tailer could not read the thread's events; it tries again next cycle");
                return (read, false);
            }
        }
    }
    (read, false)
}

/// Adds what a read brought to the thread's recent events and its check, then publishes the
/// new head. A gap above the pruned point stops it: `known` does not move past a hole that is not
/// pruning (review F8).
fn take_in(inner: &Inner, read: Read) {
    let now = Instant::now();
    let thread_id = &read.job.thread_id;
    let mut threads = inner.threads();
    let Some(followed) = threads.get_mut(thread_id) else {
        return;
    };
    followed.last_polled = Some(now);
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
        if let Some(event) = &event
            && let Some(error) = followed.check.observe(event, read.seed.as_deref())
        {
            inner.report(thread_id, logged.seq, &error);
        }
        followed.recent.push(logged);
    }
    let unread = read.job.head.last_event_seq > followed.known;
    if read.job.head.deleted && read.complete && (gap.is_some() || unread) {
        // Deleted, and the rest purged: not a hole (dogfooding D30).
        gap = None;
        followed.gone = true;
    } else if gap.is_none() && read.complete && unread {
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
    if !read.complete {
        followed.woken = true;
        if gap.is_none() {
            inner.wake.notify_one();
        }
    }
    publish(followed, &read.job.head);
}

/// Publishes the thread's head as the tailer has read it: up to `known`, with the store's pruned
/// point, run and deletion, the gap state and the idle verdict.
fn publish(followed: &mut Followed, store: &Head) {
    let stuck = followed
        .gap
        .is_some_and(|(since, _)| since.elapsed() >= GAP_WAIT);
    let published = Head {
        last_event_seq: followed.known,
        last_pruned_event_seq: store.last_pruned_event_seq,
        running_run: store.running_run.clone(),
        deleted: store.deleted && (followed.gone || followed.known >= store.last_event_seq),
        stuck,
        // Idle only when every event up to the store's head is read.
        idle: store
            .idle
            .map(|(cycle, idle)| (cycle, idle && followed.known >= store.last_event_seq)),
    };
    followed.head.send_if_modified(|current| {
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
    thread_id: ThreadId,
    head: watch::Receiver<Head>,
    tailer: EventTailer,
    /// The cycle count when this follower began to wait for the idle probe.
    idle_since: Option<u64>,
    /// A subscription's follow (it reads events), not a watch's.
    reads_events: bool,
}

impl Follow {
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

    /// Asks the tailer to judge the thread idle every cycle from now on (review F14); returns the
    /// cycle count when this follower began to wait: only a verdict of a later cycle counts.
    pub(crate) fn want_idle(&mut self) -> u64 {
        if let Some(since) = self.idle_since {
            return since;
        }
        let since = self.tailer.cycles();
        if let Some(followed) = self.tailer.inner.threads().get_mut(&self.thread_id) {
            followed.idle_waiters += 1;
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
            .events(&self.thread_id, after, None, limit)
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

/// Forwards every `Store` method to the store it wraps, unchanged; after a call that appended
/// events returns `Ok`, wakes the tailer for that thread. Writes nothing of its own (overview.md
/// "출력부는 DB에 아무것도 쓰지 않는다"; brief 6.19). The facade gives it to the engine.
#[derive(Clone)]
pub struct Waking {
    inner: Arc<dyn Store>,
    tailer: EventTailer,
}

impl std::fmt::Debug for Waking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waking").finish_non_exhaustive()
    }
}

impl Waking {
    /// Wraps `inner`; its writes wake `tailer`.
    #[must_use]
    pub fn new(inner: Arc<dyn Store>, tailer: EventTailer) -> Self {
        Self { inner, tailer }
    }

    fn woke<T>(&self, thread_id: &ThreadId, result: Result<T>) -> Result<T> {
        if result.is_ok() {
            self.tailer.wake(thread_id);
        }
        result
    }
}

impl Store for Waking {
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        self.inner.now()
    }

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        let thread_id = request.thread_id.clone();
        Box::pin(async move {
            let result = self.inner.request_run(request, plan).await;
            self.woke(&thread_id, result)
        })
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        let thread_id = input.thread_id.clone();
        Box::pin(async move {
            let result = self.inner.record_input(input, plan).await;
            self.woke(&thread_id, result)
        })
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        let thread_id = match &target {
            CancelTarget::Run(run) => run.thread_id.clone(),
            CancelTarget::Thread(thread_id) => thread_id.clone(),
        };
        Box::pin(async move {
            let result = self.inner.cancel(target, client_tool_timeout, plan).await;
            self.woke(&thread_id, result)
        })
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        self.inner.cancel_requests(runs)
    }

    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(async move {
            let result = self
                .inner
                .expire_question(thread_id, question_id, client_tool_timeout, plan)
                .await;
            self.woke(thread_id, result)
        })
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        Box::pin(async move {
            let result = self.inner.start_run(run, start).await;
            self.woke(&run.thread_id, result)
        })
    }

    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        self.inner.take_over(run, lease_owner, lease_duration)
    }

    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        self.inner.renew_leases(lease_owner, runs, lease_duration)
    }

    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        self.inner.release_run(run, lease_owner, attempt, how)
    }

    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        self.inner.prepare_run(run, fence, preparation)
    }

    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        self.inner.begin_step(run, fence, step)
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        Box::pin(async move {
            let result = self.inner.write_step(run, fence, step).await;
            self.woke(&run.thread_id, result)
        })
    }

    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        self.inner.start_tool_calls(run, fence, calls)
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<stonetread_core::EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        Box::pin(async move {
            let result = self
                .inner
                .update_tool_calls(run, fence, updates, events)
                .await;
            self.woke(&run.thread_id, result)
        })
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        Box::pin(async move {
            let result = self.inner.post_question(run, fence, post).await;
            self.woke(&run.thread_id, result)
        })
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        let threads: Vec<ThreadId> = batches
            .iter()
            .map(|batch| batch.run.thread_id.clone())
            .collect();
        Box::pin(async move {
            let result = self.inner.flush_events(batches).await;
            if result.is_ok() {
                for thread_id in &threads {
                    self.tailer.wake(thread_id);
                }
            }
            result
        })
    }

    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        self.inner.save_compaction(run, fence, compaction)
    }

    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        self.inner.start_model_call(run, fence, call)
    }

    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        self.inner.finish_model_call(run, fence, finish)
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        Box::pin(async move {
            let result = self.inner.finish_run(run, fence, finish, plan).await;
            self.woke(&run.thread_id, result)
        })
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.inner.startable_runs(limit)
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.inner.expired_leases(grace, limit)
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>> {
        self.inner.expired_questions(limit)
    }

    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>> {
        self.inner.threads_to_prune(older_than, limit)
    }

    fn prune_events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        self.inner.prune_events(thread_id, older_than, max_rows)
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        self.inner.due_observers(limit)
    }

    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        self.inner.claim_observer(run, observer, hold_for)
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        self.inner.observer_delivered(run, observer)
    }

    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        self.inner.observer_failed(run, observer, error, retry_in)
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        self.inner.undelivered_observers()
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        self.inner.find_grant(lookup)
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        self.inner.grants(query)
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        self.inner.put_grant(grant)
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        self.inner.revoke_grant(grant_id, by)
    }

    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        self.inner.thread(thread_id)
    }

    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>> {
        self.inner.thread_heads(thread_ids)
    }

    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity> {
        self.inner.thread_activity(thread_id)
    }

    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()> {
        self.inner.archive_thread(thread_id)
    }

    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            let result = self.inner.delete_thread(thread_id, plan).await;
            self.woke(thread_id, result)
        })
    }

    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool> {
        self.inner.purge_thread(thread_id, max_rows)
    }

    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation> {
        self.inner.conversation(thread_id)
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        self.inner.run(run)
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        self.inner.runs(query)
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        self.inner.messages(query)
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        self.inner.tool_calls(query)
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        self.inner.questions(query)
    }

    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        self.inner.latest_compaction(thread_id, agent)
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        self.inner.model_calls(run)
    }

    fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        self.inner.events(thread_id, after_seq, through_seq, limit)
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        self.inner.run_summaries(query)
    }
}

#[cfg(all(test, feature = "testing"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;
    use stonetread_core::{
        EventDraft, Message, Store, Subscribe, ThreadId, ThreadInput, ThreadMoment,
    };
    use stonetread_store::MemoryStore;

    use super::{ENTRY_OVERHEAD, EventTailer, TailerSettings};
    use crate::{RECENT, RECENT_BYTES, Subscriptions};

    /// Writes `count` `CUSTOM` events of `bytes` value characters each, in one wrapping run, with
    /// a person's message `id`.
    async fn write(store: &dyn Store, thread: &ThreadId, id: &str, count: usize, bytes: usize) {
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
    fn kept(tailer: &EventTailer, thread: &ThreadId) -> (usize, usize, Vec<u64>) {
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

    /// The performance review F3: a followed thread keeps at most `RECENT` events and
    /// `RECENT_BYTES` bytes of them, the newest, as one unbroken run; a subscriber still gets
    /// every event, the older ones read from the store.
    #[tokio::test]
    async fn the_recent_events_are_bounded_by_bytes_and_by_count() {
        let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
        let thread = ThreadId::from("t-1");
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
            assert_eq!(frame.payload(), Some(stored.payload.to_string().as_str()));
        }
        tailer.close().await;
    }
}
