//! What a `MemoryStore` keeps, and the transaction a method works in.
//!
//! An execution scope keeps mutable rows and append-only logs. A transaction works on a copy of
//! the rows and appends to the logs at commit. Conversation metadata exists only for named
//! threads.

use std::collections::{BTreeMap, HashMap};

use stonetread_core::{
    AgentKey, Author, CompactionRecord, EventDraft, EventPlan, EventRange, ExecutionScope, Grant,
    GrantId, Interrupt, JsonObject, Message, MessageId, ModelCallFinish, ModelCallRecord,
    NotStartable, QuestionId, QuestionKind, QuestionRecord, QuestionStatus, Result, RunId,
    RunRecord, RunStatus, StoredEvent, StoredMessage, ThreadMoment, ThreadNews, ThreadRecord,
    ToolCallRecord,
};
use time::UtcDateTime;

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

/// An author as a column keeps it: the id, without the display name (`requested_by`,
/// `answered_by`, `granted_by` are ids in the schema).
pub(super) fn id_only(author: &Author) -> Author {
    Author::new(author.id())
}

/// The whole store.
#[derive(Default)]
pub(super) struct World {
    pub(super) teams: BTreeMap<String, stonetread_core::TeamRecord>,
    pub(super) scopes: BTreeMap<ExecutionScope, ScopeState>,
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

/// One execution scope: its rows and its logs.
pub(super) struct ScopeState {
    pub(super) rows: ScopeRows,
    pub(super) log: ScopeLog,
}

impl ScopeState {
    /// Both expiry and deletion remove a prefix. Keep the cursor and the
    /// oldest remaining event in sync even between purge chunks.
    pub(super) fn remove_events(&mut self, count: usize) {
        if let Some(last) = self.log.events.drain(..count).next_back() {
            self.rows.last_pruned_event_seq = last.seq;
        }
        self.rows.oldest_event_at = self.log.events.first().map(|event| event.created_at);
    }

    /// Appends events straight to the log, for a write that cannot fail once it has started.
    pub(super) fn append_events(
        &mut self,
        now: UtcDateTime,
        run_id: Option<&RunId>,
        drafts: Vec<EventDraft>,
    ) -> Option<EventRange> {
        append(&mut self.rows, &mut self.log.events, now, run_id, drafts)
    }
}

/// The mutable rows a transaction copies.
#[derive(Clone)]
pub(super) struct ScopeRows {
    pub(super) scope: ExecutionScope,
    pub(super) conversation: Option<ConversationRow>,
    pub(super) admission: Option<[u8; 32]>,
    /// Both conversation and private journal IDs stay reserved after purge.
    pub(super) deleted_at: Option<UtcDateTime>,
    pub(super) dispatches: std::sync::Arc<
        BTreeMap<stonetread_core::MessageId, std::sync::Arc<crate::dispatch::Record>>,
    >,
    /// The scope of the run that delegated to this sub-agent's scope, until the parent's purge
    /// has removed this scope's contents (D2).
    pub(super) parent: Option<ExecutionScope>,
    pub(super) receipts: std::sync::Arc<BTreeMap<String, crate::receipt::Entry>>,
    pub(super) last_message_seq: u64,
    pub(super) last_event_seq: u64,
    pub(super) last_pruned_event_seq: u64,
    pub(super) oldest_event_at: Option<UtcDateTime>,
    pub(super) running_run: Option<RunId>,
    pub(super) state: Option<serde_json::Value>,
    pub(super) runs: Vec<RunRow>,
    /// Ordered by `(message_seq, ordinal)`. Each step appends calls for a new message.
    pub(super) tool_calls: Vec<ToolCallRecord>,
    pub(super) questions: Vec<QuestionRow>,
    pub(super) compactions: Vec<CompactionRecord>,
    pub(super) outbox: Vec<OutboxRow>,
}

#[derive(Clone)]
pub(super) struct ConversationRow {
    pub(super) archived_at: Option<UtcDateTime>,
    created: UtcDateTime,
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
    pub(super) created_at: UtcDateTime,
    pub(super) run_id: RunId,
    pub(super) observer: String,
    pub(super) next_attempt_at: UtcDateTime,
    pub(super) attempt: u32,
    pub(super) last_error: Option<String>,
    pub(super) abandoned_at: Option<UtcDateTime>,
}

/// A thread's logs, in sequence order, and its model call rows (one per step: kept out of the
/// part a transaction copies, M-11). Pruned events and purged rows are gone from them.
#[derive(Default)]
pub(super) struct ScopeLog {
    pub(super) messages: Vec<StoredMessage>,
    pub(super) message_keys: HashMap<MessageKey, u64>,
    pub(super) events: Vec<StoredEvent>,
    pub(super) model_calls: Vec<ModelCallRecord>,
}

impl ScopeLog {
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
    pub(super) question_thread: Option<ExecutionScope>,
}

impl GrantRow {
    /// Not revoked and not expired at `now`.
    pub(super) fn is_live(&self, now: UtcDateTime) -> bool {
        self.grant.revoked_at.is_none() && self.grant.expires_at.is_none_or(|at| at > now)
    }
}

/// A remembered approval to write: a new row, or the renewal of the live row for the same
/// five things (G3).
pub(super) struct GrantPut {
    pub(super) agent: AgentKey,
    pub(super) agent_instance: Option<stonetread_core::AgentInstanceId>,
    pub(super) key: String,
    /// '' for a call without an account.
    pub(super) account: String,
    pub(super) account_owner: Option<Author>,
    pub(super) target: Option<stonetread_core::ToolTarget>,
    /// `None`: anyone who asks (`any_requester`).
    pub(super) requested_by: Option<Author>,
    pub(super) thread: Option<ExecutionScope>,
    pub(super) granted_by: Author,
    pub(super) question: Option<(ExecutionScope, QuestionId)>,
    pub(super) expires_at: Option<UtcDateTime>,
}

impl World {
    /// The destination writes have been staged. The caller commits both
    /// journals and the team under this lock with no remaining fallible work.
    pub(super) fn bind_launch(
        &mut self,
        destination: &ExecutionScope,
        changes: &mut Changes,
        run: &stonetread_core::RunRef,
        call: stonetread_core::ToolCallId,
        root: String,
    ) -> Result<()> {
        let source = if &run.scope == destination {
            Some(&mut changes.rows)
        } else {
            self.scopes.get_mut(&run.scope).map(|s| &mut s.rows)
        };
        let row = source
            .and_then(|rows| rows.run_mut(&run.run_id))
            .ok_or_else(|| stonetread_core::Error::store("missing launch writer"))?;
        row.request.task_roots.insert(call, root);
        Ok(())
    }

    /// Runs `f` on a copy of one thread and keeps what it did only if it succeeds. A thread
    /// that does not exist starts empty and is made by the commit (K1).
    pub(super) fn transact<T>(
        &mut self,
        scope: &ExecutionScope,
        now: UtcDateTime,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T>,
    ) -> Result<T> {
        let (value, changes) = self.stage(scope, now, f)?;
        self.commit(scope, changes);
        Ok(value)
    }

    /// Stage one journal without publishing its events. Closing an owner and
    /// its private approval journals must succeed or roll back together.
    pub(super) fn stage<T>(
        &mut self,
        scope: &ExecutionScope,
        now: UtcDateTime,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T>,
    ) -> Result<(T, Changes)> {
        let empty = ScopeLog::default();
        let (rows, log) = match self.scopes.get(scope) {
            Some(thread) => (thread.rows.clone(), &thread.log),
            None => (ScopeRows::new(scope.clone(), now), &empty),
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
        Ok((value, tx.into_changes()))
    }

    pub(super) fn commit(&mut self, scope: &ExecutionScope, changes: Changes) {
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
            .scopes
            .entry(scope.clone())
            .or_insert_with(|| ScopeState {
                rows: rows.clone(),
                log: ScopeLog::default(),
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
    pub(super) fn put_grant(&mut self, now: UtcDateTime, put: GrantPut) -> Grant {
        let requester = put.requested_by.as_ref().map(Author::id);
        let same = self.grants.iter_mut().find(|row| {
            let grant = &row.grant;
            grant.revoked_at.is_none()
                && grant.agent == put.agent
                && grant.agent_instance == put.agent_instance
                && grant.key == put.key
                && grant.account.as_deref().unwrap_or_default() == put.account
                && grant.account_owner == put.account_owner
                && grant.target == put.target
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
            agent_instance: put.agent_instance,
            key: put.key,
            account: Some(put.account).filter(|account| !account.is_empty()),
            account_owner: put.account_owner,
            target: put.target,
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

impl ScopeRows {
    pub(super) fn check_assignee(
        &self,
        agent: &AgentKey,
        request: &stonetread_core::StoredRunRequest,
    ) -> Result<()> {
        if self.scope.conversation_id().is_some()
            && let Some(first) = self.runs.iter().find(|row| row.run.agent == *agent)
        {
            crate::rules::check_assignee(
                request,
                first
                    .run
                    .request
                    .agent_instance
                    .as_ref()
                    .map_or("", stonetread_core::AgentInstanceId::as_str),
            )?;
        }
        Ok(())
    }

    fn new(scope: ExecutionScope, now: UtcDateTime) -> Self {
        let conversation = scope.conversation_id().map(|_| ConversationRow {
            archived_at: None,
            created: now,
        });
        Self {
            scope,
            conversation,
            admission: None,
            deleted_at: None,
            dispatches: std::sync::Arc::default(),
            parent: None,
            receipts: std::sync::Arc::default(),
            last_message_seq: 0,
            last_event_seq: 0,
            last_pruned_event_seq: 0,
            oldest_event_at: None,
            running_run: None,
            state: None,
            runs: Vec::new(),
            tool_calls: Vec::new(),
            questions: Vec::new(),
            compactions: Vec::new(),
            outbox: Vec::new(),
        }
    }

    pub(super) fn thread_record(&self) -> Option<ThreadRecord> {
        let conversation = self.conversation.as_ref()?;
        Some(ThreadRecord {
            scope: self.scope.clone(),
            last_message_seq: self.last_message_seq,
            last_event_seq: self.last_event_seq,
            last_pruned_event_seq: self.last_pruned_event_seq,
            oldest_event_at: self.oldest_event_at,
            running_run: self.running_run.clone(),
            state: self.state.clone(),
            archived_at: conversation.archived_at,
            deleted_at: self.deleted_at,
            created_at: conversation.created,
        })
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

    pub(super) fn mark_deleted(&mut self, now: UtcDateTime) {
        self.deleted_at.get_or_insert(now);
        self.state = None;
    }

    pub(super) fn archived(&self) -> bool {
        self.conversation
            .as_ref()
            .is_some_and(|row| row.archived_at.is_some())
    }

    /// Archived or deleted: no run starts (K5).
    pub(super) fn is_closed(&self) -> bool {
        self.deleted_at.is_some() || self.archived()
    }

    fn pending(&self) -> impl Iterator<Item = &QuestionRecord> {
        self.questions
            .iter()
            .map(|row| &row.question)
            .filter(|question| question.status == QuestionStatus::Pending)
    }

    /// The agent has a pending blocking question in the thread, a `subagent` one included (O3).
    pub(super) fn agent_waits(&self, agent: &AgentKey) -> bool {
        self.pending()
            .any(|question| question.blocking && question.agent == *agent)
    }

    /// The run has a pending `subagent` question: a sub-agent still works for it (A11, X2).
    pub(super) fn subagents_wait(&self, run_id: &RunId) -> bool {
        self.pending()
            .any(|question| question.kind == QuestionKind::Subagent && question.run_id == *run_id)
    }

    /// The thread has a pending `subagent` question (V4).
    pub(super) fn any_subagent_waits(&self) -> bool {
        self.pending()
            .any(|question| question.kind == QuestionKind::Subagent)
    }

    /// What the run of a dispatch step still waits for.
    pub(super) fn step_waits(&self, run_id: &RunId) -> crate::dispatch::Waits {
        let (mut pending, mut for_input) = (0, 0);
        for question in self.pending() {
            if question.blocking && question.run_id == *run_id {
                pending += 1;
                for_input += usize::from(question.kind != QuestionKind::Subagent);
            }
        }
        crate::dispatch::Waits::of(pending, for_input)
    }

    /// The run asked a blocking question that is still pending: it has not ended (O4).
    pub(super) fn run_waits(&self, run_id: &RunId) -> bool {
        self.pending()
            .any(|question| question.blocking && question.run_id == *run_id)
    }

    /// A POST can also be blocked by a tool result still owed by the client.
    pub(super) fn response_questions(&self) -> Vec<stonetread_core::PendingQuestion> {
        self.pending()
            .filter(|q| q.blocking && q.kind != QuestionKind::Subagent)
            .map(QuestionRecord::to_pending)
            .collect()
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

    /// Check the same wait at admission and when a worker starts the queued child.
    pub(super) fn waits_for_child(
        &self,
        parent: &stonetread_core::SubagentParent,
        now: UtcDateTime,
    ) -> bool {
        self.question(parent.question_id()).is_some_and(|question| {
            question.kind == QuestionKind::Subagent
                && question.status == QuestionStatus::Pending
                && question.run_id == *parent.run_id()
                && question.tool_call_id.as_ref() == Some(parent.tool_call_id())
                && question.expires_at.is_some_and(|at| at > now)
        })
    }

    /// Why a run cannot start now, or `None` if it can (O2, O3, O4, K5).
    pub(super) fn why_not_startable(
        &self,
        world: &World,
        run: &RunRecord,
        now: UtcDateTime,
    ) -> Option<NotStartable> {
        if run.status != RunStatus::Queued {
            return Some(NotStartable::NotQueued);
        }
        if self.is_closed() {
            return Some(NotStartable::ThreadClosed);
        }
        // A reservation can sit in the queue while its owner is archived, stopped
        // or timed out. The parent and its private journal share this world lock.
        if let Some(scope) = &self.parent {
            let Some(parent) = world.scopes.get(scope) else {
                return Some(NotStartable::ThreadClosed);
            };
            if parent.rows.is_closed() {
                return Some(NotStartable::ThreadClosed);
            }
            if let Some(link) = &run.request.subagent_parent
                && !parent.rows.waits_for_child(link, now)
            {
                return Some(NotStartable::NotQueued);
            }
        }
        if self.running_run.is_some() {
            return Some(NotStartable::ThreadBusy);
        }
        if self.agent_waits(&run.agent) {
            return Some(NotStartable::AgentWaitsForAnswer);
        }
        if let Some(id) = &run.request.dispatch_id
            && !self
                .dispatches
                .get(id)
                .is_some_and(|plan| plan.ready_for(&run.run_id))
        {
            return Some(NotStartable::NotQueued);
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
                && run.request.dispatch_id.is_none()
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
    pub(super) now: UtcDateTime,
    pub(super) rows: ScopeRows,
    log: &'w ScopeLog,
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
pub(super) struct Changes {
    rows: ScopeRows,
    new_messages: Vec<StoredMessage>,
    new_keys: HashMap<MessageKey, u64>,
    new_events: Vec<StoredEvent>,
    activity_updates: Vec<(u64, JsonObject)>,
    grant_puts: Vec<GrantPut>,
    new_model_calls: Vec<ModelCallRecord>,
    model_call_ends: Vec<(u64, ModelCallFinish)>,
    now: UtcDateTime,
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

    pub(super) fn scope(&self) -> ExecutionScope {
        self.rows.scope.clone()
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
        message: Message,
        run_id: Option<&RunId>,
    ) -> Result<Option<StoredMessage>> {
        self.put_message(message, run_id, false)
    }

    /// A message of the engine's own input outside a run (a sub-agent's result, A11): it may
    /// have a server id.
    pub(super) fn store_server_message(
        &mut self,
        message: Message,
    ) -> Result<Option<StoredMessage>> {
        self.put_message(message, None, true)
    }

    fn put_message(
        &mut self,
        mut message: Message,
        run_id: Option<&RunId>,
        server: bool,
    ) -> Result<Option<StoredMessage>> {
        let key = message_key(&message);
        let existing = self.seq_of(&key).and_then(|seq| {
            self.log
                .message(seq)
                .or_else(|| self.new_messages.iter().find(|stored| stored.seq == seq))
        });
        crate::rules::check_message_owner(
            &message,
            run_id.is_some() || server,
            existing.map(|stored| {
                (
                    stored.role.as_str(),
                    stored.run_id.as_ref() == run_id,
                    !stored.visible,
                )
            }),
        )?;
        if let Some(stored) = existing {
            crate::rules::check_message_files(&message, &stored.parts, &stored.deliverables)?;
            return Ok(None);
        }
        message.tool_calls.clear();
        self.rows.last_message_seq += 1;
        let stored = StoredMessage {
            seq: self.rows.last_message_seq,
            run_id: run_id.cloned(),
            created_at: self.now,
            message,
        };
        self.new_keys.insert(key, stored.seq);
        self.new_messages.push(stored.clone());
        Ok(Some(stored))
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
            &mut self.rows,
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
    pub(super) fn tell(&mut self, plan: EventPlan<'_>, news: Vec<ThreadNews>) -> Result<()> {
        if news.is_empty() {
            return Ok(());
        }
        let moment = ThreadMoment {
            scope: self.scope(),
            running_run: self.rows.running_run.clone(),
            open_interrupts: self.rows.open_interrupts(),
            news,
            finished_status: None,
        };
        let drafts = crate::checks::planned_events(plan, &moment)?;
        self.append_events(moment.running_run.as_ref(), drafts);
        Ok(())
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
    pub(super) fn grant_is_live(
        &self,
        start: &stonetread_core::ToolCallStart,
        request: &stonetread_core::StoredRunRequest,
    ) -> bool {
        self.grants.iter().any(|row| {
            let g = &row.grant;
            Some(g.id) == start.grant_id
                && g.agent_instance == request.agent_instance
                && row.is_live(self.now)
                && g.account.as_deref().unwrap_or_default()
                    == start.account.as_deref().unwrap_or_default()
                && g.account_owner == start.account_owner
                && g.target == start.target
        })
    }

    /// Writes a remembered approval when the transaction commits (A5).
    pub(super) fn put_grant(&mut self, put: GrantPut) {
        self.grant_puts.push(put);
    }
}

fn append(
    rows: &mut ScopeRows,
    events: &mut Vec<StoredEvent>,
    now: UtcDateTime,
    run_id: Option<&RunId>,
    drafts: Vec<EventDraft>,
) -> Option<EventRange> {
    if drafts.is_empty() {
        return None;
    }
    let first_seq = rows.last_event_seq + 1;
    for draft in drafts {
        rows.last_event_seq += 1;
        events.push(StoredEvent {
            seq: rows.last_event_seq,
            run_id: run_id.cloned(),
            event_type: draft.event_type,
            payload: draft.payload,
            created_at: now,
        });
    }
    // storage.md "이벤트 지우기": the first event written after a prune sets it again.
    if rows.oldest_event_at.is_none() {
        rows.oldest_event_at = Some(now);
    }
    Some(EventRange {
        first_seq,
        last_seq: rows.last_event_seq,
    })
}

/// A model call row's end: its usage and when (M3).
fn end_model_call(call: &mut ModelCallRecord, finish: ModelCallFinish, now: UtcDateTime) {
    call.usage = finish.usage;
    call.usage_estimated = finish.usage_estimated;
    call.detail = finish.detail;
    call.finished_at = Some(now);
}
