//! The explicit, one-way transfers between a public conversation and a private task.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stonetread_core::{
    ExecutionScope, Message, MessageId, MessageQuery, Result, Role, RunId, StoredMessage, ThreadId,
};

use super::{Inner, TaskSnapshot, Team, invalid};

/// Per-request choices made by the application. Both transfers default to off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TaskOptions {
    /// Copy recent public text once, before the task instruction.
    pub inherit_context: bool,
    /// Store the root's final answer as an assistant message on completion.
    pub publish_result: bool,
    /// Sequence of an existing public question from this requester, if any.
    pub reply_to: Option<u64>,
}

impl TaskOptions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Give the root the preceding public conversation, excluding tool and hidden data.
    #[must_use]
    pub const fn inherit_context(mut self, enabled: bool) -> Self {
        self.inherit_context = enabled;
        self
    }

    /// Authorize publishing the root's successful final answer to all participants.
    #[must_use]
    pub const fn publish_result(mut self, enabled: bool) -> Self {
        self.publish_result = enabled;
        self
    }

    /// Answer an already stored user message. The snapshot stops before this sequence.
    /// The source message ID is included in the published reply's `replyTo` metadata.
    #[must_use]
    pub const fn reply_to(mut self, seq: u64) -> Self {
        self.reply_to = Some(seq);
        self
    }
}

// Bound both the history query and the data copied into the reservation.
const RECENT: u64 = 64;
const TEXT_BYTES: usize = 64 * 1024;

/// Submitting a public question reserves the next sequence in the same write.
/// An intervening append forces the engine to recapture the background.
pub(super) async fn capture(
    inner: &Inner,
    thread: &ThreadId,
    team: &mut Team,
    question: Option<&Message>,
) -> Result<()> {
    let options = team.options;
    if !options.inherit_context && options.reply_to.is_none() && question.is_none() {
        return Ok(());
    }
    let scope = ExecutionScope::from(thread);
    let head = inner.store.thread(&scope).await?;
    let through = options
        .reply_to
        .unwrap_or_else(|| head.as_ref().map_or(0, |t| t.last_message_seq));
    let before = if options.reply_to.is_some() {
        through
            .checked_sub(1)
            .ok_or_else(|| invalid("reply_to must be a positive message sequence"))?
    } else {
        through
    };
    if let Some(question) = question {
        team.options.reply_to = Some(
            through
                .checked_add(1)
                .ok_or_else(|| invalid("thread sequence exhausted"))?,
        );
        team.source_id = Some(question.id.clone());
        if !options.inherit_context {
            return Ok(());
        }
    }
    let after = if options.inherit_context {
        before.saturating_sub(RECENT)
    } else {
        before
    };
    let query = MessageQuery::new(&scope)
        .after_seq(after)
        .through_seq(through)
        .roles([Role::User, Role::Assistant])
        .visible_only();
    let mut rows = inner.store.messages(&query).await?;
    if options.reply_to.is_some() {
        let source = rows
            .pop()
            .filter(|m| {
                m.seq == through
                    && m.role == Role::User
                    && m.author.as_ref() == Some(&team.by)
                    && m.visible
                    && m.for_agent.is_none()
                    && !m.incomplete
                    && m.in_context
            })
            .ok_or_else(|| invalid("reply_to must identify the requester's public question"))?;
        team.source_id = Some(source.message.id);
    }
    let running = head.as_ref().and_then(|t| t.running_run.as_ref());
    team.background = public_context(rows, after, before, running);
    Ok(())
}

fn public_context(
    rows: Vec<StoredMessage>,
    after: u64,
    before: u64,
    running: Option<&RunId>,
) -> Vec<Message> {
    let mut background: Vec<Message> = Vec::new();
    let mut remaining = TEXT_BYTES;
    // The newest messages are selected first. Remap reply links only when
    // their original public question also fits inside this private window.
    let mut replies: HashMap<MessageId, Vec<usize>> = HashMap::new();
    for row in rows.into_iter().rev() {
        let m = row.message;
        if row.seq <= after
            || row.seq > before
            || !m.visible
            || !m.in_context
            || m.for_agent.is_some()
            || m.incomplete
            || m.content.trim().is_empty()
            || !m.tool_calls.is_empty()
            || m.question_id.is_some()
            || row.run_id.as_ref().is_some_and(|id| running == Some(id))
        {
            continue;
        }
        let mut entry = match m.role {
            Role::User => Message::user(m.content),
            Role::Assistant => Message::assistant(m.content),
            _ => continue,
        };
        if entry.content.len() > remaining {
            entry
                .content
                .truncate(entry.content.floor_char_boundary(remaining));
        }
        if entry.content.is_empty() {
            break;
        }
        remaining -= entry.content.len();
        let local_id = format!("history-{}", row.seq);
        if m.role == Role::Assistant
            && m.id.as_str().starts_with(MessageId::TASK_RESULT_PREFIX)
            && let Some(source) = m.metadata.get("replyTo").and_then(|v| v.as_str())
        {
            replies
                .entry(MessageId::from(source))
                .or_default()
                .push(background.len());
        } else if m.role == Role::User
            && let Some(indices) = replies.remove(&m.id)
        {
            for index in indices {
                background[index]
                    .metadata
                    .insert("replyTo".into(), local_id.clone().into());
            }
        }
        entry.author = m.author;
        background.push(entry.id(local_id));
        if remaining == 0 {
            break;
        }
    }
    background.reverse();
    background
}

pub(super) fn result_id(id: &str) -> MessageId {
    MessageId::from(format!("{}{id}", MessageId::TASK_RESULT_PREFIX))
}

/// The publication and the terminal state share one revision and one commit.
pub(super) fn publication(team: &Team, previous: Option<&Team>) -> Result<Option<Message>> {
    let mut fresh = team.jobs.iter().filter(|(id, j)| {
        j.published
            && !previous
                .and_then(|old| old.jobs.get(*id))
                .is_some_and(|old| old.published)
    });
    let Some((_, job)) = fresh.next() else {
        return Ok(None);
    };
    if fresh.next().is_some() {
        return Err(invalid(
            "only one task result can be published per revision",
        ));
    }
    let view = &job.view;
    let text = completed_text(view)?;
    let mut message = Message::assistant(text)
        .id(result_id(&view.id))
        .author(view.agent.as_str())
        .metadata("taskId", view.id.as_str());
    if view.parent_id.is_none()
        && let Some(source) = &team.source_id
    {
        message = message.metadata("replyTo", source.as_str());
    }
    Ok(Some(message))
}

pub(super) fn completed_text(task: &TaskSnapshot) -> Result<&str> {
    task.result
        .as_deref()
        .filter(|s| task.status == super::TaskStatus::Completed && !s.trim().is_empty())
        .ok_or_else(|| invalid("task has no completed result"))
}

pub(super) enum TaskInput<'a> {
    Instruction { request_id: &'a str, text: &'a str },
    Question(&'a Message),
}

impl<'a> TaskInput<'a> {
    pub fn parts(&self) -> (&'a str, &'a str, Option<&'a Message>) {
        match self {
            Self::Instruction { request_id, text } => (request_id, text, None),
            Self::Question(message) => (message.id.as_str(), message.text(), Some(message)),
        }
    }
}

pub(super) fn fingerprint(message: &Message) -> Result<String> {
    let mut value = serde_json::to_value(message).map_err(|_| invalid("invalid task question"))?;
    value.sort_all_objects();
    Ok(hex::encode(Sha256::digest(value.to_string())))
}

pub(super) fn verify_replay(original: &Team, candidate: &Team, root: &str) -> Result<()> {
    let old = &original.job(root)?.view;
    let new = &candidate.job(root)?.view;
    let mut options = original.options;
    // For a new question this is the sequence assigned by the winning writer.
    if original.question_hash.is_some() {
        options.reply_to = None;
    }
    if old.agent != new.agent
        || old.instruction != new.instruction
        || original.by.id() != candidate.by.id()
        || original.question_hash != candidate.question_hash
        || options != candidate.options
    {
        return Err(invalid("task id was already used with a different request"));
    }
    Ok(())
}
