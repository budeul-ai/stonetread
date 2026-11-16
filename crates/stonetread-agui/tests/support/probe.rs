//! A store wrapper for tests: counts calls, fails reads on demand, and runs a write between two
//! reads (brief 3.3 b7, b8; 3.8 g1, g3, g9).
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use stonetread_core::*;

/// Something to do right after a read returned.
pub type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Forwards every method to `inner`.
pub struct Probe {
    inner: Arc<dyn Store>,
    calls: Mutex<HashMap<&'static str, usize>>,
    heads_asked: Mutex<Vec<Vec<ThreadId>>>,
    fail_events: AtomicUsize,
    delay: Mutex<Option<(usize, Duration)>>,
    reads: AtomicUsize,
    after_messages: Mutex<VecDeque<Option<Hook>>>,
    after_thread: Mutex<Option<Hook>>,
    after_questions: Mutex<VecDeque<Option<Hook>>>,
    slow_thread: Mutex<Option<(ThreadId, Duration)>>,
    hidden_event: Mutex<Option<(ThreadId, u64)>>,
    hidden_reads: AtomicUsize,
    before_conversation: Mutex<Option<Hook>>,
    after_conversation: Mutex<Option<Hook>>,
    held: tokio::sync::watch::Sender<Option<ThreadId>>,
    corrupt_answers: std::sync::atomic::AtomicBool,
}

impl Probe {
    pub fn new(inner: Arc<dyn Store>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            calls: Mutex::new(HashMap::new()),
            heads_asked: Mutex::new(Vec::new()),
            fail_events: AtomicUsize::new(0),
            delay: Mutex::new(None),
            reads: AtomicUsize::new(0),
            after_messages: Mutex::new(VecDeque::new()),
            after_thread: Mutex::new(None),
            after_questions: Mutex::new(VecDeque::new()),
            slow_thread: Mutex::new(None),
            hidden_event: Mutex::new(None),
            hidden_reads: AtomicUsize::new(usize::MAX),
            before_conversation: Mutex::new(None),
            after_conversation: Mutex::new(None),
            held: tokio::sync::watch::Sender::new(None),
            corrupt_answers: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// From now on, answered questions read back with an answer no `Answer::from_stored` reads
    /// (the engine's carrier then fails with `INTERNAL`).
    pub fn corrupt_answers(&self) {
        self.corrupt_answers
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many times `method` was called.
    pub fn calls(&self, method: &str) -> usize {
        self.calls.lock().unwrap().get(method).copied().unwrap_or(0)
    }

    pub fn reset(&self) {
        self.calls.lock().unwrap().clear();
        self.heads_asked.lock().unwrap().clear();
    }

    /// The thread ids of every `thread_heads` call, in order.
    pub fn heads_asked(&self) -> Vec<Vec<ThreadId>> {
        self.heads_asked.lock().unwrap().clone()
    }

    /// The next `n` calls of `events` fail with `STORE_FAILED`.
    pub fn fail_events(&self, n: usize) {
        self.fail_events.store(n, Ordering::SeqCst);
    }

    /// Hooks for the next `messages` reads, one per read in order (`None`: nothing after that
    /// read).
    pub fn after_messages(&self, hooks: Vec<Option<Hook>>) {
        *self.after_messages.lock().unwrap() = hooks.into();
    }

    /// Hooks for the next `questions` reads, one per read in order.
    pub fn after_questions(&self, hooks: Vec<Option<Hook>>) {
        *self.after_questions.lock().unwrap() = hooks.into();
    }

    /// Every `events` read of `thread` waits `by` first; `None` stops it.
    pub fn slow_thread(&self, slow: Option<(ThreadId, Duration)>) {
        *self.slow_thread.lock().unwrap() = slow;
    }

    /// `events` reads of `thread` leave out the event `seq` (a hole that is not pruning); `None`
    /// stops it.
    pub fn hide_event(&self, hidden: Option<(ThreadId, u64)>) {
        *self.hidden_event.lock().unwrap() = hidden;
        self.hidden_reads.store(usize::MAX, Ordering::SeqCst);
    }

    /// As `hide_event`, for the next `reads` reads of the thread's events only.
    pub fn hide_event_for(&self, thread: ThreadId, seq: u64, reads: usize) {
        *self.hidden_event.lock().unwrap() = Some((thread, seq));
        self.hidden_reads.store(reads, Ordering::SeqCst);
    }

    /// Every `events` read of `thread` waits until [`release_events`](Self::release_events).
    pub fn hold_events(&self, thread: ThreadId) {
        self.held.send_replace(Some(thread));
    }

    /// Lets held `events` reads go on.
    pub fn release_events(&self) {
        self.held.send_replace(None);
    }

    /// A hook run right before the next `conversation` read.
    pub fn before_conversation(&self, hook: Hook) {
        *self.before_conversation.lock().unwrap() = Some(hook);
    }

    /// A hook run right after the next `conversation` read.
    pub fn after_conversation(&self, hook: Hook) {
        *self.after_conversation.lock().unwrap() = Some(hook);
    }

    /// A hook for the next `thread` read.
    pub fn after_thread(&self, hook: Hook) {
        *self.after_thread.lock().unwrap() = Some(hook);
    }

    /// Every `every`-th read of events, heads, activity or runs waits `by` before it answers.
    pub fn delay_reads(&self, every: usize, by: Duration) {
        *self.delay.lock().unwrap() = Some((every, by));
    }

    /// The wait for this read, if it is one of the delayed ones.
    fn wait(&self) -> Option<Duration> {
        let (every, by) = (*self.delay.lock().unwrap())?;
        let n = self.reads.fetch_add(1, Ordering::SeqCst);
        n.is_multiple_of(every).then_some(by)
    }

    fn count(&self, method: &'static str) {
        *self.calls.lock().unwrap().entry(method).or_default() += 1;
    }
}

impl Store for Probe {
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        self.count("now");
        self.inner.now()
    }

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        self.count("request_run");
        self.inner.request_run(request, plan)
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        self.count("record_input");
        self.inner.record_input(input, plan)
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        self.count("cancel");
        self.inner.cancel(target, client_tool_timeout, plan)
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        self.count("cancel_requests");
        self.inner.cancel_requests(runs)
    }

    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        self.count("expire_question");
        self.inner
            .expire_question(thread_id, question_id, client_tool_timeout, plan)
    }

    fn queue_continuations(&self, limit: u32) -> StoreFuture<'_, Vec<RunRecord>> {
        self.count("queue_continuations");
        self.inner.queue_continuations(limit)
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        self.count("start_run");
        self.inner.start_run(run, start)
    }

    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        self.count("take_over");
        self.inner.take_over(run, lease_owner, lease_duration)
    }

    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        self.count("renew_leases");
        self.inner.renew_leases(lease_owner, runs, lease_duration)
    }

    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        self.count("release_run");
        self.inner.release_run(run, lease_owner, attempt, how)
    }

    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        self.count("prepare_run");
        self.inner.prepare_run(run, fence, preparation)
    }

    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        self.count("begin_step");
        self.inner.begin_step(run, fence, step)
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        self.count("write_step");
        self.inner.write_step(run, fence, step)
    }

    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        self.count("start_tool_calls");
        self.inner.start_tool_calls(run, fence, calls)
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<stonetread_core::EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        self.count("update_tool_calls");
        self.inner.update_tool_calls(run, fence, updates, events)
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        self.count("post_question");
        self.inner.post_question(run, fence, post)
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        self.count("flush_events");
        self.inner.flush_events(batches)
    }

    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        self.count("save_compaction");
        self.inner.save_compaction(run, fence, compaction)
    }

    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        self.count("start_model_call");
        self.inner.start_model_call(run, fence, call)
    }

    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        self.count("finish_model_call");
        self.inner.finish_model_call(run, fence, finish)
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        self.count("finish_run");
        self.inner.finish_run(run, fence, finish, plan)
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.count("startable_runs");
        self.inner.startable_runs(limit)
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        self.count("expired_leases");
        self.inner.expired_leases(grace, limit)
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>> {
        self.count("expired_questions");
        self.inner.expired_questions(limit)
    }

    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>> {
        self.count("threads_to_prune");
        self.inner.threads_to_prune(older_than, limit)
    }

    fn prune_events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        self.count("prune_events");
        self.inner.prune_events(thread_id, older_than, max_rows)
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        self.count("due_observers");
        self.inner.due_observers(limit)
    }

    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        self.count("claim_observer");
        self.inner.claim_observer(run, observer, hold_for)
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        self.count("observer_delivered");
        self.inner.observer_delivered(run, observer)
    }

    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        self.count("observer_failed");
        self.inner.observer_failed(run, observer, error, retry_in)
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        self.count("undelivered_observers");
        self.inner.undelivered_observers()
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        self.count("find_grant");
        self.inner.find_grant(lookup)
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        self.count("grants");
        self.inner.grants(query)
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        self.count("put_grant");
        self.inner.put_grant(grant)
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        self.count("revoke_grant");
        self.inner.revoke_grant(grant_id, by)
    }

    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity> {
        self.count("thread_activity");
        let wait = self.wait();
        Box::pin(async move {
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            self.inner.thread_activity(thread_id).await
        })
    }

    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()> {
        self.count("archive_thread");
        self.inner.archive_thread(thread_id)
    }

    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        self.count("delete_thread");
        self.inner.delete_thread(thread_id, plan)
    }

    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool> {
        self.count("purge_thread");
        self.inner.purge_thread(thread_id, max_rows)
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        self.count("run");
        let wait = self.wait();
        Box::pin(async move {
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            self.inner.run(run).await
        })
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        self.count("runs");
        self.inner.runs(query)
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        self.count("tool_calls");
        self.inner.tool_calls(query)
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        self.count("questions");
        Box::pin(async move {
            let mut result = self.inner.questions(query).await;
            if self
                .corrupt_answers
                .load(std::sync::atomic::Ordering::SeqCst)
                && let Ok(questions) = &mut result
            {
                for question in questions.iter_mut().filter(|q| q.answer.is_some()) {
                    question.answer = Some(serde_json::json!({ "not": "an answer" }));
                }
            }
            let hook = self.after_questions.lock().unwrap().pop_front().flatten();
            if let Some(hook) = hook {
                hook().await;
            }
            result
        })
    }

    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        self.count("latest_compaction");
        self.inner.latest_compaction(thread_id, agent)
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        self.count("model_calls");
        self.inner.model_calls(run)
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        self.count("run_summaries");
        self.inner.run_summaries(query)
    }

    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        self.count("thread");
        Box::pin(async move {
            let result = self.inner.thread(thread_id).await;
            let hook = self.after_thread.lock().unwrap().take();
            if let Some(hook) = hook {
                hook().await;
            }
            result
        })
    }

    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation> {
        self.count("conversation");
        Box::pin(async move {
            let before = self.before_conversation.lock().unwrap().take();
            if let Some(hook) = before {
                hook().await;
            }
            let result = self.inner.conversation(thread_id).await;
            let after = self.after_conversation.lock().unwrap().take();
            if let Some(hook) = after {
                hook().await;
            }
            result
        })
    }

    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>> {
        self.count("thread_heads");
        self.heads_asked.lock().unwrap().push(thread_ids.to_vec());
        let wait = self.wait();
        Box::pin(async move {
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            self.inner.thread_heads(thread_ids).await
        })
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        self.count("messages");
        Box::pin(async move {
            let result = self.inner.messages(query).await;
            let hook = self.after_messages.lock().unwrap().pop_front().flatten();
            if let Some(hook) = hook {
                hook().await;
            }
            result
        })
    }

    fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        self.count("events");
        let failing = self
            .fail_events
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Box::pin(async { Err(Error::store("the probe fails this read")) });
        }
        let wait = self.wait();
        let slow = self
            .slow_thread
            .lock()
            .unwrap()
            .clone()
            .filter(|(thread, _)| thread == thread_id)
            .map(|(_, by)| by);
        let hidden = self
            .hidden_event
            .lock()
            .unwrap()
            .clone()
            .filter(|(thread, _)| thread == thread_id)
            .map(|(_, seq)| seq)
            .filter(|_| {
                self.hidden_reads
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok()
            });
        let mut held = self.held.subscribe();
        Box::pin(async move {
            // A dropped sender cannot happen: the probe owns it.
            let _ = held.wait_for(|held| held.as_ref() != Some(thread_id)).await;
            if let Some(wait) = wait.or(slow) {
                tokio::time::sleep(wait).await;
            }
            let mut events = self
                .inner
                .events(thread_id, after_seq, through_seq, limit)
                .await?;
            if let Some(seq) = hidden {
                events.retain(|event| event.seq != seq);
            }
            Ok(events)
        })
    }
}
