//! A store that lives in the process: for tests, examples, and anything that does not
//! need to outlive it. It follows the same rules as the `MySQL` store; the contract tests
//! in `tests/contract.rs` hold both to them.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use serde_json::Value;
use stonetread_core::error::{Error, StoreError};
use stonetread_core::event::{Answer, AnswerStatus};
use stonetread_core::id::{Author, RunId, ScopeKey, ThreadId, ToolCallId};
use stonetread_core::message::{Message, Role};
use stonetread_core::store::{
    Compaction, FinishedRun, InterruptRecord, InterruptStatus, JournalEntry, JournalKind,
    JournalQuery, MemoryDoc, MemoryWrite, ModelCallRecord, NewCompaction, NewNote, NewRun,
    NewThread, RunFinish, RunRecord, RunStatus, Store, StoreFuture, StoredEvent, StoredMessage,
    ThreadRecord, ToolCallStatus, ToolCallUpdate,
};

/// A store that keeps everything in memory.
#[derive(Debug, Default)]
pub struct MemoryStore {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    scopes: HashMap<ScopeKey, Scope>,
    threads: HashMap<ThreadId, Thread>,
    runs: HashMap<RunId, Run>,
    interrupts: Vec<InterruptRecord>,
    model_calls: Vec<ModelCallRecord>,
}

#[derive(Debug, Default)]
struct Scope {
    journal: Vec<JournalEntry>,
    /// Every version of each document, oldest first.
    docs: BTreeMap<String, Vec<MemoryDoc>>,
}

#[derive(Debug)]
struct Thread {
    record: ThreadRecord,
    messages: Vec<StoredMessage>,
    events: Vec<StoredEvent>,
    compactions: Vec<Compaction>,
    tool_calls: HashMap<ToolCallId, ToolCallUpdate>,
}

#[derive(Debug)]
struct Run {
    record: RunRecord,
    heartbeat: DateTime<Utc>,
    /// The run's span in the thread's events.
    first_event_seq: Option<u64>,
    last_event_seq: Option<u64>,
}

impl MemoryStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while the lock was held leaves data that is still consistent: every
        // method finishes its checks before it changes anything.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every model call that was recorded, in order. For tests.
    #[must_use]
    pub fn model_calls(&self) -> Vec<ModelCallRecord> {
        self.lock().model_calls.clone()
    }

    /// Where a tool call stands. For tests.
    #[must_use]
    pub fn tool_call(&self, thread: &ThreadId, call: &ToolCallId) -> Option<ToolCallUpdate> {
        self.lock().threads.get(thread)?.tool_calls.get(call).cloned()
    }

    /// The scope's whole journal. For tests.
    #[must_use]
    pub fn whole_journal(&self, scope: &ScopeKey) -> Vec<JournalEntry> {
        self.lock().scopes.get(scope).map(|scope| scope.journal.clone()).unwrap_or_default()
    }
}

fn ready<'a, T: Send + 'a>(value: Result<T, Error>) -> StoreFuture<'a, T> {
    Box::pin(std::future::ready(value))
}

impl Inner {
    fn thread(&self, id: &ThreadId) -> Result<&Thread, Error> {
        self.threads.get(id).ok_or_else(|| Error::ThreadNotFound(id.clone()))
    }

    fn thread_mut(&mut self, id: &ThreadId) -> Result<&mut Thread, Error> {
        self.threads.get_mut(id).ok_or_else(|| Error::ThreadNotFound(id.clone()))
    }
}

impl Store for MemoryStore {
    fn ensure_thread(&self, new: NewThread) -> StoreFuture<'_, ThreadRecord> {
        let mut inner = self.lock();
        inner.scopes.entry(new.scope.clone()).or_default();
        let thread = inner.threads.entry(new.id.clone()).or_insert_with(|| Thread {
            record: ThreadRecord {
                id: new.id.clone(),
                scope: new.scope.clone(),
                title: None,
                state: Value::Null,
                message_seq: 0,
                event_seq: 0,
                created_at: Utc::now(),
            },
            messages: Vec::new(),
            events: Vec::new(),
            compactions: Vec::new(),
            tool_calls: HashMap::new(),
        });
        if new.title.is_some() {
            thread.record.title = new.title;
        }
        ready(Ok(thread.record.clone()))
    }

    fn thread<'a>(&'a self, thread: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        ready(Ok(self.lock().threads.get(thread).map(|thread| thread.record.clone())))
    }

    fn append_messages<'a>(
        &'a self,
        thread: &'a ThreadId,
        run: Option<&'a RunId>,
        messages: Vec<Message>,
    ) -> StoreFuture<'a, Vec<StoredMessage>> {
        let mut inner = self.lock();
        let result = inner.thread_mut(thread).map(|thread| {
            let mut stored = Vec::with_capacity(messages.len());
            for message in messages {
                if let Some(existing) = thread.messages.iter().find(|m| m.message.id == message.id) {
                    stored.push(existing.clone());
                    continue;
                }
                thread.record.message_seq += 1;
                for call in &message.tool_calls {
                    thread.tool_calls.insert(
                        call.id.clone(),
                        ToolCallUpdate {
                            status: ToolCallStatus::Pending,
                            client: false,
                            result_seq: None,
                            error: None,
                        },
                    );
                }
                let message = StoredMessage {
                    seq: thread.record.message_seq,
                    run: run.cloned(),
                    created_at: Utc::now(),
                    message,
                };
                thread.messages.push(message.clone());
                stored.push(message);
            }
            stored
        });
        ready(result)
    }

    fn messages<'a>(&'a self, thread: &'a ThreadId, after_seq: u64) -> StoreFuture<'a, Vec<StoredMessage>> {
        let inner = self.lock();
        ready(inner.thread(thread).map(|thread| {
            thread.messages.iter().filter(|message| message.seq > after_seq).cloned().collect()
        }))
    }

    fn update_activity<'a>(&'a self, thread: &'a ThreadId, message: &'a Message) -> StoreFuture<'a, ()> {
        let mut inner = self.lock();
        ready(inner.thread_mut(thread).map(|thread| {
            let stored = thread
                .messages
                .iter_mut()
                .find(|stored| stored.message.id == message.id && stored.message.role == Role::Activity);
            if let Some(stored) = stored {
                stored.message.activity.clone_from(&message.activity);
            }
        }))
    }

    fn update_tool_call<'a>(
        &'a self,
        thread: &'a ThreadId,
        call: &'a ToolCallId,
        update: ToolCallUpdate,
    ) -> StoreFuture<'a, ()> {
        let mut inner = self.lock();
        ready(inner.thread_mut(thread).map(|thread| {
            if let Some(current) = thread.tool_calls.get_mut(call) {
                *current = update;
            }
        }))
    }

    fn create_run(&self, new: NewRun) -> StoreFuture<'_, RunRecord> {
        let mut inner = self.lock();
        let result = (|| {
            let thread = inner.thread(&new.thread)?;
            if inner.runs.contains_key(&new.id) {
                return Err(Error::Invalid(format!("run id `{}` is already in use", new.id)));
            }
            let busy = inner.runs.values().find(|run| {
                run.record.thread == new.thread
                    && run.record.agent == new.agent
                    && run.record.status.is_active()
            });
            if let Some(busy) = busy {
                return Err(Error::AgentBusy { thread: new.thread.clone(), run: busy.record.id.clone() });
            }
            let scope = thread.record.scope.clone();
            let journal_seq_read = inner.scopes.get(&scope).map_or(0, |scope| scope.journal.len() as u64);
            let journal_seq_seen = inner
                .runs
                .values()
                .filter(|run| run.record.thread == new.thread && run.record.agent == new.agent)
                .map(|run| run.record.journal_seq_read)
                .max()
                .unwrap_or(0);
            let now = Utc::now();
            let record = RunRecord {
                id: new.id.clone(),
                thread: new.thread,
                scope,
                agent: new.agent,
                parent: new.parent,
                status: RunStatus::Running,
                initiator: new.initiator,
                model: new.model,
                input_through_seq: thread.record.message_seq,
                journal_seq_read,
                journal_seq_seen,
                steps: 0,
                usage: stonetread_core::model::Usage::default(),
                error_code: None,
                error_message: None,
                created_at: now,
                finished_at: None,
            };
            inner.runs.insert(
                new.id,
                Run { record: record.clone(), heartbeat: now, first_event_seq: None, last_event_seq: None },
            );
            Ok(record)
        })();
        ready(result)
    }

    fn finish_run<'a>(&'a self, run: &'a RunId, finish: RunFinish) -> StoreFuture<'a, FinishedRun> {
        let mut inner = self.lock();
        let result = (|| {
            let Inner { runs, scopes, threads, interrupts, .. } = &mut *inner;
            let stored = runs.get_mut(run).ok_or_else(|| Error::RunNotFound(run.clone()))?;
            if !stored.record.status.is_active() {
                return Ok(FinishedRun { applied: false, journal_seq: None });
            }
            let now = Utc::now();
            stored.record.status = finish.status;
            stored.record.usage = finish.usage;
            stored.record.steps = finish.steps;
            stored.record.finished_at = Some(now);
            if let Some((code, message)) = finish.error {
                stored.record.error_code = Some(code);
                stored.record.error_message = Some(message);
            }
            let record = stored.record.clone();
            let thread = threads.get_mut(&record.thread);
            let thread_title = thread.as_ref().and_then(|thread| thread.record.title.clone());
            if let (Some(thread), Some(state)) = (thread, finish.state) {
                thread.record.state = state;
            }
            for interrupt in finish.interrupts {
                interrupts.push(InterruptRecord {
                    interrupt,
                    thread: record.thread.clone(),
                    run: record.id.clone(),
                    agent: record.agent.clone(),
                    status: InterruptStatus::Pending,
                    response: None,
                    resolved_by: None,
                });
            }
            let journal_seq = finish.digest.map(|content| {
                let journal = &mut scopes.entry(record.scope.clone()).or_default().journal;
                let seq = journal.len() as u64 + 1;
                journal.push(JournalEntry {
                    seq,
                    kind: JournalKind::RunDigest,
                    agent: Some(record.agent.clone()),
                    thread: Some(record.thread.clone()),
                    thread_title,
                    run: Some(record.id.clone()),
                    content,
                    created_at: now,
                });
                seq
            });
            Ok(FinishedRun { applied: true, journal_seq })
        })();
        ready(result)
    }

    fn run<'a>(&'a self, run: &'a RunId) -> StoreFuture<'a, Option<RunRecord>> {
        ready(Ok(self.lock().runs.get(run).map(|run| run.record.clone())))
    }

    fn heartbeat<'a>(&'a self, _worker: &'a str, runs: &'a [RunId]) -> StoreFuture<'a, ()> {
        let mut inner = self.lock();
        let now = Utc::now();
        for run in runs {
            if let Some(run) = inner.runs.get_mut(run) {
                run.heartbeat = now;
            }
        }
        ready(Ok(()))
    }

    fn close_abandoned_runs(&self, silent_since: DateTime<Utc>) -> StoreFuture<'_, Vec<RunRecord>> {
        let mut inner = self.lock();
        let now = Utc::now();
        let mut closed = Vec::new();
        for run in inner.runs.values_mut() {
            if run.record.status.is_active() && run.heartbeat < silent_since {
                run.record.status = RunStatus::Failed;
                run.record.error_code = Some("worker_lost".into());
                run.record.error_message = Some("the process running this stopped".into());
                run.record.finished_at = Some(now);
                closed.push(run.record.clone());
            }
        }
        ready(Ok(closed))
    }

    fn pending_interrupts<'a>(&'a self, thread: &'a ThreadId) -> StoreFuture<'a, Vec<InterruptRecord>> {
        let inner = self.lock();
        ready(Ok(inner
            .interrupts
            .iter()
            .filter(|record| &record.thread == thread && record.status == InterruptStatus::Pending)
            .cloned()
            .collect()))
    }

    fn answer_interrupts<'a>(
        &'a self,
        thread: &'a ThreadId,
        answers: &'a [Answer],
        by: Option<&'a Author>,
    ) -> StoreFuture<'a, Vec<InterruptRecord>> {
        let mut inner = self.lock();
        let result = (|| {
            // Check every answer before changing anything: all or none.
            for (index, answer) in answers.iter().enumerate() {
                let open = inner.interrupts.iter().any(|record| {
                    &record.thread == thread
                        && record.interrupt.id == answer.interrupt
                        && record.status == InterruptStatus::Pending
                });
                let repeated = answers[..index].iter().any(|earlier| earlier.interrupt == answer.interrupt);
                if !open || repeated {
                    return Err(Error::InterruptNotPending(answer.interrupt.clone()));
                }
            }
            let mut answered = Vec::with_capacity(answers.len());
            for answer in answers {
                let record = inner
                    .interrupts
                    .iter_mut()
                    .find(|record| &record.thread == thread && record.interrupt.id == answer.interrupt);
                if let Some(record) = record {
                    record.status = match answer.status {
                        AnswerStatus::Resolved => InterruptStatus::Resolved,
                        AnswerStatus::Cancelled => InterruptStatus::Cancelled,
                    };
                    record.response.clone_from(&answer.payload);
                    record.resolved_by = by.cloned();
                    answered.push(record.clone());
                }
            }
            Ok(answered)
        })();
        ready(result)
    }

    fn append_events<'a>(&'a self, thread: &'a ThreadId, events: Vec<StoredEvent>) -> StoreFuture<'a, ()> {
        let mut inner = self.lock();
        let result = (|| {
            let Inner { threads, runs, .. } = &mut *inner;
            let thread = threads.get_mut(thread).ok_or_else(|| Error::ThreadNotFound(thread.clone()))?;
            for event in events {
                if let Some(run) = event.run.as_ref().and_then(|run| runs.get_mut(run)) {
                    run.first_event_seq.get_or_insert(event.first_seq);
                    run.last_event_seq = Some(event.seq);
                }
                thread.record.event_seq = thread.record.event_seq.max(event.seq);
                thread.events.push(event);
            }
            Ok(())
        })();
        ready(result)
    }

    fn events<'a>(
        &'a self,
        thread: &'a ThreadId,
        after_seq: u64,
        limit: usize,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        let inner = self.lock();
        ready(inner.thread(thread).map(|thread| {
            thread.events.iter().filter(|event| event.seq > after_seq).take(limit).cloned().collect()
        }))
    }

    fn events_of_runs_open_at<'a>(
        &'a self,
        thread: &'a ThreadId,
        seq: u64,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        let inner = self.lock();
        ready(inner.thread(thread).map(|stored| {
            let open: Vec<&RunId> = inner
                .runs
                .values()
                .filter(|run| &run.record.thread == thread)
                .filter(|run| {
                    run.first_event_seq.is_some_and(|first| first <= seq)
                        && (run.record.status.is_active() || run.last_event_seq.is_some_and(|last| last > seq))
                })
                .map(|run| &run.record.id)
                .collect();
            stored
                .events
                .iter()
                .filter(|event| event.run.as_ref().is_some_and(|run| open.contains(&run)))
                .cloned()
                .collect()
        }))
    }

    fn latest_compaction<'a>(&'a self, thread: &'a ThreadId) -> StoreFuture<'a, Option<Compaction>> {
        let inner = self.lock();
        ready(inner.thread(thread).map(|thread| {
            thread.compactions.iter().max_by_key(|compaction| compaction.through_seq).cloned()
        }))
    }

    fn save_compaction<'a>(&'a self, thread: &'a ThreadId, compaction: NewCompaction) -> StoreFuture<'a, ()> {
        let mut inner = self.lock();
        ready(inner.thread_mut(thread).map(|thread| {
            let exists = thread.compactions.iter().any(|c| c.through_seq == compaction.through_seq);
            if !exists {
                thread.compactions.push(Compaction {
                    through_seq: compaction.through_seq,
                    summary: compaction.summary,
                });
            }
        }))
    }

    fn journal<'a>(&'a self, scope: &'a ScopeKey, query: JournalQuery) -> StoreFuture<'a, Vec<JournalEntry>> {
        let inner = self.lock();
        let mut entries: Vec<JournalEntry> = inner
            .scopes
            .get(scope)
            .map(|scope| {
                scope
                    .journal
                    .iter()
                    .filter(|entry| entry.seq > query.after_seq && entry.seq <= query.through_seq)
                    .filter(|entry| query.agent.as_ref().is_none_or(|agent| entry.agent.as_ref() == Some(agent)))
                    .filter(|entry| {
                        query.exclude_thread.as_ref().is_none_or(|thread| entry.thread.as_ref() != Some(thread))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let excess = entries.len().saturating_sub(query.limit);
        entries.drain(..excess);
        ready(Ok(entries))
    }

    fn add_note<'a>(&'a self, scope: &'a ScopeKey, note: NewNote) -> StoreFuture<'a, u64> {
        let mut inner = self.lock();
        let thread_title = note
            .thread
            .as_ref()
            .and_then(|thread| inner.threads.get(thread))
            .and_then(|thread| thread.record.title.clone());
        let journal = &mut inner.scopes.entry(scope.clone()).or_default().journal;
        let seq = journal.len() as u64 + 1;
        journal.push(JournalEntry {
            seq,
            kind: JournalKind::Note,
            agent: note.agent,
            thread: note.thread,
            thread_title,
            run: note.run,
            content: note.content,
            created_at: Utc::now(),
        });
        ready(Ok(seq))
    }

    fn memory_list<'a>(&'a self, scope: &'a ScopeKey) -> StoreFuture<'a, Vec<MemoryDoc>> {
        let inner = self.lock();
        ready(Ok(inner
            .scopes
            .get(scope)
            .map(|scope| {
                scope
                    .docs
                    .values()
                    .filter_map(|versions| versions.last())
                    .map(|doc| MemoryDoc { content: String::new(), ..doc.clone() })
                    .collect()
            })
            .unwrap_or_default()))
    }

    fn memory_read<'a>(&'a self, scope: &'a ScopeKey, path: &'a str) -> StoreFuture<'a, Option<MemoryDoc>> {
        let inner = self.lock();
        ready(Ok(inner
            .scopes
            .get(scope)
            .and_then(|scope| scope.docs.get(path))
            .and_then(|versions| versions.last())
            .cloned()))
    }

    fn memory_write<'a>(&'a self, scope: &'a ScopeKey, write: MemoryWrite) -> StoreFuture<'a, u32> {
        let mut inner = self.lock();
        let versions = inner.scopes.entry(scope.clone()).or_default().docs.entry(write.path.clone()).or_default();
        let actual = versions.last().map_or(0, |doc| doc.version);
        if let Some(expected) = write.expected_version
            && expected != actual
        {
            return ready(Err(StoreError::VersionConflict { path: write.path, expected, actual }.into()));
        }
        versions.push(MemoryDoc {
            path: write.path,
            content: write.content,
            version: actual + 1,
            updated_by: write.by,
            updated_at: Utc::now(),
        });
        ready(Ok(actual + 1))
    }

    fn record_model_call(&self, call: ModelCallRecord) -> StoreFuture<'_, ()> {
        self.lock().model_calls.push(call);
        ready(Ok(()))
    }
}
