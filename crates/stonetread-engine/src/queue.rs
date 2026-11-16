//! `RunQueue`: queues runs and starts them one at a time per thread, finishes them, takes over
//! the runs whose owner died, and sweeps for what is owed (overview.md "`RunQueue`"; runtime.md
//! "run lifecycle: 누가 언제 도는가"; storage.md "주기적으로 찾는 것").

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use stonetread_core::{
    CancelTarget, Error, ErrorCode, NewRun, Release, RequestOutcome, Result, Role, RunFinish,
    RunFinished, RunId, RunQuery, RunRecord, RunRef, RunRequest, RunStartWrite, RunStatus,
    StartOutcome, StepWrite, StoredRunRequest, ThreadId, ThreadMoment, ToolCallQuery,
    ToolCallStatus, ToolCallUpdate,
};
use tokio::task::{AbortHandle, JoinError};
use tokio_util::task::TaskTracker;

use crate::body::{OwnedRun, Ownership, RunEnd, RunLost, RunSignals, StoreReads};
use crate::engine::{Inner, validate_messages};
use crate::handle::RunHandle;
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
    /// Runs started or being started here whose body has not ended.
    active: AtomicU32,
    /// Shutting down, or killed: nothing is started or taken over.
    closed: AtomicBool,
    killed: AtomicBool,
    bodies: Mutex<HashMap<RunRef, Running>>,
    supervisors: TaskTracker,
}

struct Running {
    /// The attempt the body works for (review E1).
    attempt: u32,
    body: AbortHandle,
    supervisor: Option<AbortHandle>,
}

impl RunQueue {
    pub(crate) fn new(max: u32) -> Self {
        Self {
            max,
            active: AtomicU32::new(0),
            closed: AtomicBool::new(false),
            killed: AtomicBool::new(false),
            bodies: Mutex::new(HashMap::new()),
            supervisors: TaskTracker::new(),
        }
    }

    fn bodies(&self) -> MutexGuard<'_, HashMap<RunRef, Running>> {
        self.bodies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a place for one more run, if there is one (api.md `max_concurrent_runs`).
    fn reserve(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        self.active
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |active| {
                (active < self.max).then_some(active + 1)
            })
            .is_ok()
    }

    fn unreserve(&self) {
        let _ = self
            .active
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |active| {
                active.checked_sub(1)
            });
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
        self.closed.store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn mark_killed(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.close();
    }

    /// Waits for every body and what follows it (its finish), until `deadline`. False: some
    /// had not ended.
    pub(crate) async fn wait_bodies(&self, deadline: tokio::time::Instant) -> bool {
        self.supervisors.close();
        let ended = tokio::time::timeout_at(deadline, self.supervisors.wait())
            .await
            .is_ok();
        self.supervisors.reopen();
        ended
    }

    /// Whether a body of the run, in any attempt, still runs here (review E1).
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
            if let Some(supervisor) = &running.supervisor {
                supervisor.abort();
            }
        }
    }

    /// The process dies: bodies and their supervisors stop where they are.
    #[cfg(feature = "testing")]
    pub(crate) fn abort_all(&self) {
        for running in self.bodies().values() {
            running.body.abort();
            if let Some(supervisor) = &running.supervisor {
                supervisor.abort();
            }
        }
    }
}

// ---- requests ----

/// api.md `run`: stores the request (or lets a queued run take it), and starts the run here
/// when it can start now. Returns at once (runtime.md "연결과 따로 산다").
pub(crate) async fn request(inner: &Arc<Inner>, request: RunRequest) -> Result<RunHandle> {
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
    // The run row keeps the requester's id only; the display name travels in the stored request.
    let requested_by_name = requested_by
        .as_ref()
        .and_then(|author| author.display_name().map(str::to_owned));
    let new = NewRun {
        thread_id: request.thread_id.clone(),
        run_id_given: request.run_id.is_some(),
        run_id: request.run_id.clone().unwrap_or_else(RunId::generate),
        agent: request.agent.clone(),
        requested_by,
        messages: request.messages,
        request: StoredRunRequest {
            client_tools: request.client_tools,
            skills: request.skills,
            output_speed: request.output_speed,
            requested_by_name,
        },
        starts_after: request.starts_after,
    };
    let plan = |moment: &ThreadMoment| inner.translator.news(moment);
    let requested = inner.store.request_run(new, &plan).await?;
    let mut record = requested.run;
    if requested.how == RequestOutcome::Existing && record.status == RunStatus::Merged {
        // The id names a request a queued run took (core R4): the handle is that run's, as the
        // first call returned it.
        record = follow_merged(inner, record).await?;
    }
    if record.status == RunStatus::Queued {
        match try_start(inner, &record.run_ref(), Some(record.clone())).await {
            Ok(Some(started)) => record = started,
            Ok(None) => {}
            // The request is stored; the sweep starts the run (no retry outside a run).
            Err(error) => tracing::warn!(%error, "a requested run could not be started now"),
        }
    }
    Ok(RunHandle::new(inner, &record))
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
            thread_id: record.thread_id.clone(),
            run_id: into,
        };
        record = inner
            .store
            .run(&run)
            .await?
            .ok_or_else(|| Error::run_not_found(&run.thread_id, &run.run_id))?;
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
pub(crate) async fn try_start(
    inner: &Arc<Inner>,
    run: &RunRef,
    record: Option<RunRecord>,
) -> Result<Option<RunRecord>> {
    if !inner.queue.reserve() {
        return Ok(None);
    }
    let started = start_reserved(inner, run, record).await;
    if !matches!(started, Ok(Some(_))) {
        inner.queue.unreserve();
    }
    started
}

async fn start_reserved(
    inner: &Arc<Inner>,
    run: &RunRef,
    record: Option<RunRecord>,
) -> Result<Option<RunRecord>> {
    let record = if let Some(record) = record {
        record
    } else {
        inner.freeze.pass().await;
        match inner.health.record(inner.store.run(run).await)? {
            Some(record) => record,
            None => return Ok(None),
        }
    };
    if record.status != RunStatus::Queued {
        return Ok(None);
    }
    let start = RunStartWrite {
        lease_owner: inner.settings.worker_name.clone(),
        lease_duration: inner.settings.lease_duration,
        run_started: plans::run_started(&*inner.translator, &record),
    };
    inner.freeze.pass().await;
    // The lease is counted from before the call (runtime.md "run을 맡은 쪽도 자기 기한을 본다").
    let sent = inner.clock.now();
    let started = match inner.health.record(inner.store.start_run(run, start).await) {
        Ok(StartOutcome::Started(record)) => record,
        Ok(StartOutcome::NotStartable(_)) => return Ok(None),
        Err(error) if error.code() == ErrorCode::StoreFailed => {
            // The start may have committed with its reply lost (review E9, 7A.72).
            match adoptable(inner, run).await {
                Some(record) => record,
                None => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    if inner.queue.is_closed() {
        // Shutdown began while the start was in flight: hand the run on (review E3).
        inner
            .lease
            .release(run, started.attempt, Release::HandOver)
            .await;
        return Ok(None);
    }
    begin(inner, started.clone(), Ownership::Started, sent);
    Ok(Some(started))
}

/// After a start or takeover whose reply was lost: the row, when this call made it this
/// engine's: `running`, leased to this engine, with no body here and a lease that is live by the
/// store's clock (an expired one is a stale lease of an earlier process with the same name).
async fn adoptable(inner: &Arc<Inner>, run: &RunRef) -> Option<RunRecord> {
    let record = inner.health.record(inner.store.run(run).await).ok()??;
    let now = inner.health.record(inner.store.now().await).ok()?;
    let ours = record.status == RunStatus::Running
        && record.lease_owner.as_deref() == Some(inner.settings.worker_name.as_str())
        && record.lease_until.is_some_and(|until| until > now)
        && !inner.queue.has_body(run)
        && !inner.lease.holds(run);
    ours.then_some(record)
}

/// The attempt is this process's: hold its lease, open its writer slot (keyed by run and
/// attempt, review E1).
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
    (signals, RunPort::new(key, inner.writer.clone()))
}

fn begin(inner: &Arc<Inner>, record: RunRecord, ownership: Ownership, sent: Instant) {
    let (signals, port) = own(inner, &record, sent);
    spawn_body(inner, record, ownership, signals, port);
}

/// Runs the body on its own task, and what follows its end on a supervising one.
fn spawn_body(
    inner: &Arc<Inner>,
    record: RunRecord,
    ownership: Ownership,
    signals: RunSignals,
    port: RunPort,
) {
    let run = record.run_ref();
    let attempt = record.attempt;
    if record.cancel_requested_at.is_some() {
        // A stop asked before this process took the run on.
        signals.fire_cancel();
    }
    // The body reads the requester with its display name (7A.87).
    let mut record = record;
    record.requested_by = plans::requester(&record);
    let owned = OwnedRun {
        record,
        ownership,
        port: port.clone(),
        signals: signals.clone(),
        settings: inner.settings.clone(),
        store: StoreReads::new(inner.store.clone()),
    };
    let body = tokio::spawn(inner.body.run(owned));
    let abort = body.abort_handle();
    // Held across the spawn, so the supervisor forgets the body only after it is recorded.
    let mut bodies = inner.queue.bodies();
    let supervising = inner.clone();
    let key: Key = (run.clone(), attempt);
    let supervisor = inner.queue.supervisors.spawn(async move {
        let end = body.await;
        {
            // Only its own attempt's entry (review E1).
            let mut bodies = supervising.queue.bodies();
            if bodies
                .get(&key.0)
                .is_some_and(|running| running.attempt == key.1)
            {
                bodies.remove(&key.0);
            }
        }
        ended(&supervising, &key, &port, &signals, end).await;
    });
    bodies.insert(
        run,
        Running {
            attempt,
            body: abort,
            supervisor: Some(supervisor.abort_handle()),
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
) {
    if end.is_ok()
        && let Some(refusal) = signals.refusal()
    {
        // A write was refused while the body worked: whatever the body says, the run ends
        // failed (writer rule 4).
        finish_refused(inner, key, port, &refusal).await;
        return;
    }
    match end {
        Ok(RunEnd::Finished(finish)) => finish_run(inner, key, port, signals, finish).await,
        Ok(RunEnd::Released) => {
            // Shutdown: what was emitted goes out, then the lease is let go.
            port.hurry();
            let _ = port.drained().await;
            let _ = inner.writer.send(Command::Close(key.clone()));
            inner.lease.release(&key.0, key.1, Release::HandOver).await;
            inner.queue.unreserve();
            inner.notify();
        }
        Ok(RunEnd::Lost) => {
            // A body that gives up for its own lease (`may_start_work`) says so here; a loss the
            // writer or the lease found was logged when it fired (7A.100).
            signals.tell_lost(&key.0, key.1, "the lease ran out on this process");
            lost(inner, key);
        }
        Err(error) if error.is_panic() => {
            // runtime.md "run을 돌리던 코드가 panic하면 그 run의 담당을 바로 내려놓는다".
            tracing::error!(run = %key.0.run_id, "a run's body panicked; its run is let go");
            let _ = inner.writer.send(Command::Close(key.clone()));
            inner
                .lease
                .release(&key.0, key.1, Release::AfterFailure)
                .await;
            inner.queue.unreserve();
            inner.notify();
        }
        // Aborted by shutdown or by the process's death: what follows is theirs.
        Err(_) => {
            inner.queue.unreserve();
        }
    }
}

/// The attempt is over here without a finish: only its own slot, lease entry and place
/// (review E1).
fn lost(inner: &Arc<Inner>, key: &Key) {
    let _ = inner.writer.send(Command::Close(key.clone()));
    inner.lease.drop_run(&key.0, key.1);
    inner.queue.unreserve();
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
) {
    if finish.status == RunStatus::Cancelled || signals.is_cancelled() {
        // runtime.md "중지": "아직 나가지 않은 글을 바로 내보내고". A stop that comes while the
        // finish waits hurries it too (the signal's hook), and an `Interrupted` finish is then
        // written as `Cancelled` by the writer (review E2).
        port.hurry();
    }
    complete_finish(inner, &mut finish);
    close_owed(inner, key, port, &mut finish).await;
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, key, finished).await,
        Err(RunLost) => match signals.refusal() {
            Some(refusal) => finish_refused(inner, key, port, &refusal).await,
            None => lost(inner, key),
        },
    }
}

/// A write of the run was refused with a code other than `STORE_FAILED`: the framework's own
/// mistake. The run ends at once, failed with `INTERNAL`, through the normal finish (terminal
/// event, observers). If that finish is refused too, the writer has lost the run here and its
/// lease lapses (the lead's ruling on the phase 3 report).
async fn finish_refused(inner: &Arc<Inner>, key: &Key, port: &RunPort, refusal: &Error) {
    let mut finish = RunFinish::new(RunStatus::Failed);
    finish.error = Some(Error::internal(format!(
        "a write was refused: {}: {}",
        refusal.code().as_str(),
        refusal.message()
    )));
    complete_finish(inner, &mut finish);
    close_owed(inner, key, port, &mut finish).await;
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, key, finished).await,
        Err(RunLost) => lost(inner, key),
    }
}

/// A carrier that fails leaves nothing in limbo (dogfooding D10, 7A.97): at a `Failed` finish of
/// a run that continues an asking run, the agent's calls still `approved` without a result whose
/// answering question's run is that asking run are closed in the same finish. By C4 no other
/// carrier is queued for it, so this one was the last. A read that fails leaves them as they are
/// (logged): the finish itself is written all the same.
async fn close_owed(inner: &Arc<Inner>, key: &Key, port: &RunPort, finish: &mut RunFinish) {
    if finish.status != RunStatus::Failed {
        return;
    }
    let code = finish
        .error
        .as_ref()
        .map_or(ErrorCode::Internal, Error::code);
    match owed_closings(inner, &key.0, code).await {
        Ok(closings) => {
            for (update, event) in closings {
                port.emit(event);
                finish.tool_call_updates.push(update);
            }
        }
        Err(error) => {
            tracing::warn!(%error, run = %key.0.run_id, "the approved calls a failed carrier owed could not be read; they stay approved");
        }
    }
}

/// The closings of [`close_owed`]: each call's update with its result, and its `ToolResult`
/// event.
async fn owed_closings(
    inner: &Arc<Inner>,
    run: &RunRef,
    code: ErrorCode,
) -> Result<Vec<(ToolCallUpdate, stonetread_core::RunEvent)>> {
    let Some(record) = inner.store.run(run).await? else {
        return Ok(Vec::new());
    };
    let Some(asking) = record.continues.clone() else {
        return Ok(Vec::new());
    };
    let calls = inner
        .store
        .tool_calls(
            &ToolCallQuery::new(&run.thread_id)
                .agent(record.agent.clone())
                .statuses([ToolCallStatus::Approved])
                .without_result(),
        )
        .await?;
    let author = plans::run_author(&record);
    let mut closings = Vec::new();
    for call in calls {
        let questions = inner
            .store
            .questions(
                &stonetread_core::QuestionQuery::new(&run.thread_id)
                    .tool_call(call.tool_call_id.clone()),
            )
            .await?;
        let Some(question) = questions
            .iter()
            .filter(|question| question.status == stonetread_core::QuestionStatus::Answered)
            .max_by_key(|question| question.answered_at)
        else {
            continue;
        };
        if question.run_id != asking {
            continue;
        }
        let (status, content, error) = if crate::tools::is_waiting_ask_user(question) {
            // Its answer is its result, as the carrier would have written it; nothing runs.
            let answer = crate::tools::stored_answer(question)
                .map_err(|_| Error::internal("an answer that does not read back"))?;
            let content = match answer.kind {
                stonetread_core::AnswerKind::Reply(serde_json::Value::String(text)) => text,
                stonetread_core::AnswerKind::Reply(value) => value.to_string(),
                _ => String::new(),
            };
            (ToolCallStatus::Succeeded, content, None)
        } else if call.started_at.is_some() {
            // An approved retry of a call that had started once.
            let why = format!("the run that was to do it failed before it started ({code})");
            let sent = call.runs_on == stonetread_core::RunsOn::Toolset;
            (
                ToolCallStatus::Unknown,
                crate::sentences::unknown_not_again(sent, &why),
                None,
            )
        } else {
            (
                ToolCallStatus::Failed,
                crate::sentences::approved_not_run(code),
                Some(code.as_str().to_owned()),
            )
        };
        let message = stonetread_core::Message::tool(call.tool_call_id.clone(), content.clone())
            .id(stonetread_core::MessageId::generate())
            .author(author.clone());
        let event = stonetread_core::RunEvent::ToolResult {
            message: message.id.clone(),
            call: call.tool_call_id.clone(),
            content,
        };
        closings.push((
            ToolCallUpdate {
                tool_call_id: call.tool_call_id,
                expect: vec![ToolCallStatus::Approved],
                status,
                account: None,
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
fn complete_finish(inner: &Arc<Inner>, finish: &mut RunFinish) {
    if finish.status == RunStatus::Failed && finish.error.is_none() {
        // A body that fails gives its error; without one, the row and the terminal event say
        // the same thing (see the report's open questions).
        finish.error = Some(Error::internal(plans::failed_without_error()));
    }
    finish.observers = inner.observers.names();
    finish.observer_hold = OBSERVER_HOLD;
    finish.client_tool_timeout = inner.settings.client_tool_timeout;
}

/// After a finish written here: the run is let go, local waiters are woken, the observers are
/// told without being waited for, and the thread's next queued run is started (runtime.md
/// "끝"; storage.md "다음 run은 observer를 기다리지 않는다").
async fn after_finish(inner: &Arc<Inner>, key: &Key, finished: RunFinished) {
    let run = key.0.clone();
    inner.lease.drop_run(&run, key.1);
    inner.queue.unreserve();
    // The status the store wrote, which is `Cancelled` also when a stop that crossed engines
    // reached the finish's own transaction (core F1, 7B.G10). After a cancelled finish the stop
    // is applied once more: a question a tool posted during the stop's grace is closed by it
    // (7A.86, review L11); with nothing left open it writes nothing.
    let stopped = finished.run.status == RunStatus::Cancelled;
    if stopped && let Err(error) = inner.questions.cancel(CancelTarget::Run(run.clone())).await {
        tracing::warn!(%error, run = %run.run_id, "a stop could not be applied again after the finish");
    }
    inner.notify();
    inner.observers.deliver_finished(&run);
    start_next(inner, &run.thread_id, finished.queued).await;
}

/// The thread's queued runs, those that carry a step on first, then the oldest, until one
/// starts or this process is full (runtime.md "어느 줄 선 run이 시작하는가").
async fn start_next(inner: &Arc<Inner>, thread_id: &ThreadId, mut queued: Vec<RunRecord>) {
    match inner
        .store
        .runs(&RunQuery::new(thread_id).statuses([RunStatus::Queued]))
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
            // Brief 7A.51: a run purged since it was read, or a call that failed, does not stop
            // the others from being tried.
            Err(error) => tracing::warn!(%error, "a queued run could not be started"),
        }
    }
}

// ---- takeover ----

/// Takes over a run whose lease passed, repairs its output, and runs its body here
/// (runtime.md "담당과 인계").
async fn take_over(inner: &Arc<Inner>, run: &RunRef) {
    // A run this process holds, or still has a body of in any attempt, is never taken over by
    // it (review E1).
    if inner.lease.holds(run) || inner.queue.has_body(run) || !inner.queue.reserve() {
        return;
    }
    inner.freeze.pass().await;
    // The row before, for the log line below (dogfooding D4, 7A.95): its owner and how many
    // attempts had failed. A failed read does not hold the takeover up.
    let before = inner
        .health
        .record(inner.store.run(run).await)
        .ok()
        .flatten();
    // runtime.md "남의 run은 조심해서 인계받는다": a lapsed lease only after a lease's length of
    // working calls; a run its owner handed over, by any process at its next sweep, so a rolling
    // deploy of young processes goes on (dogfooding D23, 7A.98). A row that could not be read
    // counts as lapsed.
    let handed_over = before.as_ref().is_some_and(|row| row.lease_handed_over);
    if !handed_over && !inner.health.healthy_for(inner.settings.healthy_for()) {
        inner.queue.unreserve();
        return;
    }
    inner.freeze.pass().await;
    let sent = inner.clock.now();
    let taken = inner.health.record(
        inner
            .store
            .take_over(
                run,
                &inner.settings.worker_name,
                inner.settings.lease_duration,
            )
            .await,
    );
    let record = match taken {
        Ok(Some(record)) => record,
        Ok(None) => {
            inner.queue.unreserve();
            return;
        }
        Err(error) if error.code() == ErrorCode::StoreFailed => {
            // The takeover may have committed with its reply lost (review E9).
            if let Some(record) = adoptable(inner, run).await {
                record
            } else {
                inner.queue.unreserve();
                tracing::warn!(%error, run = %run.run_id, "a run could not be taken over");
                return;
            }
        }
        Err(error) => {
            inner.queue.unreserve();
            tracing::warn!(%error, run = %run.run_id, "a run could not be taken over");
            return;
        }
    };
    log_takeover(&record, before.as_ref());
    if inner.queue.is_closed() {
        // Shutdown began while the takeover was in flight: hand the run on (review E3).
        inner
            .lease
            .release(run, record.attempt, Release::HandOver)
            .await;
        inner.queue.unreserve();
        return;
    }
    taken_over(inner, record, sent).await;
}

/// One line at info for each run taken over (dogfooding D4, 7A.95): why is `handed over` when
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
        thread = %record.thread_id,
        run = %record.run_id,
        attempt = record.attempt,
        previous_owner,
        why,
        "run taken over"
    );
}

async fn taken_over(inner: &Arc<Inner>, record: RunRecord, sent: Instant) {
    let run = record.run_ref();
    let key: Key = (run.clone(), record.attempt);
    let (signals, port) = own(inner, &record, sent);
    let author = plans::run_author(&record);
    let repair = match takeover::read(&*inner.store, &*inner.translator, &record, &author).await {
        Ok(repair) => repair,
        Err(error) => {
            // Its lease lapses, and a process whose store calls work takes it over.
            tracing::warn!(%error, run = %run.run_id, "a taken-over run could not be read; it stops here");
            lost(inner, &key);
            return;
        }
    };
    // Core O6: the takeovers that followed a lapse or a failure; hand-overs do not count
    // (7A.79).
    if record.failed_attempts >= inner.settings.max_attempts {
        too_many_attempts(inner, &record, &port, &signals, repair).await;
        return;
    }
    if write_repair(&port, &repair).await.is_err() {
        match signals.refusal() {
            Some(refusal) => finish_refused(inner, &key, &port, &refusal).await,
            None => lost(inner, &key),
        }
        return;
    }
    if inner.queue.is_closed() {
        // Shutting down meanwhile: hand it on rather than start it.
        let _ = inner.writer.send(Command::Close(key.clone()));
        inner.lease.release(&run, key.1, Release::HandOver).await;
        inner.queue.unreserve();
        return;
    }
    spawn_body(
        inner,
        record,
        Ownership::TakenOver(repair.output),
        signals,
        port,
    );
}

/// The repair's fenced writes: the earlier attempts' model call rows, then one step with the
/// incomplete messages and the closing events (brief 7A.47).
async fn write_repair(port: &RunPort, repair: &Repair) -> std::result::Result<(), RunLost> {
    for finish in &repair.model_calls {
        port.finish_model_call(finish.clone()).await?;
    }
    if repair.writes_step() {
        for event in &repair.closing {
            port.emit(event.clone());
        }
        port.write_step(StepWrite {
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
) {
    let run = record.run_ref();
    let key: Key = (run.clone(), record.attempt);
    // Every running call of the thread, whoever made it: one run of a thread runs at a time
    // (O2), so each is this run's doing (review E7, 7A.68).
    let running = match inner
        .store
        .tool_calls(&ToolCallQuery::new(&run.thread_id).statuses([ToolCallStatus::Running]))
        .await
    {
        Ok(calls) => calls,
        Err(error) => {
            tracing::warn!(%error, run = %run.run_id, "a run's calls could not be read; it stops here");
            lost(inner, &key);
            return;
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
            record.failed_attempts, inner.settings.max_attempts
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
            error: None,
            result: None,
            allowed_by: None,
        })
        .collect();
    complete_finish(inner, &mut finish);
    close_owed(inner, &key, port, &mut finish).await;
    match port.finish(finish).await {
        Ok(finished) => after_finish(inner, &key, finished).await,
        Err(RunLost) => match signals.refusal() {
            Some(refusal) => finish_refused(inner, &key, port, &refusal).await,
            None => lost(inner, &key),
        },
    }
}

// ---- the sweep ----

/// One sweep (storage.md "주기적으로 찾는 것"): startable runs; takeovers, only when healthy;
/// runs owed; expired questions; pruning. Each find takes at most `SWEEP_LIMIT`, and the starts
/// at most the free places.
pub(crate) async fn sweep(inner: &Arc<Inner>) {
    if inner.queue.is_killed() {
        return;
    }
    sweep_startable(inner).await;
    sweep_takeovers(inner).await;
    sweep_continuations(inner).await;
    sweep_expiry(inner).await;
    sweep_pruning(inner).await;
}

async fn sweep_startable(inner: &Arc<Inner>) {
    let free = inner.queue.free().min(SWEEP_LIMIT);
    if free == 0 || inner.queue.is_closed() {
        return;
    }
    inner.freeze.pass().await;
    let found = inner.health.record(inner.store.startable_runs(free).await);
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
    // The health rule is applied per run, from its row (dogfooding D23, 7A.98).
    if free == 0 || inner.queue.is_closed() {
        return;
    }
    inner.freeze.pass().await;
    let found = inner
        .health
        .record(inner.store.expired_leases(TAKEOVER_GRACE, free).await);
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

async fn sweep_continuations(inner: &Arc<Inner>) {
    inner.freeze.pass().await;
    let made = inner
        .health
        .record(inner.store.queue_continuations(SWEEP_LIMIT).await);
    match made {
        Ok(runs) => {
            start_continued(inner, runs).await;
        }
        Err(error) => tracing::warn!(%error, "runs owed could not be queued"),
    }
}

async fn sweep_expiry(inner: &Arc<Inner>) {
    inner.freeze.pass().await;
    let found = inner
        .health
        .record(inner.store.expired_questions(SWEEP_LIMIT).await);
    let expired = match found {
        Ok(expired) => expired,
        Err(error) => {
            tracing::warn!(%error, "expired questions could not be found");
            return;
        }
    };
    for (thread_id, question_id) in expired {
        inner.freeze.pass().await;
        match inner
            .health
            .record(inner.questions.expire(&thread_id, &question_id).await)
        {
            Ok(Some(expired)) => {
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
        .record(inner.store.threads_to_prune(PRUNE_AGE, PRUNE_THREADS).await);
    let threads = match found {
        Ok(threads) => threads,
        Err(error) => {
            tracing::warn!(%error, "threads to prune could not be found");
            return;
        }
    };
    for thread_id in threads {
        for _ in 0..PRUNE_CALLS_PER_THREAD {
            inner.freeze.pass().await;
            match inner.health.record(
                inner
                    .store
                    .prune_events(&thread_id, PRUNE_AGE, PRUNE_ROWS)
                    .await,
            ) {
                Ok(outcome) if outcome.more => {}
                Ok(_) => break,
                Err(error) => {
                    tracing::warn!(%error, thread = %thread_id, "events could not be pruned");
                    break;
                }
            }
        }
    }
}
