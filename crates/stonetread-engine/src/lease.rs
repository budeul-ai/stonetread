//! `Lease`: renews the leases of the runs this process owns, looks for stop requests every
//! write cycle, and lets go of the runs at shutdown (runtime.md "담당과 인계", "중지"; overview.md
//! "뒤에서 도는 일": "담당 기한 미루기, 중지 요청 보기 | `Lease` | 5초, 쓰기 주기").

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use stonetread_core::{ErrorCode, LeaseState, Release, RunRef, Store};
use tokio::sync::mpsc;

use crate::body::RunSignals;
use crate::clock::{Freeze, LocalClock};
use crate::settings::EngineSettings;
use crate::writer::Command;

/// One run this process holds.
struct Held {
    attempt: u32,
    signals: RunSignals,
    finishing: bool,
}

pub(crate) struct Lease {
    store: Arc<dyn Store>,
    /// This engine's `worker_name`, as `lease_owner` records it.
    owner: String,
    duration: Duration,
    clock: LocalClock,
    health: Arc<Health>,
    freeze: Freeze,
    writer: mpsc::UnboundedSender<Command>,
    held: Mutex<HashMap<RunRef, Held>>,
    /// Shutdown fired the release signals: a run held after that is told at once (E3).
    releasing: AtomicBool,
    /// Held by a renewal from the moment it reads the runs until its answer is settled, and by a
    /// release while it takes the run out of `held`: a release waits for a renewal in flight,
    /// which would otherwise land after it and lengthen the released lease by a whole lease, and
    /// the next renewal no longer names the run (the takeover probe's finding 1).
    renewing: tokio::sync::Mutex<()>,
}

impl Lease {
    pub(crate) fn new(
        store: Arc<dyn Store>,
        settings: &EngineSettings,
        clock: LocalClock,
        health: Arc<Health>,
        freeze: Freeze,
        writer: mpsc::UnboundedSender<Command>,
    ) -> Self {
        Self {
            store,
            owner: settings.worker.name.clone(),
            duration: settings.worker.lease_duration,
            clock,
            health,
            freeze,
            writer,
            held: Mutex::new(HashMap::new()),
            releasing: AtomicBool::new(false),
            renewing: tokio::sync::Mutex::new(()),
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<RunRef, Held>> {
        // Nothing panics while the lock is held.
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// After `start_run` or `take_over`. During shutdown the run is told to release at once.
    pub(crate) fn hold(&self, run: RunRef, attempt: u32, signals: RunSignals) {
        // Insert under the same lock as the shutdown broadcast. A concurrent release must
        // either see this entry or already have set the flag when it is checked below.
        let mut held = self.held();
        if self.releasing.load(Ordering::SeqCst) {
            signals.fire_release();
        }
        held.insert(
            run,
            Held {
                attempt,
                signals,
                finishing: false,
            },
        );
    }

    /// Keep renewing while the final write is pending. Once it starts, only its
    /// fence can distinguish a takeover from our own already committed finish.
    pub(crate) fn begin_finish(&self, run: &RunRef, attempt: u32) {
        if let Some(entry) = self
            .held()
            .get_mut(run)
            .filter(|held| held.attempt == attempt)
        {
            entry.finishing = true;
        }
    }

    /// After a finish, a loss or a release: the attempt is renewed no more. Acts only when the
    /// held attempt is `attempt`.
    pub(crate) fn drop_run(&self, run: &RunRef, attempt: u32) {
        let mut held = self.held();
        if held.get(run).is_some_and(|entry| entry.attempt == attempt) {
            held.remove(run);
        }
    }

    /// Whether this process holds the run (a run it holds is never taken over by it).
    pub(crate) fn holds(&self, run: &RunRef) -> bool {
        self.held().contains_key(run)
    }

    /// The runs held now.
    pub(crate) fn runs(&self) -> Vec<RunRef> {
        self.held().keys().cloned().collect()
    }

    /// The signals of a held run.
    pub(crate) fn signals(&self, run: &RunRef) -> Option<RunSignals> {
        self.held().get(run).map(|held| held.signals.clone())
    }

    /// Signals every held run, and every run held from now on, that the engine shuts down.
    pub(crate) fn release_signal_all(&self) {
        self.releasing.store(true, Ordering::SeqCst);
        for held in self.held().values() {
            held.signals.fire_release();
        }
    }

    /// The shutdown deadline: every held run's tools are told to stop.
    pub(crate) fn deadline_all(&self) {
        for held in self.held().values() {
            held.signals.fire_deadline();
        }
    }

    /// One renewal of every held run (runtime.md "담당 기한을 뒤로 미룬다"). The local time
    /// the call started is what the runs' own reckoning counts from.
    pub(crate) async fn renew_now(&self) {
        let _renewing = self.renewing.lock().await;
        let runs: Vec<(RunRef, u32)> = self
            .held()
            .iter()
            .map(|(run, held)| (run.clone(), held.attempt))
            .collect();
        if runs.is_empty() {
            return;
        }
        self.freeze.pass().await;
        let started = self.clock.now();
        match self
            .health
            .with_deadline(self.store.renew_leases(&self.owner, &runs, self.duration))
            .await
        {
            Ok(states) => {
                for ((run, attempt), state) in runs.iter().zip(states) {
                    self.settle(run, *attempt, state, started);
                }
            }
            Err(error) => tracing::warn!(%error, "the leases could not be renewed"),
        }
    }

    fn settle(&self, run: &RunRef, attempt: u32, state: LeaseState, started: Instant) {
        let mut held = self.held();
        let Some(entry) = held.get(run).filter(|entry| entry.attempt == attempt) else {
            return;
        };
        match state {
            LeaseState::Renewed { cancel_requested } => {
                entry.signals.renewed(started);
                if cancel_requested {
                    entry.signals.fire_cancel();
                }
            }
            // A terminal row is no longer renewable, even before finish_run replies.
            // The writer reports a lost fence and closes the slot on a real takeover.
            LeaseState::Lost if entry.finishing => {}
            LeaseState::Lost => {
                // Someone else holds the run now: it stops here and its writes end.
                entry
                    .signals
                    .fire_lost(run, attempt, "the renewal found another owner");
                held.remove(run);
                let _ = self.writer.send(Command::Close((run.clone(), attempt)));
            }
        }
    }

    /// One look for stop requests made on another process (runtime.md "중지": "run을 돌리는
    /// pod가 다음 쓰기 주기에 본다"; core X4).
    pub(crate) async fn check_cancels(&self) {
        let runs = self.runs();
        if runs.is_empty() {
            return;
        }
        self.freeze.pass().await;
        match self
            .health
            .with_deadline(self.store.cancel_requests(&runs))
            .await
        {
            Ok(requested) => {
                let held = self.held();
                for run in requested {
                    if let Some(entry) = held.get(&run) {
                        entry.signals.fire_cancel();
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "stop requests could not be read"),
        }
    }

    /// Lets go of one attempt of a run so another process can take it over at once (core O8).
    /// `how` says whether the takeover that follows counts as a failure (O6). Releases also an
    /// attempt this engine no longer holds in `held` (a start or takeover that landed during
    /// shutdown); never one that is not `attempt`.
    pub(crate) async fn release(&self, run: &RunRef, attempt: u32, how: Release) {
        {
            let _renewing = self.renewing.lock().await;
            self.drop_run(run, attempt);
        }
        self.release_attempt(run, attempt, how).await;
    }

    /// Lets go of every held run (runtime.md "담당을 내려놓을 때는 `lease_until`을 지금으로 당겨
    /// 놓는다").
    pub(crate) async fn release_all(&self, unconfirmed: Vec<(RunRef, u32)>) {
        let mut runs: Vec<(RunRef, u32)> = {
            let _renewing = self.renewing.lock().await;
            self.held()
                .drain()
                .map(|(run, held)| (run, held.attempt))
                .collect()
        };
        runs.extend(unconfirmed);
        // A slow connection releasing one lease must not prevent the others from being offered.
        futures::stream::iter(runs)
            .for_each_concurrent(crate::settings::WRITE_JOBS, |(run, attempt)| async move {
                self.release_attempt(&run, attempt, Release::HandOver).await;
            })
            .await;
    }

    async fn release_attempt(&self, run: &RunRef, attempt: u32, how: Release) {
        self.freeze.pass().await;
        if let Err(error) = self
            .health
            .with_deadline(self.store.release_run(run, &self.owner, attempt, how))
            .await
        {
            tracing::warn!(%error, run = %run.run_id, "the run could not be released; its lease will lapse");
        }
    }
}

/// A control operation can also lose its reply. Callers reconcile a start/takeover against
/// the durable owner and attempt; a failed renewal never extends the local view of the lease.
pub(crate) async fn within_store_deadline<T>(
    timeout: Duration,
    call: impl Future<Output = stonetread_core::Result<T>>,
) -> stonetread_core::Result<T> {
    tokio::time::timeout(timeout, call)
        .await
        .map_err(|elapsed| {
            stonetread_core::Error::store("a store control or recovery operation timed out")
                .with_source(elapsed)
        })?
}

/// Whether this process's store calls have been working (runtime.md "남의 run은 조심해서
/// 인계받는다": "DB 호출이 담당 기한의 길이만큼 끊김 없이 성공했어야 하고(프로세스가 시작한 때부터도
/// 센다)").
pub(crate) struct Health {
    clock: LocalClock,
    timeout: Duration,
    /// The local time of the first success after the last failure (or of the start); `None`
    /// right after a failure.
    since: Mutex<Option<Instant>>,
}

impl Health {
    pub(crate) fn new(clock: LocalClock, timeout: Duration) -> Self {
        let now = clock.now();
        Self {
            clock,
            timeout,
            since: Mutex::new(Some(now)),
        }
    }

    fn since(&self) -> MutexGuard<'_, Option<Instant>> {
        self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn ok(&self) {
        let mut since = self.since();
        if since.is_none() {
            *since = Some(self.clock.now());
        }
    }

    pub(crate) fn failed(&self) {
        *self.since() = None;
    }

    /// Whether every store call for at least `span` has worked.
    pub(crate) fn healthy_for(&self, span: Duration) -> bool {
        self.since()
            .is_some_and(|since| self.clock.now().saturating_duration_since(since) >= span)
    }

    /// Bound each control or sweep operation separately. A timeout breaks the healthy
    /// span for lease takeovers, but the sweep can still inspect its other queues.
    pub(crate) async fn with_deadline<T>(
        &self,
        call: impl Future<Output = stonetread_core::Result<T>>,
    ) -> stonetread_core::Result<T> {
        self.record(within_store_deadline(self.timeout, call).await)
    }

    /// Records what a store call came back with, and passes it on. Only `STORE_FAILED` is a
    /// failed database call; a refusal is the database answering.
    pub(crate) fn record<T>(
        &self,
        result: stonetread_core::Result<T>,
    ) -> stonetread_core::Result<T> {
        match &result {
            Err(error) if error.code() == ErrorCode::StoreFailed => self.failed(),
            _ => self.ok(),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use futures::future::BoxFuture;
    use stonetread_core::{
        EventDraft, EventTranslator, ReadBackBase, RunEvent, RunRequest, RunScope, StoredEvent,
        ThreadMoment,
    };
    use stonetread_store::MemoryStore;

    use crate::{Engine, OwnedRun, RunBody, RunEnd};

    struct WriterProbe(tokio::sync::mpsc::UnboundedSender<mpsc::Receiver<()>>);

    impl RunBody for WriterProbe {
        fn run(&self, run: OwnedRun) -> BoxFuture<'static, RunEnd> {
            let engine = run.engine.upgrade().expect("live engine");
            let (lost, observed) = mpsc::channel();
            self.0.send(observed).expect("test listening");
            Box::pin(async move {
                engine.writer.closed().await;
                assert!(run.port.room().await.is_err());
                let _ = lost.send(());
                RunEnd::Lost
            })
        }
    }

    impl EventTranslator for WriterProbe {
        fn run_event(&self, _: &RunScope<'_>, _: &RunEvent) -> Vec<EventDraft> {
            Vec::new()
        }
        fn news(&self, _: &ThreadMoment) -> Vec<EventDraft> {
            Vec::new()
        }
        fn read_back(&self, _: &[StoredEvent], _: &ReadBackBase) -> Vec<RunEvent> {
            Vec::new()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn immediate_shutdown_stops_the_body_before_its_writer_disappears() {
        let (started, mut listening) = tokio::sync::mpsc::unbounded_channel();
        let probe = Arc::new(WriterProbe(started));
        let engine = Engine::builder()
            .store(Arc::new(MemoryStore::new()))
            .body(probe.clone())
            .translator(probe)
            .manual_ticks()
            .start()
            .await
            .expect("start the engine");
        let run = engine.run(RunRequest::new("t", "a")).await.expect("run");
        let observed = listening.recv().await.expect("body started");
        let stopping = {
            // Pause shutdown at the lease snapshot. Closing the writer first would
            // wake the body with RunLost while its supervisor can still drop the lease.
            let _held = engine.inner.lease.held();
            let stopping = engine.clone();
            let task = tokio::task::spawn_blocking(move || stopping.shutdown_now());
            assert_eq!(
                observed.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected),
                "the body must be cancelled before a closed writer can signal a lost lease"
            );
            task
        };
        stopping.await.expect("shutdown");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !engine
                .inner
                .reads()
                .run(&run.run_ref())
                .await
                .expect("read run")
                .expect("held run")
                .lease_handed_over
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("handover");
    }
}
