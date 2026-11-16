//! What a `MemoryStore` keeps, and the transaction a method works in.
//!
//! A thread's state is in two parts. Its rows (the thread row, runs, tool calls, questions,
//! compactions, model calls, observer rows) are small and change in place: a transaction works
//! on a copy of them. Its logs (messages and events) only grow: a transaction collects what it
//! appends and adds it on commit, so a write never copies a thread's events.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use stonetread_core::{
    AgentKey, Author, CompactionRecord, EventDraft, EventPlan, EventRange, Grant, GrantId,
    Interrupt, JsonObject, Message, MessageId, ModelCallFinish, ModelCallRecord, NotStartable,
    QuestionId, QuestionKind, QuestionRecord, QuestionStatus, Result, RunId, RunRecord, RunStatus,
    StoredEvent, StoredMessage, ThreadId, ThreadMoment, ThreadNews, ThreadRecord, ToolCallRecord,
};

/// A message's key in its thread (`uq_messages_key`): the agent it is for ('' for every
/// agent) and its id.
pub(super) type MessageKey = (String, MessageId);

pub(super) fn message_key(message: &Message) -> MessageKey {
    let agent = message
        .for_agent
        .as_ref()
        .map_or_else(String::new, |agent| agent.as_str().to_owned());
    (agent, message.id.clone())
}

/// `now + by`, or the end of time.
pub(super) fn later(now: DateTime<Utc>, by: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(by)
        .ok()
        .and_then(|by| now.checked_add_signed(by))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// `now - by`, or the start of time.
pub(super) fn earlier(now: DateTime<Utc>, by: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(by)
        .ok()
        .and_then(|by| now.checked_sub_signed(by))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// An author as a column keeps it: the id, without the display name (`requested_by`,
/// `answered_by`, `granted_by` are ids in the schema).
pub(super) fn id_only(author: &Author) -> Author {
    Author::new(author.id())
}

/// The whole store.
#[derive(Default)]
pub(super) struct World {
    pub(super) threads: BTreeMap<ThreadId, ThreadState>,
    pub(super) grants: Vec<GrantRow>,
    pub(super) counters: Counters,
}

/// The numbers MySQL's `AUTO_INCREMENT` columns hand out.
#[derive(Default)]
pub(super) struct Counters {
    order: u64,
    model_call: u64,
    grant: u64,
}

impl Counters {
    /// The order in which runs and questions were made across threads (`st_runs.id`,
    /// `st_questions.id`), for "oldest first".
    pub(super) fn next_order(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    /// `st_model_calls.id`.
    pub(super) fn next_model_call(&mut self) -> u64 {
        self.model_call += 1;
        self.model_call
    }

    /// `st_grants.id`.
    pub(super) fn next_grant(&mut self) -> u64 {
        self.grant += 1;
        self.grant
    }
}

/// One thread: its rows and its logs.
pub(super) struct ThreadState {
    pub(super) rows: ThreadRows,
    pub(super) log: ThreadLog,
}

impl ThreadState {
    /// Appends events straight to the log, for a write that cannot fail once it has started.
    pub(super) fn append_events(
        &mut self,
        now: DateTime<Utc>,
        run_id: Option<&RunId>,
        drafts: Vec<EventDraft>,
    ) -> Option<EventRange> {
        append(
            &mut self.rows.thread,
            &mut self.log.events,
            now,
            run_id,
            drafts,
        )
    }
}

/// A thread's rows, which a transaction copies.
#[derive(Clone)]
pub(super) struct ThreadRows {
    pub(super) thread: ThreadRecord,
    pub(super) runs: Vec<RunRow>,
    pub(super) tool_calls: Vec<ToolCallRecord>,
    pub(super) questions: Vec<QuestionRow>,
    pub(super) compactions: Vec<CompactionRecord>,
    pub(super) outbox: Vec<OutboxRow>,
}

#[derive(Clone)]
pub(super) struct RunRow {
    pub(super) order: u64,
    pub(super) run: RunRecord,
}

#[derive(Clone)]
pub(super) struct QuestionRow {
    pub(super) order: u64,
    pub(super) question: QuestionRecord,
}

/// A row of `st_observer_outbox`.
#[derive(Clone)]
pub(super) struct OutboxRow {
    pub(super) run_id: RunId,
    pub(super) observer: String,
    pub(super) next_attempt_at: DateTime<Utc>,
    pub(super) attempt: u32,
    pub(super) last_error: Option<String>,
    pub(super) abandoned_at: Option<DateTime<Utc>>,
}

/// A thread's logs, in sequence order, and its model call rows (one per step: kept out of the
/// part a transaction copies, M-11). Pruned events and purged rows are gone from them.
#[derive(Default)]
pub(super) struct ThreadLog {
    pub(super) messages: Vec<StoredMessage>,
    pub(super) message_keys: HashMap<MessageKey, u64>,
    pub(super) events: Vec<StoredEvent>,
    pub(super) model_calls: Vec<ModelCallRecord>,
}

impl ThreadLog {
    pub(super) fn message(&self, seq: u64) -> Option<&StoredMessage> {
        let at = self.messages.partition_point(|message| message.seq < seq);
        self.messages.get(at).filter(|message| message.seq == seq)
    }

    fn message_mut(&mut self, seq: u64) -> Option<&mut StoredMessage> {
        let at = self.messages.partition_point(|message| message.seq < seq);
        self.messages
            .get_mut(at)
            .filter(|message| message.seq == seq)
    }
}

/// A row of `st_grants`.
#[derive(Clone)]
pub(super) struct GrantRow {
    pub(super) grant: Grant,
    /// The thread of `grant.question_id`, so that purging that thread can clear it (G6).
    pub(super) question_thread: Option<ThreadId>,
}

impl GrantRow {
    /// Not revoked and not expired at `now`.
    pub(super) fn is_live(&self, now: DateTime<Utc>) -> bool {
        self.grant.revoked_at.is_none() && self.grant.expires_at.is_none_or(|at| at > now)
    }
}

/// A remembered approval to write: a new row, or the renewal of the live row for the same
/// five things (G3).
pub(super) struct GrantPut {
    pub(super) agent: AgentKey,
    pub(super) key: String,
    /// '' for a call without an account.
    pub(super) account: String,
    /// `None`: anyone who asks (`any_requester`).
    pub(super) requested_by: Option<Author>,
    pub(super) thread: Option<ThreadId>,
    pub(super) granted_by: Author,
    pub(super) question: Option<(ThreadId, QuestionId)>,
    pub(super) expires_at: Option<DateTime<Utc>>,
}

impl World {
    /// Runs `f` on a copy of one thread and keeps what it did only if it succeeds. A thread
    /// that does not exist starts empty and is made by the commit (K1).
    pub(super) fn transact<T>(
        &mut self,
        thread_id: &ThreadId,
        now: DateTime<Utc>,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T>,
    ) -> Result<T> {
        let empty = ThreadLog::default();
        let (rows, log) = match self.threads.get(thread_id) {
            Some(thread) => (thread.rows.clone(), &thread.log),
            None => (ThreadRows::new(thread_id.clone(), now), &empty),
        };
        let mut tx = Tx {
            now,
            rows,
            log,
            grants: &self.grants,
            counters: &mut self.counters,
            new_messages: Vec::new(),
            new_keys: HashMap::new(),
            new_events: Vec::new(),
            activity_updates: Vec::new(),
            grant_puts: Vec::new(),
            new_model_calls: Vec::new(),
            model_call_ends: Vec::new(),
        };
        let value = f(&mut tx)?;
        let changes = tx.into_changes();
        self.commit(thread_id, changes);
        Ok(value)
    }

    fn commit(&mut self, thread_id: &ThreadId, changes: Changes) {
        let Changes {
            rows,
            new_messages,
            new_keys,
            new_events,
            activity_updates,
            grant_puts,
            new_model_calls,
            model_call_ends,
            now,
        } = changes;
        let thread = self
            .threads
            .entry(thread_id.clone())
            .or_insert_with(|| ThreadState {
                rows: rows.clone(),
                log: ThreadLog::default(),
            });
        thread.rows = rows;
        thread.log.messages.extend(new_messages);
        thread.log.message_keys.extend(new_keys);
        thread.log.events.extend(new_events);
        thread.log.model_calls.extend(new_model_calls);
        for (id, finish) in model_call_ends {
            if let Some(call) = thread.log.model_calls.iter_mut().find(|call| call.id == id) {
                end_model_call(call, finish, now);
            }
        }
        for (seq, content) in activity_updates {
            if let Some(activity) = thread
                .log
                .message_mut(seq)
                .and_then(|message| message.message.activity.as_mut())
            {
                activity.content = content;
            }
        }
        for put in grant_puts {
            self.put_grant(now, put);
        }
    }

    /// Writes a remembered approval, or renews the live row for the same five things (G3).
    pub(super) fn put_grant(&mut self, now: DateTime<Utc>, put: GrantPut) -> Grant {
        let requester = put.requested_by.as_ref().map(Author::id);
        let same = self.grants.iter_mut().find(|row| {
            let grant = &row.grant;
            grant.revoked_at.is_none()
                && grant.agent == put.agent
                && grant.key == put.key
                && grant.account.as_deref().unwrap_or_default() == put.account
                && grant.requested_by.as_ref().map(Author::id) == requester
                && grant.thread == put.thread
        });
        if let Some(row) = same {
            row.grant.granted_by = put.granted_by;
            row.grant.expires_at = put.expires_at;
            row.grant.question_id = put.question.as_ref().map(|(_, id)| id.clone());
            row.question_thread = put.question.map(|(thread, _)| thread);
            return row.grant.clone();
        }
        let grant = Grant {
            id: GrantId(self.counters.next_grant()),
            agent: put.agent,
            key: put.key,
            account: Some(put.account).filter(|account| !account.is_empty()),
            any_requester: put.requested_by.is_none(),
            requested_by: put.requested_by,
            thread: put.thread,
            granted_by: put.granted_by,
            question_id: put.question.as_ref().map(|(_, id)| id.clone()),
            created_at: now,
            expires_at: put.expires_at,
            revoked_at: None,
            revoked_by: None,
        };
        self.grants.push(GrantRow {
            grant: grant.clone(),
            question_thread: put.question.map(|(thread, _)| thread),
        });
        grant
    }
}

impl ThreadRows {
    fn new(thread_id: ThreadId, now: DateTime<Utc>) -> Self {
        Self {
            thread: ThreadRecord {
                thread_id,
                last_message_seq: 0,
                last_event_seq: 0,
                last_pruned_event_seq: 0,
                oldest_event_at: None,
                running_run: None,
                state: None,
                archived_at: None,
                deleted_at: None,
                created_at: now,
            },
            runs: Vec::new(),
            tool_calls: Vec::new(),
            questions: Vec::new(),
            compactions: Vec::new(),
            outbox: Vec::new(),
        }
    }

    pub(super) fn run(&self, run_id: &RunId) -> Option<&RunRecord> {
        self.runs
            .iter()
            .map(|row| &row.run)
            .find(|run| run.run_id == *run_id)
    }

    pub(super) fn run_row_mut(&mut self, run_id: &RunId) -> Option<&mut RunRow> {
        self.runs.iter_mut().find(|row| row.run.run_id == *run_id)
    }

    pub(super) fn run_mut(&mut self, run_id: &RunId) -> Option<&mut RunRecord> {
        self.runs
            .iter_mut()
            .map(|row| &mut row.run)
            .find(|run| run.run_id == *run_id)
    }

    pub(super) fn question(&self, question_id: &QuestionId) -> Option<&QuestionRecord> {
        self.questions
            .iter()
            .map(|row| &row.question)
            .find(|question| question.question_id == *question_id)
    }

    pub(super) fn question_mut(&mut self, question_id: &QuestionId) -> Option<&mut QuestionRecord> {
        self.questions
            .iter_mut()
            .map(|row| &mut row.question)
            .find(|question| question.question_id == *question_id)
    }

    pub(super) fn call_mut(
        &mut self,
        call_id: &stonetread_core::ToolCallId,
    ) -> Option<&mut ToolCallRecord> {
        self.tool_calls
            .iter_mut()
            .find(|call| call.tool_call_id == *call_id)
    }

    /// Archived or deleted: no run starts (K5).
    pub(super) fn is_closed(&self) -> bool {
        self.thread.archived_at.is_some() || self.thread.deleted_at.is_some()
    }

    fn pending(&self) -> impl Iterator<Item = &QuestionRecord> {
        self.questions
            .iter()
            .map(|row| &row.question)
            .filter(|question| question.status == QuestionStatus::Pending)
    }

    /// The agent has a pending blocking question in the thread (O3).
    pub(super) fn agent_waits(&self, agent: &AgentKey) -> bool {
        self.pending()
            .any(|question| question.blocking && question.agent == *agent)
    }

    /// The run asked a blocking question that is still pending: it has not ended (O4).
    pub(super) fn run_waits(&self, run_id: &RunId) -> bool {
        self.pending()
            .any(|question| question.blocking && question.run_id == *run_id)
    }

    /// Pending blocking approvals, inputs and retries: the thread's open interrupts.
    pub(super) fn open_interrupts(&self) -> Vec<Interrupt> {
        self.pending()
            .filter(|question| question.is_interrupt())
            .map(QuestionRecord::to_pending)
            .collect()
    }

    pub(super) fn interrupt_count(&self) -> usize {
        self.pending()
            .filter(|question| question.is_interrupt())
            .count()
    }

    /// Why a run cannot start now, or `None` if it can (O2, O3, O4, K5).
    pub(super) fn why_not_startable(&self, run: &RunRecord) -> Option<NotStartable> {
        if run.status != RunStatus::Queued {
            return Some(NotStartable::NotQueued);
        }
        if self.is_closed() {
            return Some(NotStartable::ThreadClosed);
        }
        if self.thread.running_run.is_some() {
            return Some(NotStartable::ThreadBusy);
        }
        if self.agent_waits(&run.agent) {
            return Some(NotStartable::AgentWaitsForAnswer);
        }
        let waits_for_run = run.starts_after.as_ref().is_some_and(|after| {
            let ongoing = self.run(after).is_some_and(|other| {
                matches!(other.status, RunStatus::Queued | RunStatus::Running)
            });
            ongoing || self.run_waits(after)
        });
        waits_for_run.then_some(NotStartable::WaitsForRun)
    }

    /// The queued run of this agent and requester (`uq_runs_one_queued`).
    pub(super) fn queued_run_of(
        &self,
        agent: &AgentKey,
        requester: Option<&Author>,
    ) -> Option<&RunRecord> {
        self.runs.iter().map(|row| &row.run).find(|run| {
            run.status == RunStatus::Queued
                && run.agent == *agent
                && run.requested_by.as_ref() == requester
        })
    }

    /// The pending client tool questions.
    pub(super) fn pending_client_tools_mut(&mut self) -> impl Iterator<Item = &mut QuestionRecord> {
        self.questions
            .iter_mut()
            .map(|row| &mut row.question)
            .filter(|question| {
                question.status == QuestionStatus::Pending
                    && question.kind == QuestionKind::ClientTool
            })
    }
}

/// One method's work on one thread.
pub(super) struct Tx<'w> {
    pub(super) now: DateTime<Utc>,
    pub(super) rows: ThreadRows,
    log: &'w ThreadLog,
    grants: &'w [GrantRow],
    counters: &'w mut Counters,
    new_messages: Vec<StoredMessage>,
    new_keys: HashMap<MessageKey, u64>,
    new_events: Vec<StoredEvent>,
    activity_updates: Vec<(u64, JsonObject)>,
    grant_puts: Vec<GrantPut>,
    new_model_calls: Vec<ModelCallRecord>,
    /// Rows of the log finished by this transaction: the row's id and how it ends.
    model_call_ends: Vec<(u64, ModelCallFinish)>,
}

/// What a transaction keeps when it commits.
struct Changes {
    rows: ThreadRows,
    new_messages: Vec<StoredMessage>,
    new_keys: HashMap<MessageKey, u64>,
    new_events: Vec<StoredEvent>,
    activity_updates: Vec<(u64, JsonObject)>,
    grant_puts: Vec<GrantPut>,
    new_model_calls: Vec<ModelCallRecord>,
    model_call_ends: Vec<(u64, ModelCallFinish)>,
    now: DateTime<Utc>,
}

impl Tx<'_> {
    fn into_changes(self) -> Changes {
        Changes {
            rows: self.rows,
            new_messages: self.new_messages,
            new_keys: self.new_keys,
            new_events: self.new_events,
            activity_updates: self.activity_updates,
            grant_puts: self.grant_puts,
            new_model_calls: self.new_model_calls,
            model_call_ends: self.model_call_ends,
            now: self.now,
        }
    }

    /// A new model call row (M2, B1).
    pub(super) fn add_model_call(&mut self, record: ModelCallRecord) {
        self.new_model_calls.push(record);
    }

    /// M3: finishes row `finish.id` if it is a row of `run_id`; another run's row, or none, is
    /// left alone.
    pub(super) fn finish_model_call(&mut self, run_id: &RunId, finish: ModelCallFinish) {
        let now = self.now;
        if let Some(call) = self
            .new_model_calls
            .iter_mut()
            .find(|call| call.id == finish.id && call.run_id == *run_id)
        {
            end_model_call(call, finish, now);
        } else if self
            .log
            .model_calls
            .iter()
            .any(|call| call.id == finish.id && call.run_id == *run_id)
        {
            self.model_call_ends.push((finish.id, finish));
        }
    }

    pub(super) fn thread_id(&self) -> ThreadId {
        self.rows.thread.thread_id.clone()
    }

    pub(super) fn next_order(&mut self) -> u64 {
        self.counters.next_order()
    }

    pub(super) fn next_model_call(&mut self) -> u64 {
        self.counters.next_model_call()
    }

    /// The sequence number of the message with this key, stored before or in this
    /// transaction.
    pub(super) fn seq_of(&self, key: &MessageKey) -> Option<u64> {
        self.new_keys
            .get(key)
            .or_else(|| self.log.message_keys.get(key))
            .copied()
    }

    /// Stores a message with the next sequence number, unless its key is already in the
    /// thread (K3, K4). The tool calls an assistant message made are rows of their own and are
    /// filled back in when it is read.
    pub(super) fn store_message(
        &mut self,
        mut message: Message,
        run_id: Option<&RunId>,
    ) -> Option<StoredMessage> {
        let key = message_key(&message);
        if self.seq_of(&key).is_some() {
            return None;
        }
        message.tool_calls.clear();
        self.rows.thread.last_message_seq += 1;
        let stored = StoredMessage {
            seq: self.rows.thread.last_message_seq,
            run_id: run_id.cloned(),
            created_at: self.now,
            message,
        };
        self.new_keys.insert(key, stored.seq);
        self.new_messages.push(stored.clone());
        Some(stored)
    }

    /// Replaces an activity message's content (the one rewrite storage.md allows, when a run
    /// finishes). An id that names no activity message changes nothing.
    pub(super) fn update_activity(&mut self, message_id: &MessageId, content: JsonObject) {
        let Some(seq) = self.seq_of(&(String::new(), message_id.clone())) else {
            return;
        };
        if let Some(message) = self
            .new_messages
            .iter_mut()
            .find(|message| message.seq == seq)
        {
            if let Some(activity) = message.message.activity.as_mut() {
                activity.content = content;
            }
        } else if self
            .log
            .message(seq)
            .is_some_and(|message| message.activity.is_some())
        {
            self.activity_updates.push((seq, content));
        }
    }

    /// Appends events with the next sequence numbers (K3).
    pub(super) fn append_events(
        &mut self,
        run_id: Option<&RunId>,
        drafts: Vec<EventDraft>,
    ) -> Option<EventRange> {
        append(
            &mut self.rows.thread,
            &mut self.new_events,
            self.now,
            run_id,
            drafts,
        )
    }

    /// Hands what this transaction did to the caller's plan, under the thread's lock, and
    /// appends the events it returns inside the run in progress or, when there is none, as a
    /// wrapping run with no run id (storage.md "run 밖의 소식"; R6, A10, X3). Nothing to tell:
    /// the plan is not called.
    pub(super) fn tell(&mut self, plan: EventPlan<'_>, news: Vec<ThreadNews>) {
        if news.is_empty() {
            return;
        }
        let moment = ThreadMoment {
            thread_id: self.thread_id(),
            running_run: self.rows.thread.running_run.clone(),
            open_interrupts: self.rows.open_interrupts(),
            news,
            finished_status: None,
        };
        let drafts = plan(&moment);
        self.append_events(moment.running_run.as_ref(), drafts);
    }

    pub(super) fn add_run(&mut self, run: RunRecord) {
        let order = self.next_order();
        self.rows.runs.push(RunRow { order, run });
    }

    pub(super) fn add_question(&mut self, question: QuestionRecord) {
        let order = self.next_order();
        self.rows.questions.push(QuestionRow { order, question });
    }

    /// The remembered approval exists, is not revoked and has not expired (S3).
    pub(super) fn grant_is_live(&self, grant_id: GrantId) -> bool {
        self.grants
            .iter()
            .any(|row| row.grant.id == grant_id && row.is_live(self.now))
    }

    /// Writes a remembered approval when the transaction commits (A5).
    pub(super) fn put_grant(&mut self, put: GrantPut) {
        self.grant_puts.push(put);
    }
}

fn append(
    thread: &mut ThreadRecord,
    events: &mut Vec<StoredEvent>,
    now: DateTime<Utc>,
    run_id: Option<&RunId>,
    drafts: Vec<EventDraft>,
) -> Option<EventRange> {
    if drafts.is_empty() {
        return None;
    }
    let first_seq = thread.last_event_seq + 1;
    for draft in drafts {
        thread.last_event_seq += 1;
        events.push(StoredEvent {
            seq: thread.last_event_seq,
            run_id: run_id.cloned(),
            event_type: draft.event_type,
            payload: draft.payload,
            created_at: now,
        });
    }
    // storage.md "이벤트 지우기": the first event written after a prune sets it again.
    if thread.oldest_event_at.is_none() {
        thread.oldest_event_at = Some(now);
    }
    Some(EventRange {
        first_seq,
        last_seq: thread.last_event_seq,
    })
}

/// A model call row's end: its usage and when (M3).
fn end_model_call(call: &mut ModelCallRecord, finish: ModelCallFinish, now: DateTime<Utc>) {
    call.usage = finish.usage;
    call.usage_estimated = finish.usage_estimated;
    call.detail = finish.detail;
    call.finished_at = Some(now);
}
