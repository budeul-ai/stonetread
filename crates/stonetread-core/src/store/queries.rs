//! Filters for reading a single execution scope. An explicit empty ID list matches
//! nothing. Empty attribute lists (roles and statuses) leave that attribute unrestricted.
use time::UtcDateTime;

use crate::{
    AgentKey, ExecutionScope, MessageId, QuestionId, QuestionKind, QuestionStatus, Role, RunId,
    RunStatus, ToolCallId, ToolCallStatus,
};

/// One bounded page of actionable tool questions, before host visibility checks.
#[derive(Debug, Clone)]
pub struct QuestionSearch {
    /// Match the account owner, falling back to the requesting user.
    /// Omit only for explicit scopes with a custom visibility policy.
    pub responder: Option<crate::Author>,
    /// Owning conversation, including work delegated from it.
    pub thread: Option<crate::ThreadId>,
    /// Exact asking run in its own journal.
    pub run: Option<crate::RunRef>,
    /// Exact task, not a tree or a reusable team journal.
    pub task: Option<String>,
    /// Persistent recipient bound by the host.
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// One type of question.
    pub kind: Option<QuestionKind>,
    /// Exclude expired questions at this store instant.
    pub now: UtcDateTime,
    /// Exclusive creation time and unique insertion order.
    pub after: Option<(UtcDateTime, u64)>,
    /// Restrict a final recheck to these store-local ordinals when nonempty.
    pub recheck: Vec<u64>,
    /// Maximum candidates to read.
    pub limit: u32,
}

/// Which messages to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MessageQuery {
    /// The thread.
    pub scope: ExecutionScope,
    /// After this message sequence number.
    pub after_seq: u64,
    /// Up to and including this one.
    pub through_seq: Option<u64>,
    /// Made by this run.
    pub run: Option<RunId>,
    /// Of these roles (RD7). Empty: any role (an attribute filter inside the thread).
    pub roles: Vec<Role>,
    /// Only messages the given agent reads, including its hidden messages.
    pub context_for: Option<AgentKey>,
    /// Only those a person sees.
    pub visible_only: bool,
    /// Lookup hint for a visible message with this exact ID and no agent target.
    /// A store may restrict the query to that key before applying the limit, or
    /// return its usual pages. Callers must still verify the ID and audience.
    /// Applications should use `Runtime::public_message` for a portable lookup.
    pub public_id_hint: Option<MessageId>,
    /// At most this many.
    pub limit: Option<u32>,
}

impl MessageQuery {
    /// Every message of the thread: no filter set.
    pub fn new(scope: impl Into<ExecutionScope>) -> Self {
        Self {
            scope: scope.into(),
            after_seq: 0,
            through_seq: None,
            run: None,
            roles: Vec::new(),
            context_for: None,
            visible_only: false,
            public_id_hint: None,
            limit: None,
        }
    }

    /// After this message sequence number.
    #[must_use]
    pub fn after_seq(mut self, seq: u64) -> Self {
        self.after_seq = seq;
        self
    }

    /// Up to and including this message sequence number.
    #[must_use]
    pub fn through_seq(mut self, seq: u64) -> Self {
        self.through_seq = Some(seq);
        self
    }

    /// Made by this run.
    #[must_use]
    pub fn run(mut self, run_id: impl Into<RunId>) -> Self {
        self.run = Some(run_id.into());
        self
    }

    /// Of these roles, added to those given before. Empty: any role.
    #[must_use]
    pub fn roles<I>(mut self, roles: I) -> Self
    where
        I: IntoIterator<Item = Role>,
    {
        self.roles.extend(roles);
        self
    }

    /// Apply [`Message::is_read_by`](crate::Message::is_read_by) before the limit.
    /// This is independent of whether a person sees the message.
    #[must_use]
    pub fn context_for(mut self, agent: impl Into<AgentKey>) -> Self {
        self.context_for = Some(agent.into());
        self
    }

    /// Only those a person sees.
    #[must_use]
    pub fn visible_only(mut self) -> Self {
        self.visible_only = true;
        self
    }

    /// At most this many.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Which tool calls to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolCallQuery {
    /// The thread.
    pub scope: ExecutionScope,
    /// These calls only (RD10). `None`: any call of the thread. `Some(list)`: these, and an
    /// empty list matches nothing.
    pub ids: Option<Vec<ToolCallId>>,
    /// Made by this run.
    pub run: Option<RunId>,
    /// Made by this agent's runs.
    pub agent: Option<AgentKey>,
    /// In these statuses. Empty: any status (an attribute filter inside the thread).
    pub statuses: Vec<ToolCallStatus>,
    /// Only calls without a result.
    pub without_result: bool,
}

impl ToolCallQuery {
    /// Every tool call of the thread: no filter set.
    pub fn new(scope: impl Into<ExecutionScope>) -> Self {
        Self {
            scope: scope.into(),
            ids: None,
            run: None,
            agent: None,
            statuses: Vec::new(),
            without_result: false,
        }
    }

    /// These calls only; an empty list matches nothing. Always sets `Some`, adding to ids
    /// given before.
    #[must_use]
    pub fn ids<I, T>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<ToolCallId>,
    {
        self.ids
            .get_or_insert_with(Vec::new)
            .extend(ids.into_iter().map(Into::into));
        self
    }

    /// Made by this run.
    #[must_use]
    pub fn run(mut self, run_id: impl Into<RunId>) -> Self {
        self.run = Some(run_id.into());
        self
    }

    /// Made by this agent's runs.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// In these statuses, added to those given before. Empty: any status.
    #[must_use]
    pub fn statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = ToolCallStatus>,
    {
        self.statuses.extend(statuses);
        self
    }

    /// Only calls without a result.
    #[must_use]
    pub fn without_result(mut self) -> Self {
        self.without_result = true;
        self
    }
}

/// Which questions to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QuestionQuery {
    /// The thread.
    pub scope: ExecutionScope,
    /// These questions only (RD10). `None`: any question of the thread. `Some(list)`: these,
    /// and an empty list matches nothing.
    pub ids: Option<Vec<QuestionId>>,
    /// In this status.
    pub status: Option<QuestionStatus>,
    /// Asked by this agent.
    pub agent: Option<AgentKey>,
    /// Of this call.
    pub tool_call: Option<ToolCallId>,
    /// Blocking or not.
    pub blocking: Option<bool>,
    /// Of this kind.
    pub kind: Option<QuestionKind>,
    /// Asked by this run.
    pub run: Option<RunId>,
}

impl QuestionQuery {
    /// Every question of the thread: no filter set.
    pub fn new(scope: impl Into<ExecutionScope>) -> Self {
        Self {
            scope: scope.into(),
            ids: None,
            status: None,
            agent: None,
            tool_call: None,
            blocking: None,
            kind: None,
            run: None,
        }
    }

    /// These questions only; an empty list matches nothing. Always sets `Some`, adding to ids
    /// given before.
    #[must_use]
    pub fn ids<I, T>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<QuestionId>,
    {
        self.ids
            .get_or_insert_with(Vec::new)
            .extend(ids.into_iter().map(Into::into));
        self
    }

    /// In this status.
    #[must_use]
    pub fn status(mut self, status: QuestionStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// Asked by this agent.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// Of this call.
    #[must_use]
    pub fn tool_call(mut self, tool_call_id: impl Into<ToolCallId>) -> Self {
        self.tool_call = Some(tool_call_id.into());
        self
    }

    /// Blocking or not.
    #[must_use]
    pub fn blocking(mut self, blocking: bool) -> Self {
        self.blocking = Some(blocking);
        self
    }

    /// Of this kind.
    #[must_use]
    pub fn kind(mut self, kind: QuestionKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Asked by this run.
    #[must_use]
    pub fn run(mut self, run_id: impl Into<RunId>) -> Self {
        self.run = Some(run_id.into());
        self
    }
}

/// Which runs to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RunQuery {
    /// The thread.
    pub scope: ExecutionScope,
    /// Of this agent.
    pub agent: Option<AgentKey>,
    /// In these statuses. Empty: any status (an attribute filter inside the thread).
    pub statuses: Vec<RunStatus>,
    /// Only runs whose `created_at` is strictly before this time.
    pub created_before: Option<UtcDateTime>,
    /// Ordered by `input_through_seq`, highest first (ties: the newer made first), instead of
    /// the order they were made (RD3).
    pub highest_input_first: bool,
    /// At most this many, after the order.
    pub limit: Option<u32>,
}

impl RunQuery {
    /// Every run of the thread: no filter set.
    pub fn new(scope: impl Into<ExecutionScope>) -> Self {
        Self {
            scope: scope.into(),
            agent: None,
            statuses: Vec::new(),
            created_before: None,
            highest_input_first: false,
            limit: None,
        }
    }

    /// Of this agent.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// In these statuses, added to those given before. Empty: any status.
    #[must_use]
    pub fn statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = RunStatus>,
    {
        self.statuses.extend(statuses);
        self
    }

    /// Only runs made strictly before this time.
    #[must_use]
    pub fn created_before(mut self, time: UtcDateTime) -> Self {
        self.created_before = Some(time);
        self
    }

    /// Ordered by `input_through_seq`, highest first (ties: the newer made first). With
    /// `.limit(1)`, the run that read the furthest into the thread.
    #[must_use]
    pub fn highest_input_first(mut self) -> Self {
        self.highest_input_first = true;
        self
    }

    /// At most this many, after the order.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

// Keep intercepting stores on their own messages implementation.
pub(super) async fn public_message(
    store: &(impl crate::Store + ?Sized),
    thread: &crate::ThreadId,
    id: &crate::MessageId,
) -> crate::Result<Option<crate::StoredMessage>> {
    use crate::{Error, ErrorCode, store::MAX_OUTPUT_PAGE_SCAN};
    thread.validate()?;
    id.validate()?;
    let mut query = MessageQuery::new(thread)
        .visible_only()
        .limit(MAX_OUTPUT_PAGE_SCAN);
    query.public_id_hint = Some(id.clone());
    // A projecting wrapper may filter an entire page after LIMIT. Without
    // exact lookups, bound the scan once and advance by source positions.
    let head = if store.supports_public_id_hint() {
        None
    } else {
        match store.thread(&query.scope).await? {
            None => return Ok(None),
            Some(record) if record.deleted_at.is_some() => {
                return Err(Error::new(
                    ErrorCode::ThreadDeleted,
                    "the conversation has been deleted",
                ));
            }
            Some(record) => Some(record.last_message_seq),
        }
    };
    let found = loop {
        if let Some(head) = head {
            if query.after_seq >= head {
                break None;
            }
            query.through_seq = Some(
                query
                    .after_seq
                    .saturating_add(u64::from(MAX_OUTPUT_PAGE_SCAN))
                    .min(head),
            );
        }
        let rows = store.messages(&query).await?;
        if rows.iter().any(|row| {
            row.seq <= query.after_seq || query.through_seq.is_some_and(|end| row.seq > end)
        }) {
            return Err(Error::store("unexpected conversation message position"));
        }
        if let Some(row) = rows
            .into_iter()
            .find(|row| &row.id == id && row.visible && row.for_agent.is_none())
        {
            break Some(row);
        }
        let Some(end) = query.through_seq else {
            break None;
        };
        query.after_seq = end;
    };
    Ok(found)
}
