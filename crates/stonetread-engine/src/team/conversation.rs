//! The explicit, one-way transfers between a public conversation and a private task.
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, Collaboration, ExecutionScope, Message, MessageId, MessageQuery, Result, Role, RunId,
    StoredMessage, ThreadId,
};

use super::{Inner, TaskSnapshot, Team, invalid};

/// Per-request choices made by the application. All options default to off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent, opt-in settings"
)]
pub struct TaskOptions {
    /// Additional limits for each delegated task with the specified agent key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subtree_limits: BTreeMap<AgentKey, Collaboration>,
    /// Skills selected by the host for the root task, in first-selection order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Optional wall-clock limit for this task tree, measured from admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_timeout: Option<Duration>,
    /// Copy recent public text once, before the task instruction.
    pub inherit_context: bool,
    /// Store the root's final answer as an assistant message on completion.
    pub publish_result: bool,
    /// Sequence of an existing public question from this requester, if any.
    pub reply_to: Option<u64>,
    /// Never open a question for this task or its descendants.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refuse_questions: bool,
    /// Use this conversation's grants when checking a call made by the task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_thread_grants: bool,
    /// Allow the root task to share only explicit resource offers in this conversation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_resource_grants: bool,
}

impl TaskOptions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Limit each subtree led by a delegated task of `agent`. The task itself
    /// counts as one task at relative depth zero. Its descendants and their
    /// follow-ups share the task and model-step budgets, even across restarts.
    /// All enclosing limits still apply. A sibling starts its own subtree.
    ///
    /// Only `max_tasks`, `max_depth` and `max_steps` can be set here. Leave
    /// messaging and shared work at their defaults. The root controls both.
    /// Repeating a key replaces its earlier entry.
    #[must_use]
    pub fn subtree_limits(mut self, agent: impl Into<AgentKey>, limits: Collaboration) -> Self {
        self.subtree_limits.insert(agent.into(), limits);
        self
    }

    pub(super) fn validate(&self) -> Result<()> {
        for (agent, limits) in &self.subtree_limits {
            agent.validate()?;
            limits.validate()?;
            if limits.peer_messaging
                || limits.shared_tasks
                || limits.max_messages != Collaboration::new().max_messages
            {
                return Err(invalid(
                    "subtree limits only support task count, depth and model steps",
                ));
            }
        }
        if let Some(timeout) = self.task_timeout
            && !(Duration::from_millis(1)..=Duration::from_hours(366 * 24)).contains(&timeout)
        {
            return Err(invalid("task_timeout must be between 1 ms and 366 days"));
        }
        Ok(())
    }

    /// Select a skill for the root's first model input and subsequent turns.
    /// As for [`RunRequest::skill`](stonetread_core::RunRequest::skill), the
    /// host authorizes reading the instructions. Tool gates still apply.
    /// Children receive only the skills configured on their own agents.
    #[must_use]
    pub fn skill(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        if !self.skills.contains(&name) {
            self.skills.push(name);
        }
        self
    }

    /// Select several root skills in order. Repeated names are loaded once.
    #[must_use]
    pub fn skills<T: Into<String>>(self, names: impl IntoIterator<Item = T>) -> Self {
        names.into_iter().fold(self, Self::skill)
    }

    /// Set a fixed deadline for this task tree (1 ms to 366 days). Queueing,
    /// message waits and human decisions all count towards this limit.
    /// The runtime's operation timeout still bounds actual execution time.
    /// Reusing a request ID with the same options keeps the original deadline.
    /// By default the root uses the operation or subagent timeout with credit
    /// for eligible approval waits.
    #[must_use]
    pub const fn task_timeout(mut self, timeout: Duration) -> Self {
        self.task_timeout = Some(timeout);
        self
    }

    /// Disable new questions for unattended work. A valid grant can still apply.
    #[must_use]
    pub const fn refuse_questions(mut self, enabled: bool) -> Self {
        self.refuse_questions = enabled;
        self
    }

    /// Let this task tree use and remember matching grants in its parent conversation.
    /// This is independent of the runtime's permission to ask a person.
    #[must_use]
    pub const fn reuse_thread_grants(mut self, enabled: bool) -> Self {
        self.reuse_thread_grants = enabled;
        self
    }

    /// Let this root task use and remember resource-scoped approvals in its
    /// originating conversation. This does not enable ordinary thread grants,
    /// or pass this permission to delegated children. The gate must supply a
    /// [resource offer](stonetread_core::RememberOffer::for_resource) on each call.
    #[must_use]
    pub const fn reuse_resource_grants(mut self, enabled: bool) -> Self {
        self.reuse_resource_grants = enabled;
        self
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
    let TaskOptions {
        inherit_context,
        reply_to,
        ..
    } = team.options;
    if !inherit_context && reply_to.is_none() && question.is_none() {
        return Ok(());
    }
    let scope = ExecutionScope::from(thread);
    let head = inner.store.thread(&scope).await?;
    let through = reply_to.unwrap_or_else(|| head.as_ref().map_or(0, |t| t.last_message_seq));
    let before = if reply_to.is_some() {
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
        if !inherit_context {
            return Ok(());
        }
    }
    let after = if inherit_context {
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
    if reply_to.is_some() {
        let source = rows
            .pop()
            .filter(|m| {
                m.seq == through
                    && m.role == Role::User
                    && m.author.as_ref() == Some(&team.by)
                    && m.is_public_task_text()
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
            || !m.is_public_task_text()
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

#[derive(Clone)]
pub(super) enum TaskInput {
    Instruction(String, String),
    Question(Box<Message>),
}

impl TaskInput {
    pub fn parts(
        &mut self,
        by: &stonetread_core::Author,
        options: &TaskOptions,
    ) -> Result<(&str, &str, Option<&Message>)> {
        match self {
            Self::Instruction(request_id, text) => Ok((request_id, text, None)),
            Self::Question(message) => {
                if options.reply_to.is_some()
                    || message.author.as_ref().is_some_and(|a| a.id() != by.id())
                {
                    return Err(invalid(
                        "a new question must belong to the requester and cannot set reply_to",
                    ));
                }
                message.author = Some(by.clone());
                crate::engine::validate_messages(std::slice::from_ref(message.as_ref()))?;
                Ok((message.id.as_str(), message.text(), Some(message)))
            }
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
    let mut options = original.options.clone();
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

#[cfg(test)]
mod approval_tests {
    use super::*;
    use stonetread_core::{Author, Collaboration};

    #[test]
    fn old_tasks_do_not_gain_questions_or_grants_and_options_are_part_of_replay() {
        let team = Team::new(
            "r",
            "lead",
            &Author::user("sam"),
            "digest",
            Collaboration::new(),
            123,
        );
        let mut raw = serde_json::to_value(&team).unwrap();
        for field in ["delegated_approvals", "launched_by"] {
            raw.as_object_mut().unwrap().remove(field);
        }
        for field in ["charged", "pauses", "refuse_questions", "rejections"] {
            raw["jobs"]["r"].as_object_mut().unwrap().remove(field);
        }
        raw["options"] = serde_json::json!({
            "inherit_context":false, "publish_result":false, "reply_to":null
        });
        let original: Team = serde_json::from_value(raw).unwrap();
        assert!(!original.delegated_approvals && !original.options.reuse_thread_grants);
        assert!(!original.options.reuse_resource_grants);
        assert!(original.options.subtree_limits.is_empty());
        assert!(
            serde_json::to_value(&original.options)
                .unwrap()
                .get("subtree_limits")
                .is_none()
        );
        verify_replay(&original, &team, "r").unwrap();
        for options in [
            TaskOptions::new().task_timeout(Duration::from_hours(1)),
            TaskOptions::new().skill("notes"),
            TaskOptions::new().reuse_thread_grants(true),
            TaskOptions::new().reuse_resource_grants(true),
            TaskOptions::new().refuse_questions(true),
        ] {
            let mut candidate = team.clone();
            candidate.options = options;
            assert!(verify_replay(&original, &candidate, "r").is_err());
        }
    }
}
