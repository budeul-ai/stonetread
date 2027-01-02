//! One slot per (run, attempt). Trace a structural write through `handle` →
//! `enqueue` → `release` → `advance` → `spawn_job` → `on_done`. The writer orders
//! operations while separate tasks do I/O. A busy slot holds its later writes
//! while other slots keep moving.
//!
//! A barrier separates a write from later events. A write carrying events takes
//! the drafts before its barrier. The throttle keeps ticking even when busy.
//! Consecutive deltas merge until the next different event, barrier or batch.
//! A cycle skips busy slots and never overlaps another cycle.
//!
//! `RunPort` sends requests. Each `Write` binds its store method and lost-reply
//! recovery to one typed sender. Only `on_done` advances the structural write's
//! fence or publishes a failure before waking the caller (storage.md, W1–W4).

mod batch;
mod jobs;
mod operation;
mod port;
mod recovery;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use stonetread_core::{
    Author, Error, ErrorCode, EventBatch, EventDraft, EventTranslator, Fence, Fenced, OutputSpeed,
    Result, RunEvent, RunRef, RunScope,
};
use tokio::sync::{mpsc, oneshot};

use crate::body::{RunLost, RunSignals};
use crate::lease::Lease;
use crate::merge::DeltaMerge;
use crate::settings::{MAX_CYCLES_A_TICK, MAX_UNWRITTEN};
use crate::throttle::{Out, OutputThrottle};

pub(crate) use jobs::Jobs;
use operation::Write;
pub use port::RunPort;

/// A run and the attempt this engine holds it in.
pub(crate) type Key = (RunRef, u32);

type Reply<T> = oneshot::Sender<std::result::Result<T, RunLost>>;

// The caller's local trace scope crosses the writer queue with the barrier.
// Batch flushes shared by several runs deliberately have no single parent.
type PendingWrite = Box<(Write, tracing::Span)>;

/// What a `RunPort` or the lifecycle asks of the writer.
pub(crate) enum Command {
    Open(Box<SlotOpen>),
    Emit(Key, RunEvent),
    Speed(Key, OutputSpeed),
    Author(Key, Author),
    Hurry(Key),
    /// The shutdown deadline: every held run lets its text out.
    HurryAll,
    Write(Key, PendingWrite),
    Room(Key, Reply<()>),
    /// One write cycle, as if `elapsed` had passed; `done` is told when it and the writes it
    /// started are over (manual ticks).
    Cycle(Duration, Option<oneshot::Sender<()>>),
    /// The attempt is over here (finished, released or lost): drop its slot.
    Close(Key),
}

/// What a new slot starts with.
pub(crate) struct SlotOpen {
    pub(crate) key: Key,
    pub(crate) fence: Fence,
    pub(crate) author: Author,
    pub(crate) signals: RunSignals,
}

/// What waits for a barrier.
enum Action {
    Write(PendingWrite),
    Author(Author),
}

/// Let out by the throttle, in order: a translated event, or a barrier whose write waits.
enum Pending {
    Draft(EventDraft),
    Barrier(u64),
}

/// One run this process owns, in one attempt.
struct Slot {
    fence: Fence,
    author: Author,
    throttle: OutputThrottle,
    pending: VecDeque<Pending>,
    /// What waits for each barrier, by token.
    writes: HashMap<u64, Action>,
    rooms: Vec<Reply<()>>,
    signals: RunSignals,
    /// A write was refused (rule 4): only final accounting and the failed finish remain.
    refused: bool,
    /// A store call of this run is in flight (its batch, or a write job).
    busy: bool,
    /// Events `emit` dropped on a full backlog (rule 6).
    dropped: u64,
    /// The content delta let out last, joined with the next pieces of the same (F6).
    merge: DeltaMerge,
}

impl Slot {
    fn unwritten(&self) -> usize {
        self.throttle.backlog() + self.pending.len() + usize::from(self.merge.is_open())
    }

    /// Translates one event of the run with the slot's author and queues its drafts.
    fn translate(&mut self, translator: &dyn EventTranslator, key: &Key, event: &RunEvent) {
        let scope = RunScope {
            scope: &key.0.scope,
            run_id: &key.0.run_id,
            author: &self.author,
        };
        for draft in translator.run_event(&scope, event) {
            self.pending.push_back(Pending::Draft(draft));
        }
    }

    /// The drafts ahead of the first barrier (or all of them when there is none).
    fn take_drafts_ahead(&mut self) -> Vec<EventDraft> {
        let mut drafts = Vec::new();
        while let Some(Pending::Draft(_)) = self.pending.front() {
            if let Some(Pending::Draft(draft)) = self.pending.pop_front() {
                drafts.push(draft);
            }
        }
        drafts
    }
}

/// What a job or the cycle call sends back to the writer task.
enum Done {
    Job {
        key: Key,
        tag: Option<u64>,
        finishing: bool,
        completion: Completion,
    },
    Cycle {
        tag: Option<u64>,
        batches: Vec<EventBatch>,
        result: Result<Vec<Fenced<stonetread_core::EventRange>>>,
    },
}

/// The scheduler only needs the commit status. The concrete value and its
/// sender travel together until the slot is settled.
struct Completion {
    status: std::result::Result<(), Failure>,
    deliver: Option<Box<dyn FnOnce() + Send>>,
}

impl Completion {
    fn with_reply<T: Send + 'static>(
        reply: Reply<T>,
        result: std::result::Result<T, Failure>,
    ) -> Self {
        let (status, answer) = match result {
            Ok(value) => (Ok(()), Ok(value)),
            Err(failure) => (Err(failure), Err(RunLost)),
        };
        Self {
            status,
            deliver: Some(Box::new(move || {
                let _ = reply.send(answer);
            })),
        }
    }
}

enum Failure {
    Lost,
    Failed(Error),
    Refused(Error),
    Recovery(Error),
}

impl Failure {
    fn shutdown() -> Self {
        Self::Failed(Error::store("the engine shut down"))
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if error.code() == ErrorCode::StoreFailed {
            Self::Failed(error)
        } else {
            Self::Refused(error)
        }
    }
}

/// A manual cycle's waiters: told when its cycle call and the jobs it started are done.
struct Waiters {
    open: usize,
    done: Vec<oneshot::Sender<()>>,
}

/// The writer's side: owns the slots; runs on its own task.
pub(crate) struct RunWriter {
    jobs: Jobs,
    lease: Arc<Lease>,
    flush_interval: Duration,
    slots: HashMap<Key, Slot>,
    /// The slots in the order they were opened, so a cycle's batches keep one order.
    order: Vec<Key>,
    next_token: u64,
    done_tx: mpsc::UnboundedSender<Done>,
    done_rx: mpsc::UnboundedReceiver<Done>,
    /// A cycle call is in flight; ticks meanwhile wait for it (cycles never overlap).
    cycling: bool,
    /// A tick that came while a cycle call was in flight: its elapsed time and waiters.
    owed: Option<(Duration, Vec<oneshot::Sender<()>>)>,
    waiters: HashMap<u64, Waiters>,
    next_tag: u64,
}

impl RunWriter {
    pub(crate) fn new(jobs: Jobs, lease: Arc<Lease>, flush_interval: Duration) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Self {
            jobs,
            lease,
            flush_interval,
            slots: HashMap::new(),
            order: Vec::new(),
            next_token: 0,
            done_tx,
            done_rx,
            cycling: false,
            owed: None,
            waiters: HashMap::new(),
            next_tag: 0,
        }
    }

    /// The writer's task. With `timed`, a write cycle runs every `flush_interval`; without, only
    /// when a `Cycle` command comes (manual ticks).
    pub(crate) async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>, timed: bool) {
        let mut interval = tokio::time::interval(self.flush_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_cycle = Instant::now();
        loop {
            tokio::select! {
                done = self.done_rx.recv() => {
                    // The writer holds a sender itself, so the channel never closes.
                    if let Some(done) = done {
                        self.on_done(done);
                    }
                }
                command = commands.recv() => match command {
                    Some(command) => self.handle(command),
                    None => break,
                },
                _ = interval.tick(), if timed => {
                    let now = Instant::now();
                    // A late cycle lets out at most four cycles' worth of text.
                    let elapsed = (now - last_cycle).min(self.flush_interval * MAX_CYCLES_A_TICK);
                    last_cycle = now;
                    self.request_cycle(elapsed, None);
                }
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Open(open) => {
                let SlotOpen {
                    key,
                    fence,
                    author,
                    signals,
                } = *open;
                self.order.retain(|other| other != &key);
                self.order.push(key.clone());
                self.slots.insert(
                    key,
                    Slot {
                        fence,
                        author,
                        throttle: OutputThrottle::new(OutputSpeed::Unlimited),
                        pending: VecDeque::new(),
                        writes: HashMap::new(),
                        rooms: Vec::new(),
                        signals,
                        refused: false,
                        busy: false,
                        dropped: 0,
                        merge: DeltaMerge::default(),
                    },
                );
            }
            Command::Emit(key, event) => self.emit(&key, event),
            Command::Speed(key, speed) => {
                if let Some(slot) = self.slots.get_mut(&key) {
                    slot.throttle.set_speed(speed);
                }
            }
            // The author changes in order with the events: what was emitted before keeps the
            // author it was emitted under.
            Command::Author(key, author) => self.enqueue(&key, Action::Author(author)),
            Command::Hurry(key) => self.hurry(&key),
            Command::HurryAll => {
                for key in self.order.clone() {
                    self.hurry(&key);
                }
            }
            Command::Write(key, write) => {
                // Dropping an unaccepted request closes its typed channel (RunLost).
                // After refusal, settle only the summary counters and the failure finish.
                if self.slots.get(&key).is_some_and(|slot| {
                    !slot.refused
                        || matches!(
                            write.0,
                            Write::Finish(..) | Write::SettleRefusedCompaction(..)
                        )
                }) {
                    self.enqueue(&key, Action::Write(write));
                }
            }
            Command::Room(key, reply) => match self.slots.get_mut(&key) {
                Some(slot) if slot.refused => {
                    let _ = reply.send(Err(RunLost));
                }
                Some(slot) if slot.unwritten() >= MAX_UNWRITTEN => slot.rooms.push(reply),
                Some(_) => {
                    let _ = reply.send(Ok(()));
                }
                None => {
                    let _ = reply.send(Err(RunLost));
                }
            },
            Command::Cycle(elapsed, done) => self.request_cycle(elapsed, done),
            Command::Close(key) => self.close(&key),
        }
    }

    /// An event of a run: on a full backlog dropped, counted and logged once (rule 6).
    fn emit(&mut self, key: &Key, event: RunEvent) {
        let Some(slot) = self.slots.get_mut(key).filter(|slot| !slot.refused) else {
            return;
        };
        if slot.unwritten() >= MAX_UNWRITTEN {
            if slot.dropped == 0 {
                tracing::warn!(run = %key.0.run_id, "the run's unwritten events are at their limit; progress events are dropped until the store catches up");
            }
            slot.dropped += 1;
            return;
        }
        slot.throttle.push(event);
    }

    fn hurry(&mut self, key: &Key) {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.throttle.hurry();
            let outs = slot.throttle.ready();
            self.release(key, outs);
            self.advance(key, None);
        }
    }

    /// Puts a barrier into the run's throttle with what waits for it, lets out what can go now,
    /// and starts the write when the run is free (rule 3).
    fn enqueue(&mut self, key: &Key, action: Action) {
        let Some(slot) = self.slots.get_mut(key) else {
            return;
        };
        self.next_token += 1;
        let token = self.next_token;
        slot.throttle.barrier(token);
        slot.writes.insert(token, action);
        let outs = slot.throttle.ready();
        self.release(key, outs);
        self.advance(key, None);
    }

    /// What came out of a run's throttle: events become pending drafts, an author takes effect,
    /// a write's barrier goes into `pending` (rule 3).
    fn release(&mut self, key: &Key, outs: Vec<Out>) {
        let Some(slot) = self.slots.get_mut(key) else {
            return;
        };
        for out in outs {
            match out {
                Out::Event(event) => {
                    for event in slot.merge.push(event).into_iter().flatten() {
                        slot.translate(&*self.jobs.translator, key, &event);
                    }
                }
                Out::Barrier(token) => {
                    // A barrier ends a merge: what was joined is written before the write, and
                    // under the author it was emitted under.
                    if let Some(event) = slot.merge.take() {
                        slot.translate(&*self.jobs.translator, key, &event);
                    }
                    match slot.writes.remove(&token) {
                        Some(Action::Author(author)) => slot.author = author,
                        Some(action @ Action::Write(..)) => {
                            slot.writes.insert(token, action);
                            slot.pending.push_back(Pending::Barrier(token));
                        }
                        None => {}
                    }
                }
            }
        }
    }

    /// When the run is free, starts the write whose barrier is first in `pending` (rule 3).
    /// Returns whether one started.
    fn advance(&mut self, key: &Key, tag: Option<u64>) -> bool {
        let Some(slot) = self.slots.get_mut(key) else {
            return false;
        };
        if slot.busy {
            return false;
        }
        loop {
            let Some(at) = slot
                .pending
                .iter()
                .position(|pending| matches!(pending, Pending::Barrier(_)))
            else {
                return false;
            };
            let Some(Pending::Barrier(token)) = slot.pending.get(at) else {
                return false;
            };
            let token = *token;
            let Some(Action::Write(write)) = slot.writes.remove(&token) else {
                slot.pending.remove(at);
                continue;
            };
            // A write whose input has events takes the drafts ahead of its barrier; the drafts
            // behind it wait for the next cycle or write (rule 3).
            let drafts = if write.0.carries_events() {
                let drafts = slot
                    .pending
                    .drain(..at)
                    .filter_map(|pending| match pending {
                        Pending::Draft(draft) => Some(draft),
                        Pending::Barrier(_) => None,
                    })
                    .collect();
                slot.pending.pop_front();
                drafts
            } else {
                slot.pending.remove(at);
                Vec::new()
            };
            let (write, span) = *write;
            if drafts.is_empty()
                && let Write::Flush(reply) = write
            {
                let _ = reply.send(Ok(()));
                continue;
            }
            slot.busy = true;
            let fence = slot.fence;
            let author = slot.author.clone();
            self.spawn_job(key.clone(), (fence, author), (write, span), drafts, tag);
            return true;
        }
    }

    fn spawn_job(
        &mut self,
        key: Key,
        (fence, author): (Fence, Author),
        (write, span): (Write, tracing::Span),
        drafts: Vec<EventDraft>,
        tag: Option<u64>,
    ) {
        self.open_tag(tag);
        let jobs = self.jobs.clone();
        let done = self.done_tx.clone();
        let finishing = matches!(write, Write::Finish(..));
        if finishing {
            self.lease.begin_finish(&key.0, key.1);
        }
        self.jobs.tracker.spawn(async move {
            let operation = Box::pin(write.execute(&jobs, &key.0, fence, &author, drafts));
            let completion = tracing::Instrument::instrument(operation, span).await;
            let _ = done.send(Done::Job {
                key,
                tag,
                finishing,
                completion,
            });
        });
    }

    fn open_tag(&mut self, tag: Option<u64>) {
        if let Some(tag) = tag
            && let Some(waiters) = self.waiters.get_mut(&tag)
        {
            waiters.open += 1;
        }
    }

    /// One of a manual cycle's writes is done; when none is left open, its waiters are told.
    fn close_tag(&mut self, tag: Option<u64>) {
        let Some(tag) = tag else { return };
        let finished = match self.waiters.get_mut(&tag) {
            Some(waiters) if waiters.open <= 1 => true,
            Some(waiters) => {
                waiters.open -= 1;
                false
            }
            None => false,
        };
        if finished && let Some(waiters) = self.waiters.remove(&tag) {
            for done in waiters.done {
                let _ = done.send(());
            }
        }
    }

    fn on_done(&mut self, done: Done) {
        match done {
            Done::Job {
                key,
                tag,
                finishing,
                completion,
            } => {
                let ok = completion.status.is_ok();
                match completion.status {
                    Ok(()) => {
                        if let Some(slot) = self.slots.get_mut(&key) {
                            slot.fence = slot.fence.next();
                        }
                    }
                    Err(Failure::Lost) => self.lose(&key),
                    Err(Failure::Failed(error)) => {
                        tracing::error!(%error, run = %key.0.run_id, "the store kept failing; the run stops here and its lease lapses");
                        self.lose(&key);
                    }
                    Err(Failure::Recovery(error)) => {
                        tracing::error!(%error, run = %key.0.run_id, "a write was made, but what it wrote could not be read again");
                        self.lose(&key);
                    }
                    Err(Failure::Refused(error)) => self.refuse(&key, error),
                }
                if let Some(deliver) = completion.deliver {
                    deliver();
                }
                if let Some(slot) = self.slots.get_mut(&key) {
                    slot.busy = false;
                }
                if finishing && ok {
                    self.close(&key);
                } else {
                    self.advance(&key, tag);
                }
                self.resolve_rooms();
                self.close_tag(tag);
            }
            Done::Cycle {
                tag,
                batches,
                result,
            } => self.finish_cycle(tag, batches, result),
        }
    }

    fn resolve_rooms(&mut self) {
        for slot in self.slots.values_mut() {
            if slot.unwritten() < MAX_UNWRITTEN {
                for room in slot.rooms.drain(..) {
                    let _ = room.send(Ok(()));
                }
            }
        }
    }

    /// The attempt is not this process's any more (rule 5).
    fn lose(&mut self, key: &Key) {
        if let Some(slot) = self.slots.get(key) {
            slot.signals
                .fire_lost(&key.0, key.1, "a write was fenced out");
        }
        self.lease.drop_run(&key.0, key.1);
        self.close(key);
    }

    /// A write of the run was refused (rule 4). The fence is still good (a refused write wrote
    /// nothing), so the slot stays for final accounting and the failure finish. A second
    /// refusal loses the run here, and its lease lapses.
    fn refuse(&mut self, key: &Key, error: Error) {
        let Some(slot) = self.slots.get_mut(key) else {
            return;
        };
        if slot.refused {
            tracing::error!(%error, run = %key.0.run_id, "the run's last finish was refused too; it stops here and its lease lapses");
            self.lose(key);
            return;
        }
        tracing::error!(%error, run = %key.0.run_id, "a write for the run was refused; the run ends failed");
        slot.refused = true;
        // Publish the reason before waking a queued step. Its supervisor can
        // still settle the model call on this fence after a refused write.
        slot.signals.fire_refused(error);
        slot.pending.clear();
        slot.merge = DeltaMerge::default();
        slot.throttle = OutputThrottle::new(OutputSpeed::Unlimited);
        // Dropped write senders wake their callers only after the refusal is visible.
        slot.writes.clear();
        for room in slot.rooms.drain(..) {
            let _ = room.send(Err(RunLost));
        }
    }

    fn close(&mut self, key: &Key) {
        self.order.retain(|other| other != key);
        if let Some(slot) = self.slots.remove(key) {
            if slot.dropped > 0 {
                tracing::warn!(run = %key.0.run_id, dropped = slot.dropped, "progress events were dropped on a full backlog");
            }
            for room in slot.rooms {
                let _ = room.send(Err(RunLost));
            }
        }
    }
}
