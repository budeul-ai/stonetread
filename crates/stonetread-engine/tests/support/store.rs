//! `TestStore` forwards to an underlying store and records every call. It can fail or hold
//! the next call to a method. Each engine has its own instance, so faults stay local.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use stonetread_core::*;
use time::UtcDateTime;

use super::hold::Hold;

/// What to do to a call.
#[derive(Clone)]
pub enum Fault {
    /// Simulate an unexpected failure in a store adapter.
    Panic,
    /// Fail before the call reaches the store.
    Before,
    /// Make the call, then report `STORE_FAILED` (a lost reply).
    AfterCommit,
    /// Hold the response after the underlying store committed.
    HoldReply(Hold),
    /// Hold the call until the hold is released, then make it.
    Hold(Hold),
    /// Hold the call until released, make it, then report `STORE_FAILED` (a lost reply).
    HoldThenLose(Hold),
    /// Refuse the call with this code, as a store refuses a write it finds wrong.
    Refuse(ErrorCode),
    /// Hold the call until released, then refuse it with this code without making it.
    HoldThenRefuse(Hold, ErrorCode),
}

/// One recorded call.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: &'static str,
    /// The run a run's method names; for `flush_events`, every batch's run with its fence.
    pub runs: Vec<(RunRef, Option<Fence>)>,
    pub roles: Vec<Role>,
    pub ok: bool,
    pub started: Instant,
    pub ended: Instant,
    /// For `finish_run`: how many events it was given.
    pub events: usize,
}

#[derive(Default)]
struct Faults {
    next: HashMap<&'static str, VecDeque<Fault>>,
    always: HashMap<&'static str, Fault>,
    /// A fault met after this many calls have passed.
    later: HashMap<&'static str, (usize, Fault)>,
}

pub struct TestStore {
    inner: Arc<dyn Store>,
    calls: Mutex<Vec<Call>>,
    inputs: Mutex<Vec<InputOutcome>>,
    /// Context reads as (exclusive sequence cursor, returned rows).
    context_reads: Mutex<Vec<(u64, usize)>>,
    faults: Mutex<Faults>,
    in_flight: Mutex<HashMap<RunRef, usize>>,
    overlaps: Mutex<Vec<RunRef>>,
    /// Answered questions read back with an answer that is not an answer's stored form.
    corrupt_answers: Mutex<bool>,
    legacy_questions: Mutex<bool>,
    /// How every `release_run` that has come back let go, in order.
    releases: Mutex<Vec<Release>>,
    /// The error text of every `observer_failed`, in order.
    observer_errors: Mutex<Vec<String>>,
    /// Of every `post_question`: whether it carried a call's result, and its card's id.
    posts: Mutex<Vec<(bool, stonetread_core::MessageId)>>,
}

/// Any method, for `fail_next`.
pub const ANY: &str = "*";

impl TestStore {
    pub fn new(inner: Arc<dyn Store>) -> Self {
        Self {
            inner,
            calls: Mutex::new(Vec::new()),
            inputs: Mutex::new(Vec::new()),
            context_reads: Mutex::new(Vec::new()),
            faults: Mutex::new(Faults::default()),
            in_flight: Mutex::new(HashMap::new()),
            overlaps: Mutex::new(Vec::new()),
            corrupt_answers: Mutex::new(false),
            legacy_questions: Mutex::new(false),
            releases: Mutex::new(Vec::new()),
            observer_errors: Mutex::new(Vec::new()),
            posts: Mutex::new(Vec::new()),
        }
    }

    /// Of every `post_question`: whether it carried a call's result, and its card's id.
    pub fn posts(&self) -> Vec<(bool, stonetread_core::MessageId)> {
        self.posts.lock().unwrap().clone()
    }

    pub fn observer_errors(&self) -> Vec<String> {
        self.observer_errors.lock().unwrap().clone()
    }

    /// How every `release_run` that has come back let go, in order.
    pub fn releases(&self) -> Vec<Release> {
        self.releases.lock().unwrap().clone()
    }

    /// From now on, answered questions read back with an answer no `Answer::from_stored` reads.
    pub fn corrupt_answers(&self) {
        *self.corrupt_answers.lock().unwrap() = true;
    }

    /// Simulate a worker that persisted gate questions before Rust saved a fingerprint.
    pub fn write_legacy_questions(&self, legacy: bool) {
        *self.legacy_questions.lock().unwrap() = legacy;
    }

    /// The next call of `method` (or of any method, with [`ANY`]) meets `fault`.
    pub fn fault_next(&self, method: &'static str, fault: Fault) {
        self.faults
            .lock()
            .unwrap()
            .next
            .entry(method)
            .or_default()
            .push_back(fault);
    }

    /// The call of `method` after `pass` calls have gone through meets `fault`.
    pub fn fault_later(&self, method: &'static str, pass: usize, fault: Fault) {
        self.faults
            .lock()
            .unwrap()
            .later
            .insert(method, (pass, fault));
    }

    /// What every `record_input` that succeeded returned, in order.
    pub fn inputs(&self) -> Vec<InputOutcome> {
        self.inputs.lock().unwrap().clone()
    }

    /// Every call of `method` meets `fault` until [`heal`](Self::heal).
    pub fn fault_always(&self, method: &'static str, fault: Fault) {
        self.faults.lock().unwrap().always.insert(method, fault);
    }

    pub fn heal(&self) {
        let mut faults = self.faults.lock().unwrap();
        faults.next.clear();
        faults.always.clear();
        faults.later.clear();
    }

    /// Holds the next call of `method` and returns the hold.
    pub fn hold_next(&self, method: &'static str) -> Hold {
        let hold = Hold::new();
        self.fault_next(method, Fault::Hold(hold.clone()));
        hold
    }

    fn take_fault(&self, method: &'static str) -> Option<Fault> {
        let mut faults = self.faults.lock().unwrap();
        if let Some(fault) = faults.always.get(method) {
            return Some(fault.clone());
        }
        if let Some((pass, _)) = faults.later.get_mut(method) {
            if *pass == 0 {
                return faults.later.remove(method).map(|(_, fault)| fault);
            }
            *pass -= 1;
        }
        for key in [method, ANY] {
            if let Some(fault) = faults.next.get_mut(key).and_then(VecDeque::pop_front) {
                return Some(fault);
            }
        }
        None
    }

    pub fn context_reads(&self) -> Vec<(u64, usize)> {
        self.context_reads.lock().unwrap().clone()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    pub fn calls_of(&self, method: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == method)
            .collect()
    }

    pub fn count(&self, method: &str) -> usize {
        self.calls_of(method).len()
    }

    pub fn forget(&self) {
        self.calls.lock().unwrap().clear();
    }

    /// The fences of every fenced call made for `run`, in order.
    pub fn fences(&self, run: &RunRef) -> Vec<(&'static str, Fence)> {
        self.calls()
            .into_iter()
            .flat_map(|call| {
                call.runs
                    .iter()
                    .filter(|(called, fence)| called == run && fence.is_some())
                    .map(|(_, fence)| (call.method, fence.unwrap()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The runs that had two calls in flight at once.
    pub fn overlaps(&self) -> Vec<RunRef> {
        self.overlaps.lock().unwrap().clone()
    }

    async fn call<T>(
        &self,
        method: &'static str,
        runs: Vec<(RunRef, Option<Fence>)>,
        roles: Vec<Role>,
        events: usize,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let started = Instant::now();
        let fault = self.take_fault(method);
        {
            let mut in_flight = self.in_flight.lock().unwrap();
            for (run, fence) in &runs {
                if fence.is_none() {
                    continue;
                }
                let count = in_flight.entry(run.clone()).or_default();
                if *count > 0 {
                    self.overlaps.lock().unwrap().push(run.clone());
                }
                *count += 1;
            }
        }
        let result = match fault {
            Some(Fault::Panic) => panic!("test store stopped during {method}"),
            Some(Fault::Before) => Err(Error::store(format!("{method}: failed before the store"))),
            Some(Fault::Refuse(code)) => {
                Err(Error::new(code, format!("{method}: refused by the test")))
            }
            Some(Fault::AfterCommit) => future
                .await
                .and_then(|_| Err(Error::store(format!("{method}: the reply was lost")))),
            Some(Fault::HoldReply(hold)) => {
                let reply = future.await;
                hold.wait().await;
                reply
            }
            Some(Fault::Hold(hold)) => {
                hold.wait().await;
                future.await
            }
            Some(Fault::HoldThenRefuse(hold, code)) => {
                hold.wait().await;
                Err(Error::new(code, format!("{method}: refused by the test")))
            }
            Some(Fault::HoldThenLose(hold)) => {
                hold.wait().await;
                future
                    .await
                    .and_then(|_| Err(Error::store(format!("{method}: the reply was lost"))))
            }
            None => future.await,
        };
        {
            let mut in_flight = self.in_flight.lock().unwrap();
            for (run, fence) in &runs {
                if fence.is_some()
                    && let Some(count) = in_flight.get_mut(run)
                {
                    *count -= 1;
                }
            }
        }
        self.calls.lock().unwrap().push(Call {
            method,
            runs,
            roles,
            ok: result.is_ok(),
            started,
            ended: Instant::now(),
            events,
        });
        result
    }
}

fn of(run: &RunRef) -> Vec<(RunRef, Option<Fence>)> {
    vec![(run.clone(), None)]
}

fn fenced(run: &RunRef, fence: Fence) -> Vec<(RunRef, Option<Fence>)> {
    vec![(run.clone(), Some(fence))]
}

impl TestStore {
    fn teams_backend(&self) -> &dyn TeamStore {
        self.inner
            .team_store()
            .expect("team operations are enabled")
    }
}

impl TeamStore for TestStore {
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>> {
        Box::pin(self.call("team", vec![], vec![], 0, self.teams_backend().team(root)))
    }

    fn teams<'a>(
        &'a self,
        thread: Option<&'a ThreadId>,
        after: &'a str,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        self.teams_backend().teams(thread, after, limit)
    }

    fn save_team_checked<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a RunId, u32)>,
    ) -> StoreFuture<'a, bool> {
        self.teams_backend()
            .save_team_checked(record, news, plan, origin)
    }

    fn save_team_for_run<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        self.teams_backend()
            .save_team_for_run(record, news, plan, origin)
    }

    fn save_team_with_message<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        message: Option<TeamMessage<'a>>,
    ) -> StoreFuture<'a, bool> {
        self.teams_backend()
            .save_team_with_message(record, news, plan, message)
    }

    fn admit_team_run<'a>(
        &'a self,
        request: NewRun,
        version: u64,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<RunRequested>> {
        self.teams_backend().admit_team_run(request, version, plan)
    }
}

impl Store for TestStore {
    fn team_store(&self) -> Option<&dyn TeamStore> {
        self.inner.team_store().map(|_| self as &dyn TeamStore)
    }
    fn now(&self) -> StoreFuture<'_, UtcDateTime> {
        Box::pin(self.call("now", vec![], vec![], 0, self.inner.now()))
    }
    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(self.call(
            "request_run",
            vec![],
            vec![],
            0,
            self.inner.request_run(request, plan),
        ))
    }
    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async move {
            let outcome = self
                .call(
                    "record_input",
                    vec![],
                    vec![],
                    0,
                    self.inner.record_input(input, plan),
                )
                .await;
            if let Ok(outcome) = &outcome {
                self.inputs.lock().unwrap().push(outcome.clone());
            }
            outcome
        })
    }
    fn record_response<'a>(
        &'a self,
        input: ThreadInput,
        agent: AgentKey,
        candidate_run_id: RunId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ResponseRecorded> {
        Box::pin(
            self.call(
                "record_response",
                vec![],
                vec![],
                0,
                self.inner
                    .record_response(input, agent, candidate_run_id, plan),
            ),
        )
    }
    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        // The run a stop of one run names, so a test can tell which runs were asked to stop.
        let runs = match &target {
            CancelTarget::Run(run) => of(run),
            _ => vec![],
        };
        Box::pin(self.call(
            "cancel",
            runs,
            vec![],
            0,
            self.inner.cancel(target, timeout, plan),
        ))
    }
    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        Box::pin(self.call(
            "cancel_requests",
            vec![],
            vec![],
            0,
            self.inner.cancel_requests(runs),
        ))
    }
    fn expire_question<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        question_id: &'a QuestionId,
        timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(
            self.call(
                "expire_question",
                vec![],
                vec![],
                0,
                self.inner
                    .expire_question(scope, question_id, timeout, plan),
            ),
        )
    }
    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        Box::pin(self.call(
            "start_run",
            of(run),
            vec![],
            0,
            self.inner.start_run(run, start),
        ))
    }
    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        owner: &'a str,
        d: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(self.call(
            "take_over",
            of(run),
            vec![],
            0,
            self.inner.take_over(run, owner, d),
        ))
    }
    fn renew_leases<'a>(
        &'a self,
        owner: &'a str,
        runs: &'a [(RunRef, u32)],
        d: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        let named = runs.iter().map(|(run, _)| (run.clone(), None)).collect();
        Box::pin(self.call(
            "renew_leases",
            named,
            vec![],
            0,
            self.inner.renew_leases(owner, runs, d),
        ))
    }
    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        // Recorded once the call has come back, so a wait on `releases()` ends only after the
        // store applied (or refused) it (the takeover probe).
        Box::pin(async move {
            let result = self
                .call(
                    "release_run",
                    of(run),
                    vec![],
                    0,
                    self.inner.release_run(run, owner, attempt, how),
                )
                .await;
            self.releases.lock().unwrap().push(how);
            result
        })
    }
    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        Box::pin(self.call(
            "prepare_run",
            fenced(run, fence),
            vec![],
            0,
            self.inner.prepare_run(run, fence, preparation),
        ))
    }
    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        Box::pin(self.call(
            "begin_step",
            fenced(run, fence),
            vec![],
            0,
            self.inner.begin_step(run, fence, step),
        ))
    }
    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        let events = step.events.len();
        Box::pin(self.call(
            "write_step",
            fenced(run, fence),
            vec![],
            events,
            self.inner.write_step(run, fence, step),
        ))
    }
    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        Box::pin(self.call(
            "start_tool_calls",
            fenced(run, fence),
            vec![],
            0,
            self.inner.start_tool_calls(run, fence, calls),
        ))
    }
    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        let count = events.len();
        Box::pin(self.call(
            "update_tool_calls",
            fenced(run, fence),
            vec![],
            count,
            self.inner.update_tool_calls(run, fence, updates, events),
        ))
    }
    fn park_subagents<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        park: SubagentPark,
    ) -> StoreFuture<'a, Fenced<()>> {
        let count = park.events.len();
        Box::pin(self.call(
            "park_subagents",
            fenced(run, fence),
            vec![],
            count,
            self.inner.park_subagents(run, fence, park),
        ))
    }
    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        self.posts
            .lock()
            .unwrap()
            .push((post.result.is_some(), post.card.id.clone()));
        Box::pin(self.call(
            "post_question",
            fenced(run, fence),
            vec![],
            0,
            self.inner.post_question(run, fence, post),
        ))
    }
    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        let runs = batches
            .iter()
            .map(|batch| (batch.run.clone(), Some(batch.fence)))
            .collect();
        let events = batches.iter().map(|batch| batch.events.len()).sum();
        Box::pin(self.call(
            "flush_events",
            runs,
            vec![],
            events,
            self.inner.flush_events(batches),
        ))
    }
    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(self.call(
            "save_compaction",
            fenced(run, fence),
            vec![],
            0,
            self.inner.save_compaction(run, fence, compaction),
        ))
    }
    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        Box::pin(self.call(
            "start_model_call",
            fenced(run, fence),
            vec![],
            0,
            self.inner.start_model_call(run, fence, call),
        ))
    }
    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(self.call(
            "finish_model_call",
            fenced(run, fence),
            vec![],
            0,
            self.inner.finish_model_call(run, fence, finish),
        ))
    }
    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        mut finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        if *self.legacy_questions.lock().unwrap() {
            for question in &mut finish.questions {
                question.body.authorization_fingerprint = None;
            }
        }
        let events = finish.events.len();
        Box::pin(self.call(
            "finish_run",
            fenced(run, fence),
            vec![],
            events,
            self.inner.finish_run(run, fence, finish, plan),
        ))
    }
    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(self.call(
            "startable_runs",
            vec![],
            vec![],
            0,
            self.inner.startable_runs(limit),
        ))
    }
    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(self.call(
            "expired_leases",
            vec![],
            vec![],
            0,
            self.inner.expired_leases(grace, limit),
        ))
    }
    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ExecutionScope, QuestionId)>> {
        Box::pin(self.call(
            "expired_questions",
            vec![],
            vec![],
            0,
            self.inner.expired_questions(limit),
        ))
    }
    fn threads_to_prune(
        &self,
        older_than: Duration,
        limit: u32,
    ) -> StoreFuture<'_, Vec<ExecutionScope>> {
        Box::pin(self.call(
            "threads_to_prune",
            vec![],
            vec![],
            0,
            self.inner.threads_to_prune(older_than, limit),
        ))
    }
    fn prune_events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        Box::pin(self.call(
            "prune_events",
            vec![],
            vec![],
            0,
            self.inner.prune_events(scope, older_than, max_rows),
        ))
    }
    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        Box::pin(self.call(
            "due_observers",
            vec![],
            vec![],
            0,
            self.inner.due_observers(limit),
        ))
    }
    fn due_observers_for<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<ObserverRow>> {
        Box::pin(self.call(
            "due_observers_for",
            vec![],
            vec![],
            0,
            self.inner.due_observers_for(names, limit),
        ))
    }
    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        Box::pin(self.call(
            "claim_observer",
            of(run),
            vec![],
            0,
            self.inner.claim_observer(run, observer, hold_for),
        ))
    }
    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(self.call(
            "observer_delivered",
            of(run),
            vec![],
            0,
            self.inner.observer_delivered(run, observer),
        ))
    }
    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        self.observer_errors.lock().unwrap().push(error.to_owned());
        Box::pin(self.call(
            "observer_failed",
            of(run),
            vec![],
            0,
            self.inner.observer_failed(run, observer, error, retry_in),
        ))
    }
    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        Box::pin(self.call(
            "undelivered_observers",
            vec![],
            vec![],
            0,
            self.inner.undelivered_observers(),
        ))
    }
    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        Box::pin(self.call(
            "find_grant",
            vec![],
            vec![],
            0,
            self.inner.find_grant(lookup),
        ))
    }
    fn grant_approver<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        grant_id: GrantId,
    ) -> StoreFuture<'a, Option<Author>> {
        Box::pin(self.call(
            "grant_approver",
            vec![],
            vec![],
            0,
            self.inner.grant_approver(scope, agent, grant_id),
        ))
    }
    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        Box::pin(self.call("grants", vec![], vec![], 0, self.inner.grants(query)))
    }
    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        Box::pin(self.call("put_grant", vec![], vec![], 0, self.inner.put_grant(grant)))
    }
    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        Box::pin(self.call(
            "revoke_grant",
            vec![],
            vec![],
            0,
            self.inner.revoke_grant(grant_id, by),
        ))
    }
    fn thread<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, Option<ThreadRecord>> {
        Box::pin(self.call("thread", vec![], vec![], 0, self.inner.thread(scope)))
    }
    fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<serde_json::Value>> {
        Box::pin(self.call(
            "scope_state",
            vec![],
            vec![],
            0,
            self.inner.scope_state(scope),
        ))
    }
    fn thread_heads<'a>(
        &'a self,
        thread_ids: &'a [ExecutionScope],
    ) -> StoreFuture<'a, Vec<ThreadHead>> {
        Box::pin(self.call(
            "thread_heads",
            vec![],
            vec![],
            0,
            self.inner.thread_heads(thread_ids),
        ))
    }
    fn conversation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, stonetread_core::StoredConversation> {
        Box::pin(self.call(
            "conversation",
            vec![],
            vec![],
            0,
            self.inner.conversation(scope),
        ))
    }
    fn thread_activity<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, ThreadActivity> {
        Box::pin(self.call(
            "thread_activity",
            vec![],
            vec![],
            0,
            self.inner.thread_activity(scope),
        ))
    }
    fn archive_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(self.call(
            "archive_thread",
            vec![],
            vec![],
            0,
            self.inner.archive_thread(scope, plan),
        ))
    }
    fn delete_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(self.call(
            "delete_thread",
            vec![],
            vec![],
            0,
            self.inner.delete_thread(scope, plan),
        ))
    }
    fn purge_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(self.call(
            "purge_thread",
            vec![],
            vec![],
            0,
            self.inner.purge_thread(scope, max_rows),
        ))
    }
    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(self.call("run", of(run), vec![], 0, self.inner.run(run)))
    }
    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        Box::pin(self.call("runs", vec![], vec![], 0, self.inner.runs(query)))
    }
    fn task_journal<'a>(
        &'a self,
        thread: &'a ThreadId,
        task_id: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<stonetread_core::store::TaskJournal>> {
        Box::pin(self.call(
            "task_journal",
            vec![],
            vec![],
            0,
            self.inner.task_journal(thread, task_id, by),
        ))
    }
    fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a RunId,
    ) -> StoreFuture<'a, Option<RunId>> {
        Box::pin(self.call(
            "first_continuation",
            vec![],
            vec![],
            0,
            self.inner.first_continuation(scope, agent, asking),
        ))
    }
    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            let rows = self
                .call(
                    "messages",
                    vec![],
                    query.roles.clone(),
                    0,
                    self.inner.messages(query),
                )
                .await?;
            if query.context_for.is_some() && query.roles.is_empty() {
                self.context_reads
                    .lock()
                    .unwrap()
                    .push((query.after_seq, rows.len()));
            }
            Ok(rows)
        })
    }
    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        Box::pin(self.call(
            "tool_calls",
            vec![],
            vec![],
            0,
            self.inner.tool_calls(query),
        ))
    }
    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        let corrupt = *self.corrupt_answers.lock().unwrap();
        Box::pin(async move {
            let mut questions = self
                .call("questions", vec![], vec![], 0, self.inner.questions(query))
                .await?;
            if corrupt {
                for question in &mut questions {
                    if question.answer.is_some() {
                        question.answer = Some(serde_json::json!({"not": "an answer"}));
                    }
                }
            }
            Ok(questions)
        })
    }
    fn latest_compaction<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        Box::pin(self.call(
            "latest_compaction",
            vec![],
            vec![],
            0,
            self.inner.latest_compaction(scope, agent),
        ))
    }
    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        Box::pin(self.call(
            "model_calls",
            of(run),
            vec![],
            0,
            self.inner.model_calls(run),
        ))
    }
    fn events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(self.call(
            "events",
            vec![],
            vec![],
            0,
            self.inner.events(scope, after_seq, through_seq, limit),
        ))
    }
    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        Box::pin(self.call(
            "run_summaries",
            vec![],
            vec![],
            0,
            self.inner.run_summaries(query),
        ))
    }
}
