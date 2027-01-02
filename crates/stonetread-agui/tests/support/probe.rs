//! A store wrapper for tests: counts calls, fails reads on demand, and runs a write between two
//! reads.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use stonetread_core::*;

/// Something to do right after a read returned.
pub type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Forwards every method to `inner`.
pub struct Probe {
    inner: Arc<dyn Store>,
    calls: Mutex<HashMap<&'static str, usize>>,
    heads_asked: Mutex<Vec<Vec<ExecutionScope>>>,
    fail_events: AtomicUsize,
    delay: Mutex<Option<(usize, Duration)>>,
    reads: AtomicUsize,
    slow_thread: Mutex<Option<(ExecutionScope, Duration)>>,
    hidden_event: Mutex<Option<(ExecutionScope, u64)>>,
    hidden_reads: AtomicUsize,
    before_conversation: Mutex<Option<Hook>>,
    after_conversation: Mutex<Option<Hook>>,
    after_activity: Mutex<Option<Hook>>,
    held: tokio::sync::watch::Sender<Option<ExecutionScope>>,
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
            slow_thread: Mutex::new(None),
            hidden_event: Mutex::new(None),
            hidden_reads: AtomicUsize::new(usize::MAX),
            before_conversation: Mutex::new(None),
            after_conversation: Mutex::new(None),
            after_activity: Mutex::new(None),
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
    pub fn heads_asked(&self) -> Vec<Vec<ExecutionScope>> {
        self.heads_asked.lock().unwrap().clone()
    }

    /// The next `n` calls of `events` fail with `STORE_FAILED`.
    pub fn fail_events(&self, n: usize) {
        self.fail_events.store(n, Ordering::SeqCst);
    }

    /// Every `events` read of `thread` waits `by` first; `None` stops it.
    pub fn slow_thread(&self, slow: Option<(ExecutionScope, Duration)>) {
        *self.slow_thread.lock().unwrap() = slow;
    }

    /// `events` reads of `thread` leave out the event `seq` (a hole that is not pruning); `None`
    /// stops it.
    pub fn hide_event(&self, hidden: Option<(ExecutionScope, u64)>) {
        *self.hidden_event.lock().unwrap() = hidden;
        self.hidden_reads.store(usize::MAX, Ordering::SeqCst);
    }

    /// As `hide_event`, for the next `reads` reads of the thread's events only.
    pub fn hide_event_for(&self, thread: ExecutionScope, seq: u64, reads: usize) {
        *self.hidden_event.lock().unwrap() = Some((thread, seq));
        self.hidden_reads.store(reads, Ordering::SeqCst);
    }

    /// Every `events` read of `thread` waits until [`release_events`](Self::release_events).
    pub fn hold_events(&self, thread: ExecutionScope) {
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

    /// Run after the store has decided whether the thread is idle, before returning it.
    pub fn after_activity(&self, hook: Hook) {
        *self.after_activity.lock().unwrap() = Some(hook);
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
    stonetread_core::forward_store_methods!((inner, count);
        event_writes, run_state, sweeps, observers, grants, thread_admin, run_event_range
    );

    fn thread_activity<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
    ) -> StoreFuture<'a, ThreadActivity> {
        self.count("thread_activity");
        let wait = self.wait();
        Box::pin(async move {
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            let result = self.inner.thread_activity(thread_id).await;
            let after = self.after_activity.lock().unwrap().take();
            if let Some(hook) = after {
                hook().await;
            }
            result
        })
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

    fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a RunId,
    ) -> StoreFuture<'a, Option<RunId>> {
        self.count("first_continuation");
        self.inner.first_continuation(scope, agent, asking)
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
            result
        })
    }

    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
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

    fn thread<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<ThreadRecord>> {
        self.count("thread");
        self.inner.thread(thread_id)
    }

    fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<serde_json::Value>> {
        self.count("scope_state");
        self.inner.scope_state(scope)
    }

    fn conversation<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
    ) -> StoreFuture<'a, StoredConversation> {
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

    fn thread_heads<'a>(
        &'a self,
        thread_ids: &'a [ExecutionScope],
    ) -> StoreFuture<'a, Vec<ThreadHead>> {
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
        self.inner.messages(query)
    }

    fn events<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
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
