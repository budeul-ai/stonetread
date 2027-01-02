//! `RunQueue`: queues runs and starts them one at a time per thread, finishes them, takes over
//! the runs whose owner died, and sweeps for what is owed (overview.md "`RunQueue`"; runtime.md
//! "run lifecycle: 누가 언제 도는가"; storage.md "주기적으로 찾는 것").

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use stonetread_core::{
    CancelTarget, Error, ErrorCode, ExecutionScope, ModelCallFinish, NewRun, Release, Result, Role,
    RunFinish, RunFinished, RunId, RunQuery, RunRecord, RunRef, RunRequest, RunStartWrite,
    RunStatus, RunTotals, StartOutcome, StepWrite, StoredRunRequest, ThreadMoment, ToolCallQuery,
    ToolCallStatus, ToolCallUpdate,
};
use tokio::task::{AbortHandle, JoinError};
use tokio_util::task::TaskTracker;

use crate::body::{OwnedRun, Ownership, RunEnd, RunLost, RunSignals, StoreReads};
use crate::engine::{Inner, validate_messages};
use crate::handle::RunHandle;
use crate::lease::within_store_deadline;
use crate::plans;
use crate::settings::{
    OBSERVER_HOLD, PRUNE_AGE, PRUNE_CALLS_PER_THREAD, PRUNE_ROWS, PRUNE_THREADS, SWEEP_LIMIT,
    TAKEOVER_GRACE,
};
use crate::takeover::{self, Repair};
use crate::writer::{Command, Key, RunPort, SlotOpen};

/// The queue's own state: how many runs this process runs, and their bodies.
pub(crate) struct RunQueue {
    max: u32,
    pub(crate) last_queue_wait_ms: AtomicU64,
    pub(crate) takeovers: AtomicU64,
    /// Runs started or being started here whose body has not ended.
    active: Arc<AtomicU32>,
    /// Shutting down, or killed: nothing is started or taken over.
    closed: AtomicBool,
    killed: AtomicBool,
    bodies: Mutex<HashMap<RunRef, Running>>,
    /// Serialize local acquisition and adoption until the writer slot and body are registered.
    acquiring: Mutex<HashSet<RunRef>>,
    /// Starts awaiting a reply, including ones whose caller has gone away. The
    /// acquisition lock excludes live callers from sweep recovery.
    uncertain_starts: Mutex<HashMap<RunRef, (u32, Instant)>>,
    #[cfg(feature = "telemetry")]
    pub(crate) links: crate::trace::PendingLinks,
    supervisors: TaskTracker,
}

struct Acquisition<'a> {
    queue: &'a RunQueue,
    run: &'a RunRef,
}

impl Drop for Acquisition<'_> {
    fn drop(&mut self) {
        self.queue
            .acquiring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(self.run);
    }
}

struct Running {
    /// The attempt the body works for.
    attempt: u32,
    body: AbortHandle,
    supervisor: AbortHandle,
}

/// A place follows the acquisition, takeover repair and body supervisor. Dropping any one
/// of those futures returns its place. Finish releases it before starting the next run.
struct Reservation(Arc<AtomicU32>);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RunQueue {
    pub(crate) fn new(max: u32) -> Self {
        Self {
            max,
            last_queue_wait_ms: AtomicU64::default(),
            takeovers: AtomicU64::default(),
            active: Arc::default(),
            closed: AtomicBool::new(false),
            killed: AtomicBool::new(false),
            bodies: Mutex::new(HashMap::new()),
            acquiring: Mutex::default(),
            uncertain_starts: Mutex::default(),
            #[cfg(feature = "telemetry")]
            links: crate::trace::PendingLinks::default(),
            supervisors: TaskTracker::new(),
        }
    }

    fn bodies(&self) -> MutexGuard<'_, HashMap<RunRef, Running>> {
        self.bodies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn acquire<'a>(&'a self, run: &'a RunRef) -> Option<Acquisition<'a>> {
        self.acquiring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run.clone())
            .then(|| Acquisition { queue: self, run })
    }

    fn starts(&self) -> MutexGuard<'_, HashMap<RunRef, (u32, Instant)>> {
        self.uncertain_starts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// After close, a cancelled start may have committed without registering a body.
    /// Release only the candidate attempt, fenced by the store's owner check.
    pub(crate) fn unconfirmed_starts(&self) -> Vec<(RunRef, u32)> {
        self.starts()
            .iter()
            .map(|(run, (attempt, _))| (run.clone(), *attempt))
            .collect()
    }

    /// Takes a place for one more run, if there is one (api.md `max_concurrent_runs`).
    fn reserve(&self) -> Option<Reservation> {
        if self.is_closed() {
            return None;
        }
        self.active
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |active| {
                (active < self.max).then(|| active + 1)
            })
            .ok()
            .map(|_| Reservation(self.active.clone()))
    }

    /// Places left for runs.
    fn free(&self) -> u32 {
        self.max.saturating_sub(self.active.load(Ordering::SeqCst))
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// Starts and takes over nothing from now on (runtime.md "배포할 때").
    pub(crate) fn close(&self) {
        let _bodies = self.bodies();
        self.closed.store(true, Ordering::SeqCst);
    }

    /// Register a body and its supervisor before shutdown can close the queue and abort them.
    fn start_if_open(&self, start: impl FnOnce(&mut HashMap<RunRef, Running>)) -> bool {
        let mut bodies = self.bodies();
        if self.is_closed() {
            return false;
        }
        start(&mut bodies);
        true
    }

    #[cfg(feature = "testing")]
    pub(crate) fn mark_killed(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.close();
    }

    /// Whether a body of the run, in any attempt, still runs here.
    pub(crate) fn has_body(&self, run: &RunRef) -> bool {
        self.bodies().contains_key(run)
    }

    /// Aborts the bodies that did not return.
    pub(crate) fn abort_bodies(&self) {
        for running in self.bodies().values() {
            running.body.abort();
        }
    }

    /// Waits for the supervisors (a finish, a drain) until `deadline`. False: some had not
    /// ended.
    pub(crate) async fn wait_supervisors(&self, deadline: tokio::time::Instant) -> bool {
        self.supervisors.close();
        let ended = tokio::time::timeout_at(deadline, self.supervisors.wait())
            .await
            .is_ok();
        self.supervisors.reopen();
        ended
    }

    /// Aborts the supervisors still running (shutdown, after its margin).
    pub(crate) fn abort_supervisors(&self) {
        for running in self.bodies().values() {
            running.supervisor.abort();
        }
    }

    /// The process dies: bodies and their supervisors stop where they are.
    #[cfg(feature = "testing")]
    pub(crate) fn abort_all(&self) {
        for running in self.bodies().values() {
            running.body.abort();
            running.supervisor.abort();
        }
    }
}

// ---- requests ----

/// api.md `run`: stores the request (or lets a queued run take it), and starts the run here
/// when it can start now. Returns at once (runtime.md "연결과 따로 산다").
pub(crate) async fn request(inner: &Arc<Inner>, request: RunRequest) -> Result<(RunHandle, bool)> {
    inner.open()?;
    request.validate()?;
    validate_messages(&request.messages)?;
    // Who asked: the request's, else the author of its first person's message (runtime.md
    // "시킨 사람").
    let requested_by = request.requested_by.clone().or_else(|| {
        request
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .and_then(|message| message.author.clone())
    });
    crate::files::admit(
        inner,
        &request.scope,
        requested_by.as_ref(),
        Some(&request.agent),
        &request.messages,
    )
    .await?;
    // The run row keeps the requester's id only; the display name travels in the stored request.
    if !request.wait_for.is_empty() {
        let by = requested_by
            .as_ref()
            .ok_or_else(|| Error::invalid_argument("waiting for tasks requires a requester"))?;
        crate::team::wait_for_tasks(
            inner,
            request.scope.validate_conversation()?,
            &request.wait_for,
            by,
            true,
        )
        .await?;
        inner.open()?;
    }
    let requested_by_name = requested_by
        .as_ref()
        .and_then(|author| author.display_name().map(str::to_owned));
    let new = NewRun {
        scope: request.scope.clone(),
        run_id_given: request.run_id.is_some(),
        run_id: request.run_id.clone().unwrap_or_else(RunId::generate),
        agent: request.agent.clone(),
        requested_by,
        messages: request.messages,
        request: StoredRunRequest {
            agent_instance: request.agent_instance,
            delegate_instances: request.delegate_instances,
            file_inputs: Vec::new(),
            source: None,
            task_roots: std::collections::BTreeMap::new(),
            team: None,
            dispatch_id: None,
            client_tools: request.client_tools,
            skills: request.skills,
            output_speed: request.output_speed,
            requested_by_name,
            // Only the engine marks a sub-agent's run.
            subagent_parent: None,
        },
        starts_after: request.starts_after,
    };
    let plan = |moment: &ThreadMoment| inner.translator.news(moment);
    let requested = inner.store.request_run(new, &plan).await?;
    let replayed = requested.how == stonetread_core::RequestOutcome::Existing;
    // Only this transaction can vouch for a fresh, unambiguous insertion.
    let input = match (requested.how, requested.stored.as_slice()) {
        (stonetread_core::RequestOutcome::Queued, [row]) => requested
            .run
            .request
            .source
            .as_ref()
            .filter(|source| source.seq == row.seq && source.message_id == row.id)
            .cloned(),
        _ => None,
    };
    let record = start_admitted(inner, requested.run, replayed).await?;
    let mut handle = RunHandle::new(inner, &record);
    // A queued request can absorb another input before this worker starts it.
    if input == record.request.source {
        handle.admitted_input = input.map(Box::new);
    }
    Ok((handle, replayed))
}

/// Attaches to a committed reservation and starts it here when the queue permits.
pub(crate) async fn admitted_handle(
    inner: &Arc<Inner>,
    record: RunRecord,
    replayed: bool,
) -> Result<RunHandle> {
    let record = start_admitted(inner, record, replayed).await?;
    Ok(RunHandle::new(inner, &record))
}

async fn start_admitted(
    inner: &Arc<Inner>,
    mut record: RunRecord,
    #[cfg_attr(not(feature = "telemetry"), allow(unused_variables))] replayed: bool,
) -> Result<RunRecord> {
    #[cfg(feature = "telemetry")]
    if !replayed && record.status == RunStatus::Queued {
        inner.queue.links.remember(&record);
    }
    if record.status == RunStatus::Merged {
        // The id names a request a queued run took (core R4): the handle is that run's, as the
        // first call returned it.
        record = follow_merged(inner, record).await?;
    }
    if record.status == RunStatus::Queued {
        // Starting can hold several complete run records. Keep that future out
        // of the caller's state machine, including reattachments that never start.
        match Box::pin(try_start(inner, &record.run_ref(), Some(record.clone()))).await {
            Ok(Some(started)) => record = started,
            Ok(None) => {}
            // The request is stored; the sweep starts the run (no retry outside a run).
            Err(error) => tracing::warn!(%error, "a requested run could not be started now"),
        }
    }
    Ok(record)
}

/// Follows `merged_into` to the run that took the work.
pub(crate) async fn follow_merged(inner: &Arc<Inner>, mut record: RunRecord) -> Result<RunRecord> {
    // A chain of merges is short; the bound only guards against a store that loops.
    for _ in 0..64 {
        let Some(into) = record.merged_into.clone() else {
            return Ok(record);
        };
        if record.status != RunStatus::Merged {
            return Ok(record);
        }
        let run = RunRef {
            scope: record.scope.clone(),
            run_id: into,
        };
        record = inner
            .store
            .run(&run)
            .await?
            .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))?;
    }
    Err(Error::store("a run's merges do not end"))
}

/// Offers runs that were chosen or made to carry on to be started here (3.7 "answer"), and
/// gives a handle for each.
pub(crate) async fn start_continued(inner: &Arc<Inner>, records: Vec<RunRecord>) -> Vec<RunHandle> {
    let mut handles = Vec::new();
    for record in records {
        let mut current = record;
        if current.status == RunStatus::Queued {
            match try_start(inner, &current.run_ref(), Some(current.clone())).await {
                Ok(Some(started)) => current = started,
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "a run that carries on could not be started now");
                }
            }
        }
        handles.push(RunHandle::new(inner, &current));
    }
    handles
}

// ---- starting ----

/// `start_run` of a queued run, when this process has room. `record`, when given, is a fresh
/// read of the run (for `RUN_STARTED`'s `continues`); otherwise the run is read first.
/// Returns the running run when it started here.
#[tracing::instrument(name="stonetread.schedule",skip_all,fields(run_id=%run.run_id))]
pub(crate) async fn try_start(
    inner: &Arc<Inner>,
    run: &RunRef,
    record: Option<RunRecord>,
) -> Result<Option<RunRecord>> {
    let Some(_acquiring) = inner.queue.acquire(run) else {
        return Ok(None);
    };
    let Some(place) = inner.queue.reserve() else {
        return Ok(None);
    };
    let record = if let Some(record) = record {
        record
    } else {
        inner.freeze.pass().await;
        match inner.health.with_deadline(inner.store.run(run)).await? {
            Some(record) => record,
            None => return Ok(None),
        }
    };
    if record.status != RunStatus::Queued {
        return Ok(None);
    }
    let start = RunStartWrite {
        lease_owner: inner.settings.worker.name.clone(),
        lease_duration: inner.settings.worker.lease_duration,
        run_started: plans::run_started(&*inner.translator, &record),
    };
    inner.freeze.pass().await;
    // The lease is counted from before the call (runtime.md "run을 맡은 쪽도 자기 기한을 본다").
    let sent = inner.clock.now();
    // Publish before dispatch. Shutdown can abort a team worker after the store
    // commits but before the response, and cannot wait for the worker's Drop.
    let first = {
        let mut starts = inner.queue.starts();
        if inner.queue.is_closed() {
            return Ok(None);
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = starts.entry(run.clone()) {
            entry.insert((record.attempt.saturating_add(1), sent));
            true
        } else {
            false
        }
    };
    let result = inner
        .health
        .with_deadline(inner.store.start_run(run, start))
        .await;
    let started = match result {
        Ok(StartOutcome::Started(record)) => record,
        Ok(StartOutcome::NotStartable(_)) => {
            // A previous start may still need adoption if this was a stale request.
            if first {
                inner.queue.starts().remove(run);
            }
            return Ok(None);
        }
        Err(error) if error.code() == ErrorCode::StoreFailed => {
            // The start may have committed with its reply lost.
            match adoptable(inner, run).await {
                Some(adopted) if adopted.attempt == record.attempt.saturating_add(1) => adopted,
                _ => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    if register_start(inner, &started, sent, place) {
        Ok(Some(started))
    } else {
        inner
            .lease
            .release(run, started.attempt, Release::HandOver)
            .await;
        inner.queue.starts().remove(run);
        Ok(None)
    }
}

fn register_start(
    inner: &Arc<Inner>,
    record: &RunRecord,
    sent: Instant,
    place: Reservation,
) -> bool {
    inner.queue.start_if_open(|bodies| {
        inner.queue.starts().remove(&record.run_ref());
        if let Some(started_at) = record.started_at {
            let wait =
                std::time::Duration::try_from(started_at - record.created_at).unwrap_or_default();
            inner
                .queue
                .last_queue_wait_ms
                .store(crate::status::millis(wait), Ordering::Relaxed);
        }
        let (signals, port) = own(inner, record, sent);
        spawn_body(
            inner,
            bodies,
            record.clone(),
            Ownership::Started,
            signals,
            port,
            place,
        );
    })
}

/// After a start or takeover whose reply was lost: the row, when this call made it this
/// engine's: `running`, leased to this engine, with no body here and a lease that is live by the
/// store's clock (an expired one is a stale lease of an earlier process with the same name).
async fn adoptable(inner: &Arc<Inner>, run: &RunRef) -> Option<RunRecord> {
    let record = inner
        .health
        .with_deadline(inner.store.run(run))
        .await
        .ok()??;
    let now = inner.health.with_deadline(inner.store.now()).await.ok()?;
    let ours = record.status == RunStatus::Running
        && record.lease_owner.as_deref() == Some(inner.settings.worker.name.as_str())
        && record.lease_until.is_some_and(|until| until > now)
        && !inner.queue.has_body(run)
        && !inner.lease.holds(run);
    ours.then_some(record)
}

/// The attempt is this process's: hold its lease, open its writer slot (keyed by run and
/// attempt).
fn own(inner: &Arc<Inner>, record: &RunRecord, sent: Instant) -> (RunSignals, RunPort) {
    let key: Key = (record.run_ref(), record.attempt);
    let signals = RunSignals::new(inner.clock.clone(), &inner.settings, sent)
        .with_writer(inner.writer.clone(), key.clone());
    let _ = inner.writer.send(Command::Open(Box::new(SlotOpen {
        key: key.clone(),
        fence: record.fence(),
        author: plans::run_author(record),
        signals: signals.clone(),
    })));
    inner
        .lease
        .hold(key.0.clone(), record.attempt, signals.clone());
    let port = RunPort::new(key, inner.writer.clone())
        .for_subagent(record.request.subagent_parent.is_some());
    (signals, port)
}

/// Runs the body on its own task, and what follows its end on a supervising one.
fn spawn_body(
    inner: &Arc<Inner>,
    bodies: &mut HashMap<RunRef, Running>,
    record: RunRecord,
    ownership: Ownership,
    signals: RunSignals,
    port: RunPort,
    place: Reservation,
) {
    let run = record.run_ref();
    let attempt = record.attempt;
    if record.cancel_requested_at.is_some() {
        // A stop asked before this process took the run on.
        signals.fire_cancel();
    }
    // The body reads the requester with its display name.
    let mut record = record;
    record.requested_by = plans::requester(&record);
    let owned = OwnedRun {
        record,
        ownership,
        port: port.clone(),
        signals: signals.clone(),
        settings: inner.settings.clone(),
        store: StoreReads::new(inner.store.clone()),
        engine: Arc::downgrade(inner),
    };
    let Some(body) = inner
        .body
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return; // Shutdown released the run body.
    };
    // The run outlives admission. Link to the scheduling or takeover span without
    // keeping it and the caller's request open until the background body returns.
    let span = tracing::info_span!(
        parent: None, "stonetread.run", run_id = %run.run_id, attempt, agent = %owned.record.agent,
        gen_ai.operation.name = tracing::field::Empty,
        gen_ai.agent.name = tracing::field::Empty,
        stonetread.outcome = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
    );
    if !span.is_disabled() {
        span.follows_from(tracing::Span::current().id());
    }
    #[cfg(feature = "telemetry")]
    if let Some(origin) = inner.queue.links.take(&run, owned.record.created_at) {
        origin.attach(&span);
    }
    let body = tokio::spawn(tracing::Instrument::instrument(
        async move {
            let end = body.run(owned).await;
            crate::gen_ai::run_end(&end);
            end
        },
        span,
    ));
    let abort = body.abort_handle();
    // Held across the spawn, so the supervisor forgets the body only after it is recorded.
    let supervising = inner.clone();
    let key: Key = (run.clone(), attempt);
    let supervisor = inner.queue.supervisors.spawn(async move {
        let end = body.await;
        // Shutdown must still be able to abort the supervisor during a stuck finish or drain.
        Box::pin(ended(&supervising, &key, &port, &signals, end, place)).await;
        let mut bodies = supervising.queue.bodies();
        if bodies
            .get(&key.0)
            .is_some_and(|running| running.attempt == key.1)
        {
            bodies.remove(&key.0);
        }
    });
    bodies.insert(
        run,
        Running {
            attempt,
            body: abort,
            supervisor: supervisor.abort_handle(),
        },
    );
}

/// What follows a body's end.
async fn ended(
    inner: &Arc<Inner>,
    key: &Key,
    port: &RunPort,
    signals: &RunSignals,
    end: std::result::Result<RunEnd, JoinError>,
    place: Reservation,
) {
    if end.is_ok()
        && let Some(refusal) = signals.refusal()
    {
        // A write was refused while the body worked: whatever the body says, the run ends
        // failed (writer rule 4).
        let accounting = match end {
            Ok(RunEnd::Finished(finish)) => RefusedUsage::of(&finish),
            _ => RefusedUsage::default(),
        };
        finish_refused(inner, key, port, &refusal, accounting, place).await;
        return;
    }
    match end {
        Ok(RunEnd::Finished(finish)) => {
            Box::pin(finish_run(inner, key, port, signals, finish, place)).await;
        }
        Ok(RunEnd::Released) => {
            // Shutdown: what was emitted goes out, then the lease is let go.
            port.hurry();
            let _ = port.drained().await;
            let _ = inner.writer.send(Command::Close(key.clone()));
            inner.lease.release(&key.0, key.1, Release::HandOver).await;
            inner.notify();
        }
        Ok(RunEnd::Lost) => {
            // A body that gives up for its own lease (`may_start_work`) says so here; a loss the
            // writer or the lease found was logged when it fired.
            signals.tell_lost(&key.0, key.1, "the lease ran out on this process");
            lost(inner, key);
        }
        Err(error) if error.is_panic() => {
            // runtime.md "run을 돌리던 코드가 panic하면 그 run의 담당을 바로 내려놓는다".
            tracing::error!(run = %key.0.run_id, "a run's body panicked; its run is let go");
            hand_over_failure(inner, key).await;
        }
        // Aborted by shutdown or by the process's death: what follows is theirs.
        Err(_) => {}
    }
}

async fn hand_over_failure(inner: &Arc<Inner>, key: &Key) {
    let _ = inner.writer.send(Command::Close(key.clone()));
    inner
        .lease
        .release(&key.0, key.1, Release::AfterFailure)
        .await;
    inner.notify();
}

/// The attempt is over here without a finish: only its own slot, lease entry and place.
fn lost(inner: &Arc<Inner>, key: &Key) {
    let _ = inner.writer.send(Command::Close(key.clone()));
    inner.lease.drop_run(&key.0, key.1);
    inner.notify();
}

// ---- finishing ----

/// A body returned `Finished`: the lifecycle completes the finish and writes it with the
/// terminal event (3.7 "finish").
async fn finish_run(
    inner: &Arc<Inner>,
    key: &Key,
    port: &RunPort,
    signals: &RunSignals,
    mut finish: RunFinish,
    place: Reservation,
) {
    if finish.status == RunStatus::Cancelled || signals.is_cancelled() {
        // runtime.md "중지": "아직 나가지 않은 글을 바로 내보내고". A stop that comes while the
        // finish waits hurries it too (the signal's hook), and an `Interrupted` finish is then
        // written as `Cancelled` by the store, in the finishing transaction (core F1, 7B.G10).
        port.hurry();
    }
    complete_finish(inner, port, &mut finish);
    if !close_owed(inner, key, port, &mut finish).await {
        return;
    }
    let accounting = RefusedUsage::of(&finish);
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, key, finished, place).await,
        Err(RunLost) => match signals.refusal() {
            Some(refusal) => finish_refused(inner, key, port, &refusal, accounting, place).await,
            None => lost(inner, key),
        },
    }
}

/// A refused finish can follow an already committed model call. Keep the run
/// totals even then, and never replay the rejected messages or provider detail.
#[derive(Default)]
struct RefusedUsage {
    totals: RunTotals,
    model_call: Option<ModelCallFinish>,
}

impl RefusedUsage {
    fn of(finish: &RunFinish) -> Self {
        Self {
            totals: finish.totals,
            model_call: finish.model_call.as_ref().map(|call| ModelCallFinish {
                detail: None,
                ..*call
            }),
        }
    }
}

/// A write of the run was refused with a code other than `STORE_FAILED`: the framework's own
/// mistake. The run ends at once, failed with `INTERNAL`, through the normal finish (terminal
/// event, observers). If that finish is refused too, the writer has lost the run here and its
/// lease lapses.
async fn finish_refused(
    inner: &Arc<Inner>,
    key: &Key,
    port: &RunPort,
    refusal: &Error,
    accounting: RefusedUsage,
    place: Reservation,
) {
    let mut finish = RunFinish::new(RunStatus::Failed);
    finish.totals = accounting.totals;
    finish.model_call = accounting.model_call;
    finish.error = Some(Error::internal(format!(
        "a write was refused: {}: {}",
        refusal.code().as_str(),
        refusal.message()
    )));
    complete_finish(inner, port, &mut finish);
    if !close_owed(inner, key, port, &mut finish).await {
        return;
    }
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, key, finished, place).await,
        Err(RunLost) => lost(inner, key),
    }
}

/// A carrier that fails leaves nothing in limbo: at a `Failed` finish of
/// a run that continues an asking run, the agent's calls still `approved` without a result whose
/// answering question's run is that asking run are closed in the same finish. By C4 no other
/// carrier is queued for it, so this one was the last. Retry only the reads.
/// Never commit a terminal failure with unaccounted-for calls. If the store
/// remains unavailable, release the attempt for ordinary fenced takeover.
async fn close_owed(inner: &Arc<Inner>, key: &Key, port: &RunPort, finish: &mut RunFinish) -> bool {
    if finish.status != RunStatus::Failed {
        return true;
    }
    let code = finish
        .error
        .as_ref()
        .map_or(ErrorCode::Internal, Error::code);
    let Ok(closings) = crate::run_loop::read(|| owed_closings(inner, &key.0, code)).await else {
        tracing::warn!(run = %key.0.run_id, "could not read outstanding tool calls, releasing the attempt");
        hand_over_failure(inner, key).await;
        return false;
    };
    for (update, event) in closings {
        port.emit(event);
        finish.tool_call_updates.push(update);
    }
    true
}

/// The closings of [`close_owed`]: each call's update with its result, and its `ToolResult`
/// event.
async fn owed_closings(
    inner: &Arc<Inner>,
    run: &RunRef,
    code: ErrorCode,
) -> Result<Vec<(ToolCallUpdate, stonetread_core::RunEvent)>> {
    let Some(record) = within_store_deadline(
        inner.settings.worker.store_write_timeout,
        inner.store.run(run),
    )
    .await?
    else {
        return Ok(Vec::new());
    };
    if crate::invocation::private_scope(&run.scope) {
        // A resolver can disappear after a worker has dispatched the call.
        // Close this private call even if preparation failed before carry_on.
        return crate::invocation::failed_closings(inner, &record).await;
    }
    let Some(asking) = record.continues.clone() else {
        return Ok(Vec::new());
    };
    let reads = StoreReads::new(inner.store.clone());
    let found = crate::carrying::waiting(
        &reads,
        &run.scope,
        &record.agent,
        &[ToolCallStatus::Approved],
    )
    .await?;
    let author = plans::run_author(&record);
    let mut closings = Vec::new();
    for waiting in found {
        let crate::carrying::Next::Close {
            from,
            to: status,
            content,
            error,
        } = crate::carrying::after_failed_carrier(&waiting, &asking, code)?
        else {
            continue;
        };
        let call = waiting.call;
        let message = stonetread_core::Message::tool(call.tool_call_id.clone(), content.clone())
            .id(stonetread_core::MessageId::for_server())
            .author(author.clone());
        let event = stonetread_core::RunEvent::ToolResult {
            message: message.id.clone(),
            call: call.tool_call_id.clone(),
            content,
            allowed_by: None,
            approved_by: None,
        };
        closings.push((
            ToolCallUpdate {
                tool_call_id: call.tool_call_id,
                expect: vec![from],
                status,
                account: None,
                account_owner: None,
                target: None,
                error,
                result: Some(message),
                allowed_by: None,
            },
            event,
        ));
    }
    Ok(closings)
}

/// What the lifecycle sets on every finish: the observers, their hold and the client tool
/// clock (core F1, F5), and an error for a failure that came without one.
fn complete_finish(inner: &Arc<Inner>, port: &RunPort, finish: &mut RunFinish) {
    if finish.status == RunStatus::Failed && finish.error.is_none() {
        // A body that fails gives its error; without one, the row and the terminal event say
        // the same thing (see the report's open questions).
        finish.error = Some(Error::internal(plans::failed_without_error()));
    }
    finish.observers = inner.observers.names();
    if port.is_subagent() {
        // The store drops this internal row if the final status is Interrupted.
        // A concurrent stop may still turn that intent into Cancelled at commit.
        finish.observers.push(crate::subagents::OBSERVER.to_owned());
    }
    finish.observer_hold = OBSERVER_HOLD;
    finish.client_tool_timeout = inner.settings.limits.client_tool_timeout;
}

/// After a finish written here: the run is let go, local waiters are woken, the observers are
/// told without being waited for, and the thread's next queued run is started (runtime.md
/// "끝"; storage.md "다음 run은 observer를 기다리지 않는다").
async fn after_finish(inner: &Arc<Inner>, key: &Key, finished: RunFinished, place: Reservation) {
    let run = key.0.clone();
    inner.lease.drop_run(&run, key.1);
    drop(place);
    // The status the store wrote, which is `Cancelled` also when a stop that crossed engines
    // reached the finish's own transaction (core F1, 7B.G10). After a cancelled finish the stop
    // is applied again to close any question a tool posted during the grace period.
    if let Some(team) = &finished.run.request.team {
        crate::team::kick(inner, &team.root);
    }
    let status = finished.run.status;
    let mut closed = Vec::new();
    if status == RunStatus::Cancelled && finished.run.request.team.is_none() {
        match inner.questions.cancel(CancelTarget::Run(run.clone())).await {
            Ok(outcome) => closed = outcome.closed_questions,
            Err(error) => {
                tracing::warn!(%error, run = %run.run_id, "a stop could not be applied again after the finish");
            }
        }
    }
    // A run that did not end well left no call parked: its finish closed them (core F6), and
    // nothing carries them on, so their sub-agents are stopped. The runs that continue it are
    // not: one may hold a person's new message.
    if matches!(status, RunStatus::Cancelled | RunStatus::Failed) {
        Box::pin(crate::subagents::stop_children(
            inner,
            crate::subagents::Stopped::Ended(&run),
            &closed,
        ))
        .await;
    }
    inner.notify();
    inner.observers.deliver_finished(
        &run,
        finished.run.request.subagent_parent.is_some() && status != RunStatus::Interrupted,
    );
    start_next(inner, &run.scope, finished.queued).await;
}

/// The thread's queued runs, those that carry a step on first, then the oldest, until one
/// starts or this process is full (runtime.md "어느 줄 선 run이 시작하는가").
async fn start_next(inner: &Arc<Inner>, scope: &ExecutionScope, mut queued: Vec<RunRecord>) {
    match inner
        .store
        .runs(&RunQuery::new(scope).statuses([RunStatus::Queued]))
        .await
    {
        Ok(read) => {
            for record in read {
                if !queued.iter().any(|known| known.run_id == record.run_id) {
                    queued.push(record);
                }
            }
        }
        Err(error) => tracing::warn!(%error, "the thread's queued runs could not be read"),
    }
    queued.sort_by(|a, b| {
        a.continues
            .is_none()
            .cmp(&b.continues.is_none())
            .then(a.created_at.cmp(&b.created_at))
    });
    for record in queued {
        if inner.queue.free() == 0 || inner.queue.is_closed() {
            return;
        }
        match try_start(inner, &record.run_ref(), Some(record)).await {
            Ok(Some(_)) => return,
            Ok(None) => {}
            // A run purged since it was read, or a call that failed, does not stop
            // the others from being tried.
            Err(error) => tracing::warn!(%error, "a queued run could not be started"),
        }
    }
}

// ---- takeover ----

/// Takes over a run whose lease passed, repairs its output, and runs its body here
/// (runtime.md "담당과 인계").
#[tracing::instrument(name="stonetread.takeover",skip_all,fields(run_id=%run.run_id))]
async fn take_over(inner: &Arc<Inner>, run: &RunRef) {
    let Some(_acquiring) = inner.queue.acquire(run) else {
        return;
    };
    // A run this process holds, or still has a body of in any attempt, is never taken over by
    // it.
    if inner.lease.holds(run) || inner.queue.has_body(run) {
        return;
    }
    let Some(place) = inner.queue.reserve() else {
        return;
    };
    inner.freeze.pass().await;
    // The row before, for the log line below: its owner and how many
    // attempts had failed. A failed read does not hold the takeover up.
    let before = inner
        .health
        .with_deadline(inner.store.run(run))
        .await
        .ok()
        .flatten();
    // runtime.md "남의 run은 조심해서 인계받는다": a lapsed lease only after a lease's length of
    // working calls; a run its owner handed over, by any process at its next sweep, so a rolling
    // deploy of young processes goes on. A row that could not be read
    // counts as lapsed.
    let handed_over = before.as_ref().is_some_and(|row| row.lease_handed_over);
    if !handed_over && !inner.health.healthy_for(inner.settings.healthy_for()) {
        return;
    }
    inner.freeze.pass().await;
    let sent = inner.clock.now();
    let taken = inner
        .health
        .with_deadline(inner.store.take_over(
            run,
            &inner.settings.worker.name,
            inner.settings.worker.lease_duration,
        ))
        .await;
    let record = match taken {
        Ok(Some(record)) => record,
        Ok(None) => return,
        Err(error) if error.code() == ErrorCode::StoreFailed => {
            // The takeover may have committed with its reply lost.
            if let Some(record) = adoptable(inner, run).await
                && before
                    .as_ref()
                    .is_some_and(|row| record.attempt == row.attempt.saturating_add(1))
            {
                record
            } else {
                tracing::warn!(%error, run = %run.run_id, "a run could not be taken over");
                return;
            }
        }
        Err(error) => {
            tracing::warn!(%error, run = %run.run_id, "a run could not be taken over");
            return;
        }
    };
    inner.queue.takeovers.fetch_add(1, Ordering::Relaxed);
    log_takeover(&record, before.as_ref());
    if inner.queue.is_closed() {
        // Shutdown began while the takeover was in flight: hand the run on.
        inner
            .lease
            .release(run, record.attempt, Release::HandOver)
            .await;
        return;
    }
    Box::pin(taken_over(inner, record, sent, place)).await;
}

/// One line at info for each run taken over: why is `handed over` when
/// the row before says its owner let it go (`lease_handed_over`, D23), `lease lapsed` otherwise.
fn log_takeover(record: &RunRecord, before: Option<&RunRecord>) {
    let previous_owner = before
        .and_then(|row| row.lease_owner.as_deref())
        .unwrap_or("unknown");
    let why = match before {
        Some(row) if row.lease_handed_over => "handed over",
        Some(_) => "lease lapsed",
        None => "unknown (the row before could not be read)",
    };
    tracing::info!(
        thread = %record.scope,
        run = %record.run_id,
        attempt = record.attempt,
        previous_owner,
        why,
        "run taken over"
    );
}

async fn taken_over(inner: &Arc<Inner>, record: RunRecord, sent: Instant, place: Reservation) {
    let run = record.run_ref();
    let key: Key = (run.clone(), record.attempt);
    let (signals, port) = own(inner, &record, sent);
    let author = plans::run_author(&record);
    let repair = match takeover::read(
        &StoreReads::new(inner.store.clone()),
        &*inner.translator,
        &record,
        &author,
        &inner.settings,
    )
    .await
    {
        Ok(repair) => repair,
        Err(error) if record.failed_attempts >= inner.settings.worker.max_attempts => {
            // The event history itself may be unreadable. Publish a terminal failure and
            // mark uncertain calls from their own durable rows without executing another body.
            tracing::error!(%error, run = %run.run_id, "the retry limit was reached with unreadable history");
            Box::pin(too_many_attempts(
                inner,
                &record,
                &port,
                &signals,
                Repair::default(),
                place,
            ))
            .await;
            return;
        }
        Err(error) => {
            // Its lease lapses, and a process whose store calls work takes it over.
            tracing::warn!(%error, run = %run.run_id, "a taken-over run could not be read; it stops here");
            lost(inner, &key);
            return;
        }
    };
    // Core O6: the takeovers that followed a lapse or a failure; hand-overs do not count.
    if record.failed_attempts >= inner.settings.worker.max_attempts {
        Box::pin(too_many_attempts(
            inner, &record, &port, &signals, repair, place,
        ))
        .await;
        return;
    }
    if write_repair(&port, &repair).await.is_err() {
        match signals.refusal() {
            Some(refusal) => {
                finish_refused(inner, &key, &port, &refusal, RefusedUsage::default(), place).await;
            }
            None => lost(inner, &key),
        }
        return;
    }
    let started_here = inner.queue.start_if_open(|bodies| {
        spawn_body(
            inner,
            bodies,
            record,
            Ownership::TakenOver(repair.output),
            signals,
            port,
            place,
        );
    });
    if !started_here {
        // Shutting down meanwhile: hand it on rather than start it.
        let _ = inner.writer.send(Command::Close(key.clone()));
        inner.lease.release(&run, key.1, Release::HandOver).await;
    }
}

/// The repair's fenced writes: the earlier attempts' model call rows, then one step with the
/// incomplete messages and the closing events.
async fn write_repair(port: &RunPort, repair: &Repair) -> std::result::Result<(), RunLost> {
    for finish in &repair.model_calls {
        port.finish_model_call(finish.clone()).await?;
    }
    if repair.writes_step() {
        for event in &repair.closing {
            port.emit(event.clone());
        }
        port.commit_step(StepWrite {
            messages: repair.messages.clone(),
            tool_calls: Vec::new(),
            events: Vec::new(),
            model_call: None,
        })
        .await?;
    }
    Ok(())
}

/// The run was taken on more often than `max_attempts`: it fails, with the repair and its
/// running calls set to `unknown`, in one finish (runtime.md "맡는 횟수에는 한도가 있다").
async fn too_many_attempts(
    inner: &Arc<Inner>,
    record: &RunRecord,
    port: &RunPort,
    signals: &RunSignals,
    repair: Repair,
    place: Reservation,
) {
    let run = record.run_ref();
    let key: Key = (run.clone(), record.attempt);
    // Every running call of the thread, whoever made it: one run of a thread runs at a time
    // (O2), so each is this run's doing.
    let running = if crate::invocation::private_scope(&run.scope) {
        // close_owed checks the full private call, including a running one.
        // Do not write a second update without its result or reason.
        Vec::new()
    } else {
        match within_store_deadline(
            inner.settings.worker.store_write_timeout,
            inner
                .store
                .tool_calls(&ToolCallQuery::new(&run.scope).statuses([ToolCallStatus::Running])),
        )
        .await
        {
            Ok(calls) => calls,
            Err(error) => {
                tracing::warn!(%error, run = %run.run_id, "a run's calls could not be read; it stops here");
                lost(inner, &key);
                return;
            }
        }
    };
    for finish in &repair.model_calls {
        if port.finish_model_call(finish.clone()).await.is_err() {
            lost(inner, &key);
            return;
        }
    }
    for event in &repair.closing {
        port.emit(event.clone());
    }
    let mut finish = RunFinish::new(RunStatus::Failed);
    finish.error = Some(Error::new(
        ErrorCode::TooManyAttempts,
        format!(
            "the run's owner failed {} times (its lease lapsed, or its body panicked), which reaches the limit of {}",
            record.failed_attempts, inner.settings.worker.max_attempts
        ),
    ));
    finish.messages = repair.messages;
    finish.tool_call_updates = running
        .into_iter()
        .map(|call| ToolCallUpdate {
            tool_call_id: call.tool_call_id,
            expect: vec![ToolCallStatus::Running],
            status: ToolCallStatus::Unknown,
            account: None,
            account_owner: None,
            target: None,
            error: None,
            result: None,
            allowed_by: None,
        })
        .collect();
    complete_finish(inner, port, &mut finish);
    if !close_owed(inner, &key, port, &mut finish).await {
        return;
    }
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, &key, finished, place).await,
        Err(RunLost) => match signals.refusal() {
            Some(refusal) => {
                finish_refused(inner, &key, port, &refusal, RefusedUsage::default(), place).await;
            }
            None => lost(inner, &key),
        },
    }
}

// ---- the sweep ----

/// One sweep (storage.md "주기적으로 찾는 것"): startable runs; takeovers (a lapsed lease only
/// when healthy); expired questions; pruning. Each find takes at most `SWEEP_LIMIT`, and the
/// starts at most the free places. Every carrier and reader is made by the transaction that
/// leaves its step owed (core C1, C3, X2, F3), so no sweep looks for runs owed.
pub(crate) async fn sweep(inner: &Arc<Inner>) {
    if inner.queue.is_killed() {
        return;
    }
    recover_starts(inner).await;
    sweep_startable(inner).await;
    sweep_takeovers(inner).await;
    sweep_expiry(inner).await;
    crate::team::sweep(inner).await;
    sweep_pruning(inner).await;
}

/// A start's reply may be lost when its caller disconnects. The sweep adopts a locally
/// committed attempt while its original lease is still safe. A still-queued request remains
/// available to the normal start path; another worker can always take an expired lease.
async fn recover_starts(inner: &Arc<Inner>) {
    let candidates: Vec<_> = inner.queue.starts().keys().cloned().collect();
    for run in candidates {
        let Some(_claim) = inner.queue.acquire(&run) else {
            continue;
        };
        // Inspect or discard an attempt only once its caller has let go. A slow
        // start may still commit, even after a lease duration from dispatch.
        let Some((attempt, sent)) = inner.queue.starts().get(&run).copied() else {
            continue;
        };
        if inner.clock.now().saturating_duration_since(sent) >= inner.settings.worker.lease_duration
        {
            inner.queue.starts().remove(&run);
            continue;
        }
        let Some(place) = inner.queue.reserve() else {
            continue;
        };
        if let Some(record) = adoptable(inner, &run).await
            && record.attempt == attempt
        {
            register_start(inner, &record, sent, place);
        }
        if inner.lease.holds(&run) || inner.queue.has_body(&run) {
            inner.queue.starts().remove(&run);
        }
    }
}

async fn sweep_startable(inner: &Arc<Inner>) {
    let free = inner.queue.free().min(SWEEP_LIMIT);
    if free == 0 || inner.queue.is_closed() {
        return;
    }
    inner.freeze.pass().await;
    let found = inner
        .health
        .with_deadline(inner.store.startable_runs(free))
        .await;
    match found {
        Ok(runs) => {
            for run in runs {
                if inner.queue.free() == 0 {
                    break;
                }
                if let Err(error) = try_start(inner, &run, None).await {
                    tracing::warn!(%error, run = %run.run_id, "a startable run could not be started");
                }
            }
        }
        Err(error) => tracing::warn!(%error, "startable runs could not be found"),
    }
}

async fn sweep_takeovers(inner: &Arc<Inner>) {
    let free = inner.queue.free().min(SWEEP_LIMIT);
    // The health rule is applied per run, from its row.
    if free == 0 || inner.queue.is_closed() {
        return;
    }
    inner.freeze.pass().await;
    let found = inner
        .health
        .with_deadline(inner.store.expired_leases(TAKEOVER_GRACE, free))
        .await;
    match found {
        Ok(runs) => {
            for run in runs {
                if inner.queue.free() == 0 {
                    break;
                }
                // Boxed: a takeover holds a whole run record and its snapshot.
                Box::pin(take_over(inner, &run)).await;
            }
        }
        Err(error) => tracing::warn!(%error, "expired leases could not be found"),
    }
}

async fn sweep_expiry(inner: &Arc<Inner>) {
    inner.freeze.pass().await;
    let found = inner
        .health
        .with_deadline(inner.store.expired_questions(SWEEP_LIMIT))
        .await;
    let expired = match found {
        Ok(expired) => expired,
        Err(error) => {
            tracing::warn!(%error, "expired questions could not be found");
            return;
        }
    };
    for (scope, question_id) in expired {
        inner.freeze.pass().await;
        // A committed expiry disappears from the next scan. Keep its reply so
        // the winning worker can stop the child even if the write is slow.
        match inner
            .health
            .record(inner.questions.expire(&scope, &question_id).await)
        {
            Ok(Some(expired)) => {
                // An expired sub-agent is asked to stop; its late result is dropped (subagents.md
                // "기한").
                if expired.question.kind == stonetread_core::QuestionKind::Subagent
                    && let Some(call) = &expired.question.tool_call_id
                {
                    let child =
                        crate::subagents::child_run_id(&scope, &expired.question.run_id, call);
                    crate::subagents::stop_child(inner, &child).await;
                }
                if let Some(continued) = expired.continued {
                    start_continued(inner, vec![continued]).await;
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, question = %question_id, "a question could not be expired");
            }
        }
    }
}

async fn sweep_pruning(inner: &Arc<Inner>) {
    inner.freeze.pass().await;
    let found = inner
        .health
        .with_deadline(inner.store.threads_to_prune(PRUNE_AGE, PRUNE_THREADS))
        .await;
    let threads = match found {
        Ok(threads) => threads,
        Err(error) => {
            tracing::warn!(%error, "threads to prune could not be found");
            return;
        }
    };
    for scope in threads {
        for _ in 0..PRUNE_CALLS_PER_THREAD {
            inner.freeze.pass().await;
            match inner
                .health
                .with_deadline(inner.store.prune_events(&scope, PRUNE_AGE, PRUNE_ROWS))
                .await
            {
                Ok(outcome) if outcome.more => {}
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(%error, thread = %scope, "events could not be pruned");
                    break;
                }
            }
        }
    }
}
