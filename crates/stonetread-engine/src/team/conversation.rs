//! The explicit, one-way transfers between a public conversation and a private task.
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, Collaboration, ExecutionScope, FilePurpose, FileRef, Message, MessageId,
    MessageQuery, Result, Role, RunId, StoredMessage, TeamRecord, ThreadId,
};

use super::{Inner, TaskSnapshot, Team, invalid};

/// Per-request choices made by the application. All options default to off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent, opt-in settings"
)]
pub(super) struct TaskOptions {
    /// Host-selected assignee. Distinct from a team-local execution journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agent_instance: Option<stonetread_core::AgentInstanceId>,
    /// Host-selected assignees by candidate key. Does not enable delegation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) delegate_instances: BTreeMap<AgentKey, stonetread_core::AgentInstanceId>,
    /// Additional limits for each delegated task with the specified agent key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) subtree_limits: BTreeMap<AgentKey, Collaboration>,
    /// Exact subsets of the original question for the root's direct children.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) delegate_attachments: BTreeMap<AgentKey, Vec<FileRef>>,
    /// Skills selected by the host for the root task, in first-selection order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) skills: Vec<String>,
    /// Optional wall-clock limit for this task tree, measured from admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_timeout: Option<Duration>,
    /// Host-authorized file handoff on a model-launched root.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) inherit_attachments: bool,
    /// Copy recent public text once, before the task instruction.
    pub(super) inherit_context: bool,
    /// Store the root's final answer as an assistant message on completion.
    pub(super) publish_result: bool,
    /// Sequence of an existing public question from this requester, if any.
    pub(super) reply_to: Option<u64>,
    /// Never open a question for this task or its descendants.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) refuse_questions: bool,
    /// Use this conversation's grants when checking a call made by the task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) reuse_thread_grants: bool,
    /// Allow the root task to share only explicit resource offers in this conversation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) reuse_resource_grants: bool,
}

impl TaskOptions {
    pub(super) fn validate(
        &self,
        question: Option<&Message>,
        background: bool,
        store: &dyn stonetread_core::Store,
    ) -> Result<()> {
        if (self.reuse_thread_grants || self.reuse_resource_grants)
            && !store.supports_delegated_approvals()
        {
            return Err(invalid("store does not support delegated approvals"));
        }
        if self.inherit_attachments
            && (!background || self.inherit_context || self.reply_to.is_some())
        {
            return Err(invalid(
                "file handoff needs a host-authorized background start",
            ));
        }

        if let Some(id) = &self.agent_instance {
            id.validate()?;
        }
        for (key, id) in &self.delegate_instances {
            key.validate()?;
            id.validate()?;
        }
        for (agent, files) in &self.delegate_attachments {
            agent.validate()?;
            let mut source = question.into_iter().flat_map(Message::attachments);
            if files.is_empty() || !files.iter().all(|file| source.any(|item| item == file)) {
                return Err(invalid(
                    "delegated files must be a nonempty subset of the question in source order",
                ));
            }
        }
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
}

// Bound both the history query and the data copied into the reservation.
const RECENT: u64 = 64;
const TEXT_BYTES: usize = 64 * 1024;

/// Submitting a public question reserves the next sequence in the same write.
/// An intervening append forces the engine to recapture the background.
pub(super) async fn capture(
    inner: &Inner,
    thread: &ThreadId,
    agent: &AgentKey,
    team: &mut Team,
    question: Option<&Message>,
) -> Result<()> {
    if team.options.inherit_attachments {
        let missing = || invalid("missing or mismatched background source");
        let origin = team.origin.as_ref().ok_or_else(missing)?;
        let source = origin.source.as_ref().ok_or_else(missing)?;
        let query = MessageQuery::new(&origin.request.scope)
            .after_seq(source.seq.saturating_sub(1))
            .through_seq(source.seq)
            .roles([Role::User])
            .visible_only();
        let row = inner
            .store
            .messages(&query)
            .await?
            .pop()
            .filter(|row| {
                row.seq == source.seq
                    && row.id == source.message_id
                    && row.role == Role::User
                    && row.is_public_task_text()
                    && row.author.as_ref() == Some(&team.by)
            })
            .ok_or_else(missing)?;
        let root = team
            .jobs
            .values()
            .find(|job| job.view.parent_id.is_none())
            .ok_or_else(missing)?;
        if root.input != row.content {
            return Err(missing());
        }
        row.validate_parts()?;
        team.question_parts = row.message.parts;
        return Ok(());
    }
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
        crate::files::admit(
            inner,
            &scope,
            Some(&team.by),
            Some(agent),
            std::slice::from_ref(question),
        )
        .await?;
        team.options.reply_to = Some(
            through
                .checked_add(1)
                .ok_or_else(|| invalid("thread sequence exhausted"))?,
        );
        team.source_id = Some(question.id.clone());
        team.question_parts.clone_from(&question.parts);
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
    team.background = public_context(rows, after, before, running, team.source_id.as_ref());
    Ok(())
}

fn public_context(
    rows: Vec<StoredMessage>,
    after: u64,
    before: u64,
    running: Option<&RunId>,
    source_id: Option<&MessageId>,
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
            // Inheritance copies text only. Skip a file-only turn without
            // dropping earlier text from the selected window.
            || m.content.trim().is_empty()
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
        let mut local_id = format!("history-{}", row.seq);
        if source_id.is_some_and(|source| source.as_str() == local_id) {
            local_id.push_str("-context");
        }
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
pub(super) async fn publication(
    inner: &Inner,
    record: &TeamRecord,
    team: &mut Team,
    previous: Option<&Team>,
) -> Result<Option<Message>> {
    let mut fresh = team.jobs.iter_mut().filter(|(id, j)| {
        j.published
            && !previous
                .and_then(|old| old.jobs.get(*id))
                .is_some_and(|old| old.published)
    });
    let Some((id, job)) = fresh.next() else {
        return Ok(None);
    };
    if fresh.next().is_some() {
        return Err(invalid(
            "only one task result can be published per revision",
        ));
    }
    let view = &job.view;
    let text = completed_text(view)?;
    let files: Vec<_> = view.attachments().cloned().collect();
    if !files.is_empty()
        && let Err(error) = crate::files::check(
            inner,
            &job.file_context(record, &team.by, FilePurpose::Publish),
            &files,
        )
        .await
    {
        if error.code() == stonetread_core::ErrorCode::ShutDown
            || previous
                .and_then(|team| team.jobs.get(id))
                .is_some_and(|old| old.view.status.is_terminal())
        {
            return Err(error);
        }
        // Automatic publication lost authorization. Settle the private task
        // without publishing any part of its answer or rerunning the model.
        job.published = false;
        return Ok(None);
    }
    let mut message = Message::assistant(text)
        .with_parts(view.parts.clone())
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
        .filter(|s| {
            task.status == super::TaskStatus::Completed
                && (!s.trim().is_empty() || task.attachments().next().is_some())
        })
        .ok_or_else(|| invalid("task has no completed result"))
}

#[derive(Clone, PartialEq)]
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
            Self::Instruction(request_id, text) => Ok((
                request_id,
                super::state::instruction(text, options.inherit_attachments)?,
                None,
            )),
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
                if message.role != Role::User || !message.is_public_task_text() {
                    return Err(invalid("invalid public task question"));
                }
                let text = super::state::instruction(
                    message.text(),
                    message.attachments().next().is_some(),
                )?;
                Ok((message.id.as_str(), text, Some(message)))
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
        || original.launched_by != candidate.launched_by
        || original.origin != candidate.origin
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
        let request =
            super::super::TaskRequest::new("room", "lead", &Author::user("sam"), "r", "digest");
        for request in [
            request.clone().task_timeout(Duration::from_hours(1)),
            request.clone().skill("notes"),
            request.clone().reuse_thread_grants(true),
            request.clone().reuse_resource_grants(true),
            request.refuse_questions(true),
        ] {
            let mut candidate = team.clone();
            candidate.options = request.options;
            assert!(verify_replay(&original, &candidate, "r").is_err());
        }
    }
}
