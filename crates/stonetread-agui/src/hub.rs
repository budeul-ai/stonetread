//! The hub: one ordered stream of AG-UI events per thread, for every client watching.
//!
//! Output belongs to a thread, not to the request that started a run. A run publishes
//! here and goes on whether or not anyone listens; a client subscribes here and receives
//! what every run in the thread produces, in the same order as every other client.
//!
//! Each event gets the thread's next sequence number. The hub keeps recent events, and
//! every event of a run that is still going, in memory (the *window*), and writes all of
//! them to the store in the background. A client that joins late or comes back is given
//! what it missed from the window, or from the store when the window no longer reaches
//! that far, and then the live stream, with nothing lost or repeated in between.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use ag_ui::Event;
use chrono::Utc;
use futures::Stream;
use stonetread_core::error::Error;
use stonetread_core::event::RunEvent;
use stonetread_core::id::{Author, RunId, SubagentId, ThreadId};
use stonetread_core::message::Message;
use stonetread_core::store::{InterruptRecord, Store, StoredEvent, StoredMessage, ThreadRecord};
use stonetread_core::streaming::StreamingConfig;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio::time::Instant;

use crate::agui::{self, Translator};
use crate::pacer::{Pacer, Step};

/// An AG-UI event with its place in its thread.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequenced {
    /// 1 for the thread's first event, then counting up. A client that has applied every
    /// event up to a seq can ask for what comes after it.
    pub seq: u64,
    /// The run the event belongs to. `None` for what happened outside a run.
    pub run: Option<RunId>,
    pub event: Event,
}

/// Where a subscription starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    /// From now: only what happens after subscribing.
    Live,
    /// The client has applied every event up to and including this seq, and wants the
    /// rest. This is what a client that lost its connection sends.
    After(u64),
    /// The client holds a [`ThreadSnapshot`] taken at this seq. It gets every later event,
    /// and the whole of each run that was under way when the snapshot was taken, because
    /// a snapshot leaves such a run's messages out.
    Snapshot(u64),
}

/// Settings for a [`Hub`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HubConfig {
    /// How output is paced when neither the agent nor its model says.
    pub streaming: StreamingConfig,
    /// How often paced text is let out. 33 ms is thirty times a second.
    pub tick: Duration,
    /// How many events of a thread stay in memory once they are stored and their runs
    /// have ended.
    pub window: usize,
    /// How long events may wait before they are written to the store.
    pub flush_every: Duration,
    /// How many events a subscriber may fall behind before it is cut off to reconnect.
    pub subscriber_buffer: usize,
    /// The most stored events one subscription is replayed. A client further behind than
    /// this has to take a new snapshot.
    pub replay_limit: usize,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            streaming: StreamingConfig::default(),
            tick: Duration::from_millis(33),
            window: 2048,
            flush_every: Duration::from_millis(200),
            subscriber_buffer: 4096,
            replay_limit: 20_000,
        }
    }
}

/// How one run's output is produced.
#[derive(Debug, Clone, Default)]
pub struct RunOutput {
    /// Who signs the run's messages.
    pub author: Option<Author>,
    /// The model, reported with the run's usage.
    pub model: Option<String>,
    /// The run this one resumes or continues.
    pub parent: Option<RunId>,
    /// The pacing of the run's text. `None` takes the hub's.
    pub streaming: Option<StreamingConfig>,
}

/// A thread as a client needs it to start watching: what is settled, and where to
/// subscribe from.
#[derive(Debug, Clone)]
pub struct ThreadSnapshot {
    /// Subscribe with [`Cursor::Snapshot`] of this to continue from here.
    pub seq: u64,
    pub thread: ThreadRecord,
    /// The thread's messages, without those of the runs in `running`: a subscription
    /// replays those runs from their start.
    pub messages: Vec<StoredMessage>,
    /// The questions waiting for an answer.
    pub interrupts: Vec<InterruptRecord>,
    /// The runs under way.
    pub running: Vec<RunId>,
}

impl ThreadSnapshot {
    /// The messages a person sees, as AG-UI messages.
    #[must_use]
    pub fn agui_messages(&self) -> Vec<ag_ui::Message> {
        self.messages
            .iter()
            .filter(|stored| stored.message.visible)
            .filter_map(|stored| agui::message_to_agui(&stored.message))
            .collect()
    }

    /// The open questions, as AG-UI interrupts.
    #[must_use]
    pub fn agui_interrupts(&self) -> Vec<ag_ui::Interrupt> {
        self.interrupts.iter().map(|record| agui::interrupt_to_agui(&record.interrupt)).collect()
    }
}

/// The output layer's entry point. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

struct Inner {
    store: Arc<dyn Store>,
    config: HubConfig,
    channels: Mutex<HashMap<ThreadId, Arc<Channel>>>,
    /// Wakes the task that writes events to the store.
    wake: Notify,
}

/// One thread's stream.
struct Channel {
    thread: ThreadId,
    state: Mutex<State>,
    tx: broadcast::Sender<Arc<Sequenced>>,
    /// Held while a snapshot is taken and while a message from outside a run is added, so
    /// a snapshot holds such a message whole or not at all.
    gate: tokio::sync::Mutex<()>,
    /// Held while events are written to the store, so rows are written in order.
    flushing: tokio::sync::Mutex<()>,
}

struct State {
    /// The last seq given out.
    seq: u64,
    /// Recent events, oldest first, without gaps: every event not yet stored, every event
    /// of a run still going, and up to `HubConfig::window` more.
    window: VecDeque<Arc<Sequenced>>,
    /// Where each run with events in the window started, and ended if it has.
    spans: HashMap<RunId, Span>,
    /// Every event up to this seq is in the store.
    stored_through: u64,
}

#[derive(Debug, Clone, Copy)]
struct Span {
    first: u64,
    last: Option<u64>,
}

impl Span {
    /// Whether the run had started and not ended at `seq`.
    fn open_at(self, seq: u64) -> bool {
        self.first <= seq && self.last.is_none_or(|last| last > seq)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here panics between two changes that belong together, so the data behind a
    // poisoned lock is still whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn window_start(&self) -> u64 {
        self.window.front().map_or(self.seq + 1, |event| event.seq)
    }

    /// Drops events from the front of the window that no longer have to be in memory.
    fn trim(&mut self, keep: usize) {
        let oldest_open = self.spans.values().filter(|span| span.last.is_none()).map(|span| span.first).min();
        while self.window.len() > keep {
            let Some(front) = self.window.front() else { break };
            if front.seq > self.stored_through || oldest_open.is_some_and(|first| front.seq >= first) {
                break;
            }
            self.window.pop_front();
        }
        let start = self.window_start();
        self.spans.retain(|_, span| span.last.is_none_or(|last| last >= start));
    }

    /// What a subscription starting at `cursor` is given first, as far as the window
    /// holds it.
    fn plan(&self, cursor: Cursor) -> Plan {
        let start = self.window_start();
        let from_window = |keep: &dyn Fn(&Sequenced) -> bool| -> Vec<Arc<Sequenced>> {
            self.window.iter().filter(|event| keep(event)).cloned().collect()
        };
        match cursor {
            Cursor::Live => Plan { events: Vec::new(), through: self.seq, missing: None },
            Cursor::After(after) if after >= self.seq => {
                Plan { events: Vec::new(), through: self.seq, missing: None }
            }
            Cursor::After(after) if start <= after + 1 => {
                Plan { events: from_window(&|event| event.seq > after), through: self.seq, missing: None }
            }
            Cursor::After(after) => Plan {
                events: from_window(&|_| true),
                through: self.seq,
                missing: Some(Missing::After(after)),
            },
            Cursor::Snapshot(at) => {
                let open: HashSet<&RunId> =
                    self.spans.iter().filter(|(_, span)| span.open_at(at)).map(|(run, _)| run).collect();
                let needed_from = self
                    .spans
                    .values()
                    .filter(|span| span.open_at(at))
                    .map(|span| span.first)
                    .min()
                    .unwrap_or(u64::MAX)
                    .min(at + 1);
                if start <= needed_from {
                    let keep = |event: &Sequenced| {
                        event.seq > at || event.run.as_ref().is_some_and(|run| open.contains(run))
                    };
                    Plan { events: from_window(&keep), through: self.seq, missing: None }
                } else {
                    Plan {
                        events: from_window(&|_| true),
                        through: self.seq,
                        missing: Some(Missing::Snapshot(at)),
                    }
                }
            }
        }
    }
}

struct Plan {
    events: Vec<Arc<Sequenced>>,
    /// The last seq given out when the plan was made. The live stream continues after it.
    through: u64,
    /// What the window did not hold, to be read from the store.
    missing: Option<Missing>,
}

#[derive(Debug, Clone, Copy)]
enum Missing {
    After(u64),
    Snapshot(u64),
}

impl Channel {
    /// Gives events their place in the thread and sends them to everyone watching.
    fn publish(&self, run: Option<&RunId>, events: Vec<Event>, keep: usize) {
        if events.is_empty() {
            return;
        }
        let now = Utc::now().timestamp_millis();
        let mut state = lock(&self.state);
        for event in events {
            state.seq += 1;
            let seq = state.seq;
            let ends_run = matches!(event, Event::RunFinished(_) | Event::RunError(_));
            if let Some(run) = run {
                let span = state.spans.entry(run.clone()).or_insert(Span { first: seq, last: None });
                if ends_run {
                    span.last = Some(seq);
                }
            }
            let event = Arc::new(Sequenced { seq, run: run.cloned(), event: event.with_timestamp(now) });
            state.window.push_back(Arc::clone(&event));
            // An error here only means no one is watching right now.
            let _ = self.tx.send(event);
        }
        state.trim(keep);
    }
}

impl Hub {
    /// Starts a hub over a store. Must be called inside a tokio runtime: the hub runs a
    /// task that writes events to the store.
    #[must_use]
    pub fn new(store: Arc<dyn Store>, config: HubConfig) -> Self {
        let inner =
            Arc::new(Inner { store, config, channels: Mutex::new(HashMap::new()), wake: Notify::new() });
        tokio::spawn(flusher(Arc::downgrade(&inner)));
        Self { inner }
    }

    #[must_use]
    pub fn config(&self) -> &HubConfig {
        &self.inner.config
    }

    async fn channel(&self, thread: &ThreadId) -> Result<Arc<Channel>, Error> {
        if let Some(channel) = lock(&self.inner.channels).get(thread) {
            return Ok(Arc::clone(channel));
        }
        let record = self
            .inner
            .store
            .thread(thread)
            .await?
            .ok_or_else(|| Error::ThreadNotFound(thread.clone()))?;
        let mut channels = lock(&self.inner.channels);
        let channel = channels.entry(thread.clone()).or_insert_with(|| {
            let (tx, _) = broadcast::channel(self.inner.config.subscriber_buffer.max(16));
            Arc::new(Channel {
                thread: thread.clone(),
                state: Mutex::new(State {
                    seq: record.event_seq,
                    window: VecDeque::new(),
                    spans: HashMap::new(),
                    stored_through: record.event_seq,
                }),
                tx,
                gate: tokio::sync::Mutex::new(()),
                flushing: tokio::sync::Mutex::new(()),
            })
        });
        Ok(Arc::clone(channel))
    }

    /// Opens the outgoing side of a run. What is emitted through the returned handle is
    /// paced, translated to AG-UI, and published to the thread in the order it was emitted.
    pub async fn open_run(&self, thread: &ThreadId, run: &RunId, output: RunOutput) -> Result<RunEmitter, Error> {
        let channel = self.channel(thread).await?;
        let translator = Translator::new(thread.clone(), run.clone(), output.author, output.model);
        let pacer = Pacer::new(output.streaming.unwrap_or(self.inner.config.streaming));
        let (tx, rx) = mpsc::unbounded_channel();
        let outbox = Outbox {
            channel,
            inner: Arc::clone(&self.inner),
            run: run.clone(),
            translator,
            pacer,
            barriers: HashMap::new(),
            next_barrier: 0,
        };
        tokio::spawn(outbox.run(rx));
        let emitter = RunEmitter { tx };
        emitter.emit(RunEvent::RunStarted { parent: output.parent });
        Ok(emitter)
    }

    /// Adds a message that did not come from a run, such as what a person wrote, and tells
    /// everyone watching. A message whose id is already in the thread is returned as
    /// stored and announced to no one.
    pub async fn append_message(&self, thread: &ThreadId, message: Message) -> Result<StoredMessage, Error> {
        let channel = self.channel(thread).await?;
        let _gate = channel.gate.lock().await;
        let store = &self.inner.store;
        let before =
            store.thread(thread).await?.ok_or_else(|| Error::ThreadNotFound(thread.clone()))?.message_seq;
        let stored = store
            .append_messages(thread, None, vec![message])
            .await?
            .pop()
            .ok_or_else(|| Error::Invalid("the store returned no message".into()))?;
        if stored.seq > before && stored.message.visible {
            channel.publish(None, agui::message_events(&stored.message), self.inner.config.window);
            self.inner.wake.notify_one();
        }
        Ok(stored)
    }

    /// Publishes an event that belongs to no run, such as an application's own notice.
    pub async fn publish(&self, thread: &ThreadId, event: Event) -> Result<(), Error> {
        let channel = self.channel(thread).await?;
        channel.publish(None, vec![event], self.inner.config.window);
        self.inner.wake.notify_one();
        Ok(())
    }

    /// The thread as it stands, and where to subscribe from to follow it.
    pub async fn snapshot(&self, thread: &ThreadId) -> Result<ThreadSnapshot, Error> {
        let channel = self.channel(thread).await?;
        let _gate = channel.gate.lock().await;
        let (seq, mut unsettled) = {
            let state = lock(&channel.state);
            let running: HashSet<RunId> = state
                .spans
                .iter()
                .filter(|(_, span)| span.last.is_none())
                .map(|(run, _)| run.clone())
                .collect();
            (state.seq, running)
        };
        let running: Vec<RunId> = unsettled.iter().cloned().collect();
        let store = &self.inner.store;
        let record = store.thread(thread).await?.ok_or_else(|| Error::ThreadNotFound(thread.clone()))?;
        let mut messages = store.messages(thread, 0).await?;
        let mut interrupts = store.pending_interrupts(thread).await?;
        // A run that began while the store was being read may have written messages
        // already. Its events come after `seq`, so its messages are left out as well.
        {
            let state = lock(&channel.state);
            unsettled.extend(
                state.spans.iter().filter(|(_, span)| span.first > seq).map(|(run, _)| run.clone()),
            );
        }
        messages.retain(|stored| stored.run.as_ref().is_none_or(|run| !unsettled.contains(run)));
        interrupts.retain(|record| !unsettled.contains(&record.run));
        Ok(ThreadSnapshot { seq, thread: record, messages, interrupts, running })
    }

    /// Subscribes to a thread. The subscription first yields what `cursor` asks for from
    /// the past, then what happens from here on.
    ///
    /// Fails with [`Error::Invalid`] when the cursor is older than what can be replayed
    /// exactly; the client should then take a [`snapshot`](Self::snapshot) and subscribe
    /// from it.
    pub async fn subscribe(&self, thread: &ThreadId, cursor: Cursor) -> Result<Subscription, Error> {
        let channel = self.channel(thread).await?;
        let (rx, plan) = {
            let state = lock(&channel.state);
            // Taken under the same lock as the plan, so the live stream picks up exactly
            // where the plan ends.
            (channel.tx.subscribe(), state.plan(cursor))
        };
        let through = plan.through;
        let backlog = match plan.missing {
            None => plan.events,
            Some(missing) => self.read_back(thread, missing, plan.events).await?,
        };
        Ok(Subscription { backlog: backlog.into(), rx, last: through, lagged: false })
    }

    /// Completes a plan from the store: stored events up to where the window begins, then
    /// the window.
    async fn read_back(
        &self,
        thread: &ThreadId,
        missing: Missing,
        window: Vec<Arc<Sequenced>>,
    ) -> Result<Vec<Arc<Sequenced>>, Error> {
        let store = &self.inner.store;
        let limit = self.inner.config.replay_limit;
        let expired = || Error::Invalid("the cursor is too old to replay; take a new snapshot".into());
        let (after, mut rows) = match missing {
            Missing::After(after) => (after, store.events(thread, after, limit).await?),
            Missing::Snapshot(at) => {
                let mut rows = store.events_of_runs_open_at(thread, at).await?;
                rows.extend(store.events(thread, at, limit).await?);
                rows.sort_by_key(|row| row.seq);
                rows.dedup_by_key(|row| row.seq);
                (at, rows)
            }
        };
        if rows.len() >= limit {
            return Err(expired());
        }
        // A stored row can stand for several events. A cursor in the middle of one cannot
        // be continued exactly.
        if let Missing::After(_) = missing
            && rows.first().is_some_and(|row| row.first_seq <= after)
        {
            return Err(expired());
        }
        let window_start = window.first().map_or(u64::MAX, |event| event.seq);
        rows.retain(|row| row.first_seq < window_start);
        let stored_through = rows.last().map_or(0, |row| row.seq);
        let mut events: Vec<Arc<Sequenced>> = rows.into_iter().filter_map(from_stored).map(Arc::new).collect();
        events.extend(window.into_iter().filter(|event| event.seq > stored_through && event.seq > after));
        Ok(events)
    }

    /// How many clients are watching a thread right now.
    #[must_use]
    pub fn watchers(&self, thread: &ThreadId) -> usize {
        lock(&self.inner.channels).get(thread).map_or(0, |channel| channel.tx.receiver_count())
    }

    /// Writes every event published so far to the store. The hub does this on its own in
    /// the background; call it before shutting down, or in a test.
    pub async fn flush(&self) -> Result<(), Error> {
        let channels: Vec<Arc<Channel>> = lock(&self.inner.channels).values().cloned().collect();
        for channel in channels {
            self.inner.flush(&channel).await?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("config", &self.inner.config)
            .field("threads", &lock(&self.inner.channels).len())
            .finish_non_exhaustive()
    }
}

impl Inner {
    async fn flush(&self, channel: &Channel) -> Result<(), Error> {
        let _one_at_a_time = channel.flushing.lock().await;
        let batch: Vec<Arc<Sequenced>> = {
            let state = lock(&channel.state);
            state.window.iter().filter(|event| event.seq > state.stored_through).cloned().collect()
        };
        let Some(last) = batch.last().map(|event| event.seq) else { return Ok(()) };
        self.store.append_events(&channel.thread, to_stored(&batch)).await?;
        let mut state = lock(&channel.state);
        state.stored_through = last;
        state.trim(self.config.window);
        Ok(())
    }
}

/// Writes events to the store in the background until the hub is gone.
async fn flusher(inner: Weak<Inner>) {
    loop {
        let Some(hub) = inner.upgrade() else { return };
        let wait = hub.config.flush_every;
        tokio::select! {
            () = hub.wake.notified() => {}
            () = tokio::time::sleep(wait) => {}
        }
        let channels: Vec<Arc<Channel>> = lock(&hub.channels).values().cloned().collect();
        for channel in channels {
            if let Err(error) = hub.flush(&channel).await {
                // The events stay in the window and are tried again on the next round.
                tracing::error!(thread = %channel.thread, %error, "events could not be stored");
            }
        }
    }
}

/// The AG-UI types whose events are pieces of one thing, and the field that says which.
fn piece_of(event_type: &str) -> Option<&'static str> {
    match event_type {
        "TEXT_MESSAGE_CONTENT" | "REASONING_MESSAGE_CONTENT" => Some("messageId"),
        "TOOL_CALL_ARGS" => Some("toolCallId"),
        _ => None,
    }
}

/// Events as rows to store. Pieces of one message or one tool call's arguments that
/// follow one another become one row.
fn to_stored(events: &[Arc<Sequenced>]) -> Vec<StoredEvent> {
    let mut rows: Vec<StoredEvent> = Vec::with_capacity(events.len());
    for event in events {
        let event_type = event.event.event_type().as_str().to_owned();
        let payload = match serde_json::to_value(&event.event) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::error!(seq = event.seq, %error, "an event could not be written as JSON");
                continue;
            }
        };
        if let (Some(key), Some(previous)) = (piece_of(&event_type), rows.last_mut())
            && previous.event_type == event_type
            && previous.run == event.run
            && previous.payload.get(key) == payload.get(key)
            && previous.payload.get("subagentRunId") == payload.get("subagentRunId")
            && let (Some(more), Some(serde_json::Value::String(text))) =
                (payload.get("delta").and_then(|delta| delta.as_str()), previous.payload.get_mut("delta"))
        {
            text.push_str(more);
            previous.seq = event.seq;
            continue;
        }
        rows.push(StoredEvent { seq: event.seq, first_seq: event.seq, run: event.run.clone(), event_type, payload });
    }
    rows
}

fn from_stored(row: StoredEvent) -> Option<Sequenced> {
    match serde_json::from_value(row.payload) {
        Ok(event) => Some(Sequenced { seq: row.seq, run: row.run, event }),
        Err(error) => {
            tracing::warn!(seq = row.seq, %error, "a stored event is not a valid AG-UI event; skipped");
            None
        }
    }
}

enum Command {
    Event(Option<SubagentId>, RunEvent),
    Hurry,
    Barrier(oneshot::Sender<()>),
}

/// The outgoing side of one run. Emitting never waits. Clones emit to the same run.
#[derive(Debug, Clone)]
pub struct RunEmitter {
    tx: mpsc::UnboundedSender<Command>,
}

impl RunEmitter {
    /// Emits an event of the run.
    pub fn emit(&self, event: RunEvent) {
        self.emit_from(None, event);
    }

    /// Emits an event that a helper inside the run produced.
    pub fn emit_from(&self, subagent: Option<SubagentId>, event: RunEvent) {
        // The receiving task ends only after the run's last event, so a failure here
        // means the event came after the end and has nowhere to go.
        let _ = self.tx.send(Command::Event(subagent, event));
    }

    /// Stops pacing: text already produced goes out at once. For a run that is stopped.
    pub fn hurry(&self) {
        let _ = self.tx.send(Command::Hurry);
    }

    /// Waits until everything emitted so far has been published.
    pub async fn drained(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Command::Barrier(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Event(_, event) => write!(f, "Event({event:?})"),
            Self::Hurry => f.write_str("Hurry"),
            Self::Barrier(_) => f.write_str("Barrier"),
        }
    }
}

/// The task behind a [`RunEmitter`]: it takes what the run emits, paces it, translates it
/// and publishes it.
struct Outbox {
    channel: Arc<Channel>,
    inner: Arc<Inner>,
    run: RunId,
    translator: Translator,
    pacer: Pacer,
    barriers: HashMap<u64, oneshot::Sender<()>>,
    next_barrier: u64,
}

impl Outbox {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Command>) {
        let tick = self.inner.config.tick;
        let mut last_tick = Instant::now();
        let mut closed = false;
        loop {
            let steps = self.pacer.ready();
            self.apply(steps);
            if self.pacer.waiting() {
                tokio::select! {
                    biased;
                    command = rx.recv(), if !closed => match command {
                        Some(command) => self.take(command),
                        None => closed = true,
                    },
                    () = tokio::time::sleep_until(last_tick + tick) => {
                        let now = Instant::now();
                        // A late tick does not let out more than four ticks' worth at once.
                        let steps = self.pacer.tick((now - last_tick).min(tick * 4));
                        last_tick = now;
                        self.apply(steps);
                    }
                }
            } else if closed {
                break;
            } else {
                match rx.recv().await {
                    Some(command) => {
                        self.take(command);
                        // Time spent with nothing to pace earns no characters.
                        last_tick = Instant::now();
                    }
                    None => closed = true,
                }
            }
        }
    }

    fn take(&mut self, command: Command) {
        match command {
            Command::Event(subagent, event) => self.pacer.push(subagent, event),
            Command::Hurry => self.pacer.hurry(),
            Command::Barrier(reached) => {
                self.next_barrier += 1;
                self.barriers.insert(self.next_barrier, reached);
                self.pacer.barrier(self.next_barrier);
            }
        }
    }

    fn apply(&mut self, steps: Vec<Step>) {
        for step in steps {
            match step {
                Step::Emit(subagent, event) => {
                    let ends_run = event.is_terminal();
                    let events = self.translator.translate(subagent.as_ref(), event);
                    self.channel.publish(Some(&self.run), events, self.inner.config.window);
                    if ends_run {
                        self.inner.wake.notify_one();
                    }
                }
                Step::Barrier(token) => {
                    if let Some(reached) = self.barriers.remove(&token) {
                        let _ = reached.send(());
                    }
                }
            }
        }
    }
}

/// A client's place in a thread's stream.
#[derive(Debug)]
pub struct Subscription {
    /// What the cursor asked for from the past, not yet yielded.
    backlog: VecDeque<Arc<Sequenced>>,
    rx: broadcast::Receiver<Arc<Sequenced>>,
    /// The live stream is yielded from after this seq.
    last: u64,
    lagged: bool,
}

impl Subscription {
    /// The next event. `None` when the stream is over: the hub is gone, or this client
    /// fell too far behind (see [`lagged`](Self::lagged)).
    pub async fn next(&mut self) -> Option<Arc<Sequenced>> {
        if let Some(event) = self.backlog.pop_front() {
            return Some(event);
        }
        loop {
            match self.rx.recv().await {
                Ok(event) if event.seq > self.last => {
                    self.last = event.seq;
                    return Some(event);
                }
                // Published between subscribing and planning: already in the backlog.
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.lagged = true;
                    return None;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// Whether the stream ended because this client was too slow. It can reconnect with
    /// [`Cursor::After`] of the last seq it applied.
    #[must_use]
    pub fn lagged(&self) -> bool {
        self.lagged
    }

    /// The subscription as a stream.
    pub fn into_stream(self) -> impl Stream<Item = Arc<Sequenced>> + Send {
        futures::stream::unfold(self, |mut subscription| async move {
            subscription.next().await.map(|event| (event, subscription))
        })
    }

    /// Only one run's events, ending after its last. This is the stream AG-UI's own run
    /// endpoint answers with.
    pub fn into_run_stream(self, run: RunId) -> impl Stream<Item = Arc<Sequenced>> + Send {
        futures::stream::unfold((self, run, false), |(mut subscription, run, ended)| async move {
            if ended {
                return None;
            }
            loop {
                let event = subscription.next().await?;
                if event.run.as_ref() == Some(&run) {
                    let ended = matches!(event.event, Event::RunFinished(_) | Event::RunError(_));
                    return Some((event, (subscription, run, ended)));
                }
            }
        })
    }
}
