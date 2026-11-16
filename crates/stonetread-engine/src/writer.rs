//! `RunWriter`: every write for the runs this process owns (overview.md "`RunWriter`"; storage.md
//! "쓰기 확인": "한 pod에서 run을 위한 쓰기는 모두 `RunWriter` 하나를 차례로 지난다"), and `RunPort`,
//! a run's handle on it.
//!
//! The writer task owns the slots, one per run **and attempt** this engine holds (review E1).
//! It never waits for a store call (review E5): each structural write, and the retries of one
//! run's batch after a failed cycle, is a spawned *write job* that makes its one fenced call with
//! its retries and sends the outcome back; the write cycle's one `flush_events` call is spawned as
//! well, and cycles never overlap. A run with a call in flight is *busy*: the cycle leaves it out,
//! its throttle still ticks into its `pending`, its later writes wait in its own `writes`, and its
//! next write starts as soon as the call comes back. So the only order the writer keeps is per
//! run (the phase 3 brief's 2.5, rules 1 to 9).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use stonetread_core::{
    Author, Error, ErrorCode, EventBatch, EventDraft, EventTranslator, Fence, Fenced, MessageQuery,
    ModelCallFinish, ModelCallPurpose, ModelCallStart, NewCompaction, OutputSpeed, PostQuestion,
    PostedQuestion, Prepared, QuestionQuery, Result, RunEvent, RunFinish, RunFinished,
    RunPreparation, RunQuery, RunRef, RunScope, RunStatus, StepInput, StepStart, StepWrite,
    StepWritten, Store, ToolCallQuery, ToolCallStart, ToolCallStarted, ToolCallStatus,
    ToolCallUpdate,
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::body::{RunLost, RunSignals};
use crate::clock::Freeze;
use crate::lease::{Health, Lease};
use crate::limits;
use crate::plans;
use crate::settings::{MAX_CYCLES_A_TICK, MAX_UNWRITTEN, WRITE_JOBS, WRITE_RETRY_WAITS};
use crate::throttle::{Out, OutputThrottle};

/// A run and the attempt this engine holds it in.
pub(crate) type Key = (RunRef, u32);

/// A structural write: one store call that waits for its barrier.
// One per write in flight, and boxed on its way to the writer: its size does not matter.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Write {
    /// Everything emitted so far, written now (`drained`).
    Flush,
    Prepare(RunPreparation),
    BeginStep(StepStart),
    Step(StepWrite),
    StartToolCalls(Vec<ToolCallStart>),
    UpdateToolCalls(Vec<ToolCallUpdate>, Vec<RunEvent>),
    PostQuestion(PostQuestion, Vec<RunEvent>),
    SaveCompaction(NewCompaction),
    StartModelCall(ModelCallStart),
    FinishModelCall(ModelCallFinish),
    /// `finish_run`, with the terminal event of the run's status.
    Finish(RunFinish),
}

impl Write {
    /// Whether its store input carries events: it takes the drafts ahead of its barrier.
    fn carries_events(&self) -> bool {
        matches!(
            self,
            Self::Flush
                | Self::Step(_)
                | Self::UpdateToolCalls(..)
                | Self::PostQuestion(..)
                | Self::Finish(_)
        )
    }
}

/// What a structural write returned.
pub(crate) enum Written {
    Nothing,
    Prepared(Prepared),
    Step(StepInput),
    StepWritten(StepWritten),
    Started(Vec<ToolCallStarted>),
    Updated(Vec<bool>),
    Posted(PostedQuestion),
    ModelCall(u64),
    Finished(Box<RunFinished>),
}

type Reply<T> = oneshot::Sender<std::result::Result<T, RunLost>>;

/// What a `RunPort` or the lifecycle asks of the writer.
pub(crate) enum Command {
    Open(Box<SlotOpen>),
    Emit(Key, RunEvent),
    Speed(Key, OutputSpeed),
    Author(Key, Author),
    Hurry(Key),
    /// The shutdown deadline: every held run lets its text out.
    HurryAll,
    Write(Key, Box<Write>, Reply<Written>),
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
    Write(Box<Write>, Reply<Written>),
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
    /// A write was refused (rule 4): only the lifecycle's finish is made from now on.
    refused: bool,
    /// A store call of this run is in flight (its batch, or a write job).
    busy: bool,
    /// Events `emit` dropped on a full backlog (rule 6).
    dropped: u64,
}

impl Slot {
    fn unwritten(&self) -> usize {
        self.throttle.backlog() + self.pending.len()
    }

    fn has_drafts(&self) -> bool {
        self.pending
            .iter()
            .any(|pending| matches!(pending, Pending::Draft(_)))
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

/// What jobs and the cycle call need, shared with the writer task and the shutdown.
#[derive(Clone)]
pub(crate) struct Jobs {
    store: Arc<dyn Store>,
    translator: Arc<dyn EventTranslator>,
    health: Arc<Health>,
    freeze: Freeze,
    permits: Arc<Semaphore>,
    /// Shutdown's last step: every job and cycle call still running stops.
    stop: CancellationToken,
    tracker: TaskTracker,
}

impl Jobs {
    pub(crate) fn new(
        store: Arc<dyn Store>,
        translator: Arc<dyn EventTranslator>,
        health: Arc<Health>,
        freeze: Freeze,
    ) -> Self {
        Self {
            store,
            translator,
            health,
            freeze,
            permits: Arc::new(Semaphore::new(WRITE_JOBS)),
            stop: CancellationToken::new(),
            tracker: TaskTracker::new(),
        }
    }

    /// Waits for the jobs and cycle calls in flight (shutdown), until `deadline`.
    pub(crate) async fn wait(&self, deadline: tokio::time::Instant) -> bool {
        self.tracker.close();
        let done = tokio::time::timeout_at(deadline, self.tracker.wait())
            .await
            .is_ok();
        self.tracker.reopen();
        done
    }

    /// Stops every job and cycle call still running (shutdown, after the margin).
    pub(crate) fn abort(&self) {
        self.stop.cancel();
    }

    /// One try of a store call: a permit of the pool (rule 1 of E5), the freeze, the health.
    async fn try_once<T>(&self, call: BoxFuture<'static, Result<T>>, pooled: bool) -> Result<T> {
        let _permit = if pooled {
            // The pool is never closed, so this only waits.
            self.permits.clone().acquire_owned().await.ok()
        } else {
            None
        };
        self.freeze.pass().await;
        self.health.record(call.await)
    }

    /// A store call made again while it fails with `STORE_FAILED`, at most three times more,
    /// waiting 50, 200 and 800 ms in between without a permit (rule 4). With `failed_once`, the
    /// first try has been made already (a failed cycle call).
    async fn with_retries<T>(
        &self,
        failed_once: bool,
        mut call: impl FnMut() -> BoxFuture<'static, Result<T>>,
    ) -> Result<T> {
        let mut waits = WRITE_RETRY_WAITS.iter();
        if failed_once && let Some(wait) = waits.next() {
            tokio::time::sleep(*wait).await;
        }
        loop {
            match self.try_once(call(), true).await {
                Err(error) if error.code() == ErrorCode::StoreFailed => match waits.next() {
                    Some(wait) => {
                        tracing::warn!(%error, ?wait, "a write failed; making it again");
                        tokio::time::sleep(*wait).await;
                    }
                    None => return Err(error),
                },
                other => return other,
            }
        }
    }
}

/// What a job or the cycle call sends back to the writer task.
enum Done {
    Job {
        key: Key,
        tag: Option<u64>,
        finishing: bool,
        outcome: Outcome,
        reply: Option<Reply<Written>>,
    },
    Cycle {
        tag: Option<u64>,
        batches: Vec<(Key, Fence)>,
        result: Result<Vec<Fenced<stonetread_core::EventRange>>>,
        drafts: Vec<Vec<EventDraft>>,
    },
}

/// What one fenced write came back with.
enum Outcome {
    Written(Written),
    Lost,
    /// `STORE_FAILED` after the retries, or what was written could not be read again.
    Failed(Error),
    /// Refused with another code (rule 4).
    Refused(Error),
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
            // author it was emitted under (brief 2.11).
            Command::Author(key, author) => self.enqueue(&key, Action::Author(author)),
            Command::Hurry(key) => self.hurry(&key),
            Command::HurryAll => {
                for key in self.order.clone() {
                    self.hurry(&key);
                }
            }
            Command::Write(key, write, reply) => {
                match self.slots.get(&key).map(|slot| slot.refused) {
                    // After a refusal only the lifecycle's finish goes through (rule 4).
                    Some(false) => self.enqueue(&key, Action::Write(write, reply)),
                    Some(true) if matches!(*write, Write::Finish(_)) => {
                        self.enqueue(&key, Action::Write(write, reply));
                    }
                    // An attempt this engine does not hold (rule 5).
                    Some(true) | None => {
                        let _ = reply.send(Err(RunLost));
                    }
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
            if let Action::Write(_, reply) = action {
                let _ = reply.send(Err(RunLost));
            }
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
                    let scope = RunScope {
                        thread_id: &key.0.thread_id,
                        run_id: &key.0.run_id,
                        author: &slot.author,
                    };
                    for draft in self.jobs.translator.run_event(&scope, &event) {
                        slot.pending.push_back(Pending::Draft(draft));
                    }
                }
                Out::Barrier(token) => match slot.writes.remove(&token) {
                    Some(Action::Author(author)) => slot.author = author,
                    Some(action @ Action::Write(..)) => {
                        slot.writes.insert(token, action);
                        slot.pending.push_back(Pending::Barrier(token));
                    }
                    None => {}
                },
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
            let Some(Action::Write(write, reply)) = slot.writes.remove(&token) else {
                slot.pending.remove(at);
                continue;
            };
            // A write whose input has events takes the drafts ahead of its barrier; the drafts
            // behind it wait for the next cycle or write (rule 3).
            let drafts = if write.carries_events() {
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
            if matches!(*write, Write::Flush) && drafts.is_empty() {
                let _ = reply.send(Ok(Written::Nothing));
                continue;
            }
            slot.busy = true;
            let fence = slot.fence;
            let author = slot.author.clone();
            let signals = slot.signals.clone();
            self.spawn_job(
                key.clone(),
                (fence, author, signals),
                *write,
                drafts,
                reply,
                tag,
            );
            return true;
        }
    }

    fn spawn_job(
        &mut self,
        key: Key,
        (fence, author, signals): (Fence, Author, RunSignals),
        write: Write,
        drafts: Vec<EventDraft>,
        reply: Reply<Written>,
        tag: Option<u64>,
    ) {
        if let Some(tag) = tag
            && let Some(waiters) = self.waiters.get_mut(&tag)
        {
            waiters.open += 1;
        }
        let jobs = self.jobs.clone();
        let done = self.done_tx.clone();
        let finishing = matches!(write, Write::Finish(_));
        self.jobs.tracker.spawn(async move {
            let outcome = tokio::select! {
                outcome = make(&jobs, &key, (fence, &author, &signals), write, drafts) => outcome,
                () = jobs.stop.cancelled() => Outcome::Failed(Error::store("the engine shut down")),
            };
            let _ = done.send(Done::Job {
                key,
                tag,
                finishing,
                outcome,
                reply: Some(reply),
            });
        });
    }

    /// A tick: one write cycle now, or as soon as the one in flight is back (rule 2).
    fn request_cycle(&mut self, elapsed: Duration, done: Option<oneshot::Sender<()>>) {
        if self.cycling {
            let owed = self.owed.get_or_insert((Duration::ZERO, Vec::new()));
            owed.0 += elapsed;
            owed.1.extend(done);
            return;
        }
        self.cycle(elapsed, done.into_iter().collect());
    }

    fn cycle(&mut self, elapsed: Duration, done: Vec<oneshot::Sender<()>>) {
        let tag = if done.is_empty() {
            None
        } else {
            self.next_tag += 1;
            self.waiters
                .insert(self.next_tag, Waiters { open: 1, done });
            Some(self.next_tag)
        };
        for key in self.order.clone() {
            if let Some(slot) = self.slots.get_mut(&key) {
                let outs = slot.throttle.tick(elapsed);
                self.release(&key, outs);
            }
        }
        let mut batches = Vec::new();
        let mut drafts = Vec::new();
        for key in self.order.clone() {
            if self.advance(&key, tag) {
                continue;
            }
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            if slot.busy || slot.refused || !slot.has_drafts() {
                continue;
            }
            let events = slot.take_drafts_ahead();
            if events.is_empty() {
                continue;
            }
            slot.busy = true;
            batches.push((key.clone(), slot.fence));
            drafts.push(events);
        }
        self.resolve_rooms();
        if batches.is_empty() {
            // A cycle with no batch makes no store call (core W6).
            self.close_tag(tag);
            return;
        }
        if let Some(tag) = tag
            && let Some(waiters) = self.waiters.get_mut(&tag)
        {
            waiters.open += 1;
        }
        self.cycling = true;
        let jobs = self.jobs.clone();
        let done_tx = self.done_tx.clone();
        let call: Vec<EventBatch> = batches
            .iter()
            .zip(&drafts)
            .map(|((key, fence), events)| EventBatch {
                run: key.0.clone(),
                fence: *fence,
                events: events.clone(),
            })
            .collect();
        self.jobs.tracker.spawn(async move {
            let store = jobs.store.clone();
            let result = tokio::select! {
                result = jobs.try_once(Box::pin(async move { store.flush_events(call).await }), false) => result,
                () = jobs.stop.cancelled() => Err(Error::store("the engine shut down")),
            };
            let _ = done_tx.send(Done::Cycle {
                tag,
                batches,
                result,
                drafts,
            });
        });
        self.close_tag(tag);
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
                outcome,
                reply,
            } => {
                let result = match outcome {
                    Outcome::Written(written) => {
                        if let Some(slot) = self.slots.get_mut(&key) {
                            slot.fence = slot.fence.next();
                        }
                        Ok(written)
                    }
                    Outcome::Lost => {
                        self.lose(&key);
                        Err(RunLost)
                    }
                    Outcome::Failed(error) => {
                        tracing::error!(%error, run = %key.0.run_id, "the store kept failing; the run stops here and its lease lapses");
                        self.lose(&key);
                        Err(RunLost)
                    }
                    Outcome::Refused(error) => {
                        self.refuse(&key, error);
                        Err(RunLost)
                    }
                };
                let ok = result.is_ok();
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
                if let Some(slot) = self.slots.get_mut(&key) {
                    slot.busy = false;
                }
                if finishing && ok {
                    // No write follows a finish.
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
                drafts,
            } => {
                self.cycling = false;
                match result {
                    Ok(results) if results.len() == batches.len() => {
                        for ((key, _), result) in batches.iter().zip(results) {
                            self.settle_batch(key, &result, tag);
                        }
                    }
                    Ok(_) => {
                        tracing::error!("flush_events gave a result per batch that does not match");
                        for (key, _) in &batches {
                            self.lose(key);
                        }
                    }
                    Err(error) => {
                        // storage.md "쓰기 주기": "오류가 나면 트랜잭션 전체를 되돌리고 thread별로
                        // 다시 쓴다": each batch is its own run's job, side by side; the failed
                        // call counts as each one's first try when it failed with STORE_FAILED.
                        tracing::warn!(%error, "a write cycle failed; writing again run by run");
                        let failed_once = error.code() == ErrorCode::StoreFailed;
                        for ((key, fence), events) in batches.into_iter().zip(drafts) {
                            self.retry_batch(key, fence, events, failed_once, tag);
                        }
                    }
                }
                self.resolve_rooms();
                self.close_tag(tag);
                if let Some((elapsed, done)) = self.owed.take() {
                    self.cycle(elapsed, done);
                }
            }
        }
    }

    fn settle_batch<T>(&mut self, key: &Key, result: &Fenced<T>, tag: Option<u64>) {
        match result {
            Fenced::Applied(_) | Fenced::AlreadyApplied => {
                if let Some(slot) = self.slots.get_mut(key) {
                    slot.fence = slot.fence.next();
                    slot.busy = false;
                }
                self.advance(key, tag);
            }
            Fenced::Lost | Fenced::OutOfStep => self.lose(key),
        }
    }

    fn retry_batch(
        &mut self,
        key: Key,
        fence: Fence,
        events: Vec<EventDraft>,
        failed_once: bool,
        tag: Option<u64>,
    ) {
        if let Some(tag) = tag
            && let Some(waiters) = self.waiters.get_mut(&tag)
        {
            waiters.open += 1;
        }
        let jobs = self.jobs.clone();
        let done = self.done_tx.clone();
        self.jobs.tracker.spawn(async move {
            let batch = EventBatch {
                run: key.0.clone(),
                fence,
                events,
            };
            let store = jobs.store.clone();
            let call = jobs.with_retries(failed_once, || {
                let store = store.clone();
                let batch = batch.clone();
                Box::pin(async move { store.flush_events(vec![batch]).await })
            });
            let result = tokio::select! {
                result = call => result,
                () = jobs.stop.cancelled() => Err(Error::store("the engine shut down")),
            };
            let outcome = match result.map(|mut results| results.pop()) {
                Ok(Some(Fenced::Applied(_) | Fenced::AlreadyApplied)) => {
                    Outcome::Written(Written::Nothing)
                }
                Ok(Some(Fenced::Lost | Fenced::OutOfStep) | None) => Outcome::Lost,
                Err(error) if error.code() == ErrorCode::StoreFailed => Outcome::Failed(error),
                // The refusal is per batch: only this run is refused (rule 4).
                Err(error) => Outcome::Refused(error),
            };
            let _ = done.send(Done::Job {
                key,
                tag,
                finishing: false,
                outcome,
                reply: None,
            });
        });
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
    /// nothing), so the slot stays for the lifecycle's finish; a second refusal (of that finish)
    /// loses the run here, and its lease lapses.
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
        slot.pending.clear();
        slot.throttle = OutputThrottle::new(OutputSpeed::Unlimited);
        for action in slot.writes.drain().map(|(_, action)| action) {
            if let Action::Write(_, reply) = action {
                let _ = reply.send(Err(RunLost));
            }
        }
        for room in slot.rooms.drain(..) {
            let _ = room.send(Err(RunLost));
        }
        slot.signals.fire_refused(error);
    }

    fn close(&mut self, key: &Key) {
        self.order.retain(|other| other != key);
        if let Some(slot) = self.slots.remove(key) {
            if slot.dropped > 0 {
                tracing::warn!(run = %key.0.run_id, dropped = slot.dropped, "progress events were dropped on a full backlog");
            }
            for action in slot.writes.into_values() {
                if let Action::Write(_, reply) = action {
                    let _ = reply.send(Err(RunLost));
                }
            }
            for room in slot.rooms {
                let _ = room.send(Err(RunLost));
            }
        }
    }
}

/// An `Interrupted` finish written after a stop: `Cancelled`, its questions not created, the
/// calls they were for `cancelled` (the phase 3 brief's 3.7 "finish").
fn cancel_interrupted(finish: &mut RunFinish) {
    finish.status = RunStatus::Cancelled;
    finish.error = None;
    finish.summary = None;
    let mut calls = Vec::new();
    for question in finish.questions.drain(..) {
        if let Some(call) = question.tool_call_id
            && !calls.contains(&call)
        {
            calls.push(call);
        }
    }
    for call in calls {
        finish.tool_call_updates.push(ToolCallUpdate {
            tool_call_id: call,
            expect: vec![ToolCallStatus::Pending, ToolCallStatus::Unknown],
            status: ToolCallStatus::Cancelled,
            account: None,
            error: None,
            result: None,
            allowed_by: None,
        });
    }
}

/// One write job: the fenced call with its retries, and what to read again after
/// `AlreadyApplied` (rule 4).
async fn make(
    jobs: &Jobs,
    key: &Key,
    (fence, author, signals): (Fence, &Author, &RunSignals),
    write: Write,
    drafts: Vec<EventDraft>,
) -> Outcome {
    let run = &key.0;
    let made = match call(jobs, run, (fence, author, signals), write, drafts).await {
        Ok(made) => made,
        Err(error) if error.code() == ErrorCode::StoreFailed => return Outcome::Failed(error),
        Err(error) => return Outcome::Refused(error),
    };
    match made {
        Made::Applied(written) => Outcome::Written(written),
        // core W2: the first try committed and its reply was lost.
        Made::AlreadyApplied(again) => match read_again(&*jobs.store, run, fence, again).await {
            Ok(written) => Outcome::Written(written),
            Err(error) => {
                tracing::error!(%error, run = %run.run_id, "a write was made, but what it wrote could not be read again");
                Outcome::Failed(error)
            }
        },
        Made::Lost => Outcome::Lost,
    }
}

/// `finish_run`, with the terminal event of the status it is written with.
async fn finish_run(
    jobs: &Jobs,
    run: &RunRef,
    (fence, author, signals): (Fence, &Author, &RunSignals),
    finish: RunFinish,
) -> Result<Made> {
    let input = (
        finish,
        jobs.translator.clone(),
        author.clone(),
        signals.clone(),
    );
    let fenced = fenced(
        jobs,
        run,
        fence,
        input,
        |store, run, fence, (mut finish, translator, author, signals)| {
            Box::pin(async move {
                // Looked at as the finish is written, after any wait for the pool or a freeze:
                // a stop that came while the finish waited makes an `Interrupted` finish
                // `Cancelled` (review E2, 7A.64).
                if finish.status == RunStatus::Interrupted && signals.is_cancelled() {
                    cancel_interrupted(&mut finish);
                }
                let plan = plans::terminal(
                    translator,
                    run.thread_id.clone(),
                    run.run_id.clone(),
                    author,
                    finish.status,
                    finish.error.clone(),
                );
                store.finish_run(&run, fence, finish, &*plan).await
            })
        },
    )
    .await?;
    Ok(made(
        fenced.map(|finished| Written::Finished(Box::new(finished))),
        Again::Finished,
    ))
}

/// The store call of a structural write, made again while it fails with `STORE_FAILED`.
async fn call(
    jobs: &Jobs,
    run: &RunRef,
    (fence, author, signals): (Fence, &Author, &RunSignals),
    write: Write,
    mut events: Vec<EventDraft>,
) -> Result<Made> {
    let translate = |given: &[RunEvent]| translate_all(&*jobs.translator, run, author, given);
    Ok(match write {
        Write::Flush => {
            let batch = EventBatch {
                run: run.clone(),
                fence,
                events,
            };
            made(
                fenced(jobs, run, fence, batch, |store, _, _, batch| {
                    Box::pin(async move {
                        let mut results = store.flush_events(vec![batch]).await?;
                        Ok(results.pop().unwrap_or(Fenced::OutOfStep))
                    })
                })
                .await?
                .map(|_| Written::Nothing),
                Again::Nothing,
            )
        }
        Write::Step(mut step) => {
            events.append(&mut step.events);
            step.events = events;
            let ids = step.messages.iter().map(|m| m.id.clone()).collect();
            made(
                fenced(jobs, run, fence, step, |store, run, fence, step| {
                    Box::pin(async move { store.write_step(&run, fence, step).await })
                })
                .await?
                .map(Written::StepWritten),
                Again::StepWritten(ids),
            )
        }
        Write::UpdateToolCalls(updates, given) => {
            events.extend(translate(&given));
            let wanted = updates
                .iter()
                .map(|u| (u.tool_call_id.clone(), u.status))
                .collect();
            made(
                fenced(
                    jobs,
                    run,
                    fence,
                    (updates, events),
                    |store, run, fence, (updates, events)| {
                        Box::pin(async move {
                            store.update_tool_calls(&run, fence, updates, events).await
                        })
                    },
                )
                .await?
                .map(Written::Updated),
                Again::Updated(wanted),
            )
        }
        Write::PostQuestion(mut post, given) => {
            events.append(&mut post.events);
            events.extend(translate(&given));
            post.events = events;
            let id = post.question.question_id.clone();
            made(
                fenced(jobs, run, fence, post, |store, run, fence, post| {
                    Box::pin(async move { store.post_question(&run, fence, post).await })
                })
                .await?
                .map(Written::Posted),
                Again::Done(Written::Posted(PostedQuestion { id })),
            )
        }
        Write::Finish(mut finish) => {
            events.append(&mut finish.events);
            finish.events = events;
            return finish_run(jobs, run, (fence, author, signals), finish).await;
        }
        plain => return call_plain(jobs, run, fence, plain).await,
    })
}

/// The writes whose input has no events.
async fn call_plain(jobs: &Jobs, run: &RunRef, fence: Fence, write: Write) -> Result<Made> {
    Ok(match write {
        Write::Prepare(preparation) => {
            let hidden = preparation
                .hidden_messages
                .iter()
                .map(|m| m.id.clone())
                .collect();
            made(
                fenced(jobs, run, fence, preparation, |store, run, fence, preparation| {
                    Box::pin(async move { store.prepare_run(&run, fence, preparation).await })
                })
                .await?
                .map(Written::Prepared),
                Again::Prepared(hidden),
            )
        }
        Write::BeginStep(step) => {
            let number = step.model_call.step;
            made(
                fenced(jobs, run, fence, step, |store, run, fence, step| {
                    Box::pin(async move { store.begin_step(&run, fence, step).await })
                })
                .await?
                .map(Written::Step),
                Again::Step(number),
            )
        }
        Write::StartToolCalls(calls) => {
            let ids = calls.iter().map(|call| call.tool_call_id.clone()).collect();
            made(
                fenced(jobs, run, fence, calls, |store, run, fence, calls| {
                    Box::pin(async move { store.start_tool_calls(&run, fence, calls).await })
                })
                .await?
                .map(Written::Started),
                Again::Started(ids),
            )
        }
        Write::SaveCompaction(compaction) => made(
            fenced(jobs, run, fence, compaction, |store, run, fence, compaction| {
                Box::pin(async move { store.save_compaction(&run, fence, compaction).await })
            })
            .await?
            .map(|()| Written::Nothing),
            Again::Nothing,
        ),
        Write::StartModelCall(start) => {
            let wanted = (start.purpose, start.step);
            made(
                fenced(jobs, run, fence, start, |store, run, fence, start| {
                    Box::pin(async move { store.start_model_call(&run, fence, start).await })
                })
                .await?
                .map(Written::ModelCall),
                Again::ModelCall(wanted),
            )
        }
        Write::FinishModelCall(finish) => made(
            fenced(jobs, run, fence, finish, |store, run, fence, finish| {
                Box::pin(async move { store.finish_model_call(&run, fence, finish).await })
            })
            .await?
            .map(|()| Written::Nothing),
            Again::Nothing,
        ),
        Write::Flush
        | Write::Step(_)
        | Write::UpdateToolCalls(..)
        | Write::PostQuestion(..)
        // Cannot happen: `call` matches these five before it passes the rest here.
        | Write::Finish(_) => unreachable!("a write with events is made by `call`"),
    })
}

/// A fenced store method with owned arguments, so each try can be a fresh call.
type FencedCall<I, T> =
    fn(Arc<dyn Store>, RunRef, Fence, I) -> BoxFuture<'static, Result<Fenced<T>>>;

/// One fenced method, called with clones of the same input and fence on every try.
async fn fenced<I: Clone, T>(
    jobs: &Jobs,
    run: &RunRef,
    fence: Fence,
    input: I,
    call: FencedCall<I, T>,
) -> Result<Fenced<T>> {
    jobs.with_retries(false, || {
        call(jobs.store.clone(), run.clone(), fence, input.clone())
    })
    .await
}

/// After `AlreadyApplied`, what each fenced method's doc in core says to read again. These
/// over-approximate (7A.75): `Started` for a call that is `running` now, `true` for a call in the
/// wanted status, even when that was so before the write.
async fn read_again(
    store: &dyn Store,
    run: &RunRef,
    fence: Fence,
    again: Again,
) -> Result<Written> {
    match again {
        Again::Nothing => Ok(Written::Nothing),
        Again::Done(written) => Ok(written),
        Again::Prepared(hidden) => read_prepared(store, run, hidden).await,
        Again::Step(step) => {
            let record = read_run(store, run).await?;
            let id = open_model_call(store, run, fence, ModelCallPurpose::Step, step).await?;
            // Core's doc names the boundary and the row only; what this step merged and read is
            // not read again.
            Ok(Written::Step(StepInput {
                input_through_seq: record.input_through_seq,
                answers_read: Vec::new(),
                merged: Vec::new(),
                model_call_id: id,
            }))
        }
        Again::StepWritten(ids) => {
            let stored = run_messages(store, run).await?;
            let message_seqs = ids
                .iter()
                .filter_map(|id| stored.iter().find(|m| &m.id == id).map(|m| m.seq))
                .collect();
            Ok(Written::StepWritten(StepWritten {
                message_seqs,
                events: None,
            }))
        }
        Again::Started(ids) => {
            let calls = read_calls(store, run, ids.clone()).await?;
            Ok(Written::Started(
                ids.iter()
                    .map(
                        |id| match calls.iter().find(|call| &call.tool_call_id == id) {
                            Some(call) if call.status == ToolCallStatus::Running => {
                                ToolCallStarted::Started
                            }
                            Some(call) => ToolCallStarted::WrongStatus(call.status),
                            None => ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled),
                        },
                    )
                    .collect(),
            ))
        }
        Again::Updated(wanted) => {
            let ids = wanted.iter().map(|(id, _)| id.clone()).collect();
            let calls = read_calls(store, run, ids).await?;
            Ok(Written::Updated(
                wanted
                    .iter()
                    .map(|(id, status)| {
                        calls
                            .iter()
                            .any(|call| &call.tool_call_id == id && call.status == *status)
                    })
                    .collect(),
            ))
        }
        Again::ModelCall((purpose, step)) => Ok(Written::ModelCall(
            open_model_call(store, run, fence, purpose, step).await?,
        )),
        Again::Finished => read_finished(store, run).await,
    }
}

async fn run_messages(
    store: &dyn Store,
    run: &RunRef,
) -> Result<Vec<stonetread_core::StoredMessage>> {
    store
        .messages(&MessageQuery {
            run: Some(run.run_id.clone()),
            ..MessageQuery::new(&run.thread_id)
        })
        .await
}

async fn read_calls(
    store: &dyn Store,
    run: &RunRef,
    ids: Vec<stonetread_core::ToolCallId>,
) -> Result<Vec<stonetread_core::ToolCallRecord>> {
    store
        .tool_calls(&ToolCallQuery {
            ids: Some(ids),
            ..ToolCallQuery::new(&run.thread_id)
        })
        .await
}

/// The row of this attempt, purpose and step that is not finished: the one just started.
async fn open_model_call(
    store: &dyn Store,
    run: &RunRef,
    fence: Fence,
    purpose: ModelCallPurpose,
    step: u32,
) -> Result<u64> {
    store
        .model_calls(run)
        .await?
        .into_iter()
        .rev()
        .find(|call| {
            call.attempt == fence.attempt
                && call.step == step
                && call.purpose == purpose
                && call.finished_at.is_none()
        })
        .map(|call| call.id)
        .ok_or_else(|| Error::store("the model call row just written is not there"))
}

/// core P1 after `AlreadyApplied`: the boundary from the run, the hidden messages and the
/// answers read as they are stored.
async fn read_prepared(
    store: &dyn Store,
    run: &RunRef,
    hidden: Vec<stonetread_core::MessageId>,
) -> Result<Written> {
    let record = read_run(store, run).await?;
    let stored = run_messages(store, run).await?;
    let answers_read = store
        .questions(&QuestionQuery {
            agent: Some(record.agent.clone()),
            ..QuestionQuery::new(&run.thread_id)
        })
        .await?
        .into_iter()
        .filter(|question| question.read_by.as_ref() == Some(&run.run_id))
        .map(|question| question.question_id)
        .collect();
    Ok(Written::Prepared(Prepared {
        input_through_seq: record.input_through_seq,
        hidden_stored: hidden
            .into_iter()
            .filter(|id| stored.iter().any(|message| &message.id == id))
            .collect(),
        answers_read,
    }))
}

/// core W2 for a lost finish reply: the run row, and the agent's queued runs (F3).
async fn read_finished(store: &dyn Store, run: &RunRef) -> Result<Written> {
    let record = read_run(store, run).await?;
    let queued = store
        .runs(&RunQuery {
            agent: Some(record.agent.clone()),
            statuses: vec![RunStatus::Queued],
            ..RunQuery::new(&run.thread_id)
        })
        .await?;
    let events = stonetread_core::EventRange {
        first_seq: record.first_event_seq.unwrap_or_default(),
        last_seq: record.last_event_seq.unwrap_or_default(),
    };
    Ok(Written::Finished(Box::new(RunFinished {
        run: record,
        events,
        queued,
    })))
}

/// What a fenced call came back with, before the slot is settled.
enum Made {
    Applied(Written),
    AlreadyApplied(Again),
    Lost,
}

/// What to read again after `AlreadyApplied`.
enum Again {
    Nothing,
    Done(Written),
    Prepared(Vec<stonetread_core::MessageId>),
    Step(u32),
    StepWritten(Vec<stonetread_core::MessageId>),
    Started(Vec<stonetread_core::ToolCallId>),
    Updated(Vec<(stonetread_core::ToolCallId, ToolCallStatus)>),
    ModelCall((ModelCallPurpose, u32)),
    Finished,
}

/// A fenced write's result, with what to read again if its reply was lost.
fn made(fenced: Fenced<Written>, again: Again) -> Made {
    match fenced {
        Fenced::Applied(written) => Made::Applied(written),
        Fenced::AlreadyApplied => Made::AlreadyApplied(again),
        Fenced::Lost | Fenced::OutOfStep => Made::Lost,
    }
}

fn translate_all(
    translator: &dyn EventTranslator,
    run: &RunRef,
    author: &Author,
    events: &[RunEvent],
) -> Vec<EventDraft> {
    let scope = RunScope {
        thread_id: &run.thread_id,
        run_id: &run.run_id,
        author,
    };
    events
        .iter()
        .flat_map(|event| translator.run_event(&scope, event))
        .collect()
}

async fn read_run(store: &dyn Store, run: &RunRef) -> Result<stonetread_core::RunRecord> {
    store
        .run(run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.thread_id, &run.run_id))
}

/// One run's handle on the engine's `RunWriter`, for one attempt. Cheap to clone: tools of the
/// run share it.
///
/// A write handed to it is made whether or not the caller still waits for it: dropping the
/// future does not cancel it (rule 8, review E14), so a body never puts a port call under a
/// `select!` branch that can drop it, except when the run is lost. A port of an attempt this
/// engine no longer holds gets `RunLost` (rule 5). After a lost reply a write answers from what
/// the store reads back, which over-approximates for `start_tool_calls` and `update_tool_calls`
/// (7A.75).
#[derive(Clone)]
pub struct RunPort {
    key: Key,
    commands: mpsc::UnboundedSender<Command>,
}

impl std::fmt::Debug for RunPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunPort")
            .field("run", &self.key.0)
            .field("attempt", &self.key.1)
            .finish_non_exhaustive()
    }
}

impl RunPort {
    pub(crate) fn new(key: Key, commands: mpsc::UnboundedSender<Command>) -> Self {
        Self { key, commands }
    }

    /// The run.
    #[must_use]
    pub fn run_ref(&self) -> &RunRef {
        &self.key.0
    }

    /// The attempt this port writes for.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.key.1
    }

    /// The speed text and reasoning go out at (runtime.md "속도"), for what is emitted after
    /// this call. The body sets it once it knows the agent and the model; unlimited until then.
    pub fn set_output_speed(&self, speed: OutputSpeed) {
        let _ = self.commands.send(Command::Speed(self.key.clone(), speed));
    }

    /// The run's agent as its messages are signed (key and display name), for the
    /// translator's `RunScope`. Until it is set: the snapshot's, or the agent key named with
    /// the key.
    pub fn set_author(&self, author: Author) {
        let _ = self
            .commands
            .send(Command::Author(self.key.clone(), author));
    }

    /// An event of the run. It goes through the throttle and is written by the next write cycle
    /// or the next structural write, whichever comes first. Never waits; on a full backlog it is
    /// dropped and counted (rule 6).
    pub fn emit(&self, event: RunEvent) {
        // A closed channel means the engine is gone; the event has nowhere to go.
        let _ = self.commands.send(Command::Emit(self.key.clone(), event));
    }

    /// Stops pacing: what is waiting goes out at once (runtime.md "중지").
    pub fn hurry(&self) {
        let _ = self.commands.send(Command::Hurry(self.key.clone()));
    }

    /// Resolves when everything emitted so far is in the store.
    pub async fn drained(&self) -> std::result::Result<(), RunLost> {
        self.write(Write::Flush).await.map(|_| ())
    }

    /// Resolves when the run's unwritten events are below the limit (storage.md "쓰기 주기":
    /// "DB가 느리면 run이 기다린다"). A body that emits a lot awaits this between pieces.
    pub async fn room(&self) -> std::result::Result<(), RunLost> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Room(self.key.clone(), reply))
            .map_err(|_| RunLost)?;
        answer.await.map_err(|_| RunLost)?
    }

    /// Right after the start: the agent snapshot, hidden messages and the first boundary
    /// (core P1).
    pub async fn prepare(
        &self,
        preparation: RunPreparation,
    ) -> std::result::Result<Prepared, RunLost> {
        match self.write(Write::Prepare(preparation)).await? {
            Written::Prepared(prepared) => Ok(prepared),
            _ => Err(RunLost),
        }
    }

    /// A step begins: its model call row, and new input read (core B1, B2).
    pub async fn begin_step(&self, step: StepStart) -> std::result::Result<StepInput, RunLost> {
        match self.write(Write::BeginStep(step)).await? {
            Written::Step(input) => Ok(input),
            _ => Err(RunLost),
        }
    }

    /// A step's messages, calls and events (core S1). `step.events` is filled by the writer
    /// with what was emitted before.
    pub async fn write_step(&self, step: StepWrite) -> std::result::Result<StepWritten, RunLost> {
        match self.write(Write::Step(step)).await? {
            Written::StepWritten(written) => Ok(written),
            _ => Err(RunLost),
        }
    }

    /// Marks calls running before their tools start (core S2 to S6).
    pub async fn start_tool_calls(
        &self,
        calls: Vec<ToolCallStart>,
    ) -> std::result::Result<Vec<ToolCallStarted>, RunLost> {
        match self.write(Write::StartToolCalls(calls)).await? {
            Written::Started(started) => Ok(started),
            _ => Err(RunLost),
        }
    }

    /// A tool's result, its status and its events, in one write (core S5).
    pub async fn update_tool_calls(
        &self,
        updates: Vec<ToolCallUpdate>,
        events: Vec<RunEvent>,
    ) -> std::result::Result<Vec<bool>, RunLost> {
        let updates = updates.into_iter().map(cut_update).collect();
        match self.write(Write::UpdateToolCalls(updates, events)).await? {
            Written::Updated(changed) => Ok(changed),
            _ => Err(RunLost),
        }
    }

    /// A question that does not wait, with its card and its events (core Q1). `post.events` is
    /// filled by the writer.
    pub async fn post_question(
        &self,
        post: PostQuestion,
        events: Vec<RunEvent>,
    ) -> std::result::Result<PostedQuestion, RunLost> {
        match self.write(Write::PostQuestion(post, events)).await? {
            Written::Posted(posted) => Ok(posted),
            _ => Err(RunLost),
        }
    }

    /// A compaction summary, finishing its model call row in the same write (core M1).
    pub async fn save_compaction(
        &self,
        compaction: NewCompaction,
    ) -> std::result::Result<(), RunLost> {
        self.write(Write::SaveCompaction(compaction))
            .await
            .map(|_| ())
    }

    /// A model call's row, written when its request starts (core M2); returns the row's id. A
    /// step's row is written by `begin_step` instead; this is for compaction.
    pub async fn start_model_call(
        &self,
        start: ModelCallStart,
    ) -> std::result::Result<u64, RunLost> {
        match self.write(Write::StartModelCall(start)).await? {
            Written::ModelCall(id) => Ok(id),
            _ => Err(RunLost),
        }
    }

    /// Finishes a row started before (core M3): its usage, or the estimate when the response
    /// did not finish.
    pub async fn finish_model_call(
        &self,
        finish: ModelCallFinish,
    ) -> std::result::Result<(), RunLost> {
        self.write(Write::FinishModelCall(finish)).await.map(|_| ())
    }

    /// `finish_run` with the terminal event; the lifecycle's, not a body's.
    pub(crate) async fn finish(
        &self,
        mut finish: RunFinish,
    ) -> std::result::Result<RunFinished, RunLost> {
        // Error texts are cut, never refused (2.13, 7A.81).
        finish.error = finish.error.map(limits::error);
        finish.tool_call_updates = finish
            .tool_call_updates
            .into_iter()
            .map(cut_update)
            .collect();
        match self.write(Write::Finish(finish)).await? {
            Written::Finished(finished) => Ok(*finished),
            _ => Err(RunLost),
        }
    }

    async fn write(&self, write: Write) -> std::result::Result<Written, RunLost> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Write(self.key.clone(), Box::new(write), reply))
            .map_err(|_| RunLost)?;
        answer.await.map_err(|_| RunLost)?
    }
}

/// A call's update with its error text cut (2.13, 7A.81).
fn cut_update(mut update: ToolCallUpdate) -> ToolCallUpdate {
    update.error = update.error.map(|text| limits::error_text(&text));
    update
}
