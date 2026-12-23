//! Requester-scoped execution metadata. No messages, prompts, tool arguments, results,
//! errors, provider responses or team journals are part of this view.

use crate::{AgentKey, RunId, RunStatus, TaskStatus, ThreadId, Usage};
use serde::{Deserialize, Serialize};

/// How the run is related to its conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// An ordinary run, a continuation or a dispatch step in the conversation.
    Thread,
    /// A private run started through `delegate_task`.
    Subagent,
    /// A private turn of an asynchronous task.
    Team,
}

/// A retained run. A run ID is unique only within its execution scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunUsage {
    pub run_id: RunId,
    pub agent: AgentKey,
    pub status: RunStatus,
    pub kind: RunKind,
    /// The logical task owning this particular turn, for team runs only.
    pub task_id: Option<String>,
    /// The run that called `delegate_task`, for synchronous child runs only.
    pub parent_run_id: Option<RunId>,
    /// Steps recorded at finish, or zero before totals are available.
    pub steps: u32,
    /// Only a committed run total. Missing while running or if the run never started.
    pub usage: Option<Usage>,
}

/// The durable task status and the costs of all retained turns of that task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskUsage {
    pub task_id: String,
    pub root_id: String,
    pub parent_id: Option<String>,
    pub instance_id: String,
    pub agent: AgentKey,
    pub status: TaskStatus,
    /// Only this task's own turns, even when another task reused its instance.
    pub usage: Usage,
    /// This task's usage plus all of its descendants. Do not sum this across tasks.
    pub subtree_usage: Usage,
    /// In admission order. Empty before the first turn is admitted.
    pub run_ids: Vec<RunId>,
}

/// A requester's private turn IDs in one journal. A follow-up can reuse the
/// instance, so reading by instance alone would mix different tasks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskJournal {
    pub instance_id: String,
    pub run_ids: Vec<RunId>,
    pub status: TaskStatus,
    /// Cancellation or expiry can commit before the worker closes its last turn.
    pub unfinished: bool,
}

/// One consistent view of the requester's retained execution history in a conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadUsage {
    pub thread_id: ThreadId,
    /// The sum of the run totals below. Cached and reasoning tokens are subsets.
    pub usage: Usage,
    /// A run is queued or running, a delegation is pending, or a team is active.
    /// This does not change the idle rules of a conversation subscription.
    pub active: bool,
    /// One entry per run, across the conversation and its private scopes, in admission order.
    pub runs: Vec<RunUsage>,
    /// Logical asynchronous tasks, including those between turns, ordered by task ID.
    pub tasks: Vec<TaskUsage>,
}

impl ThreadUsage {
    /// Select one task and its turns from the same consistent snapshot.
    #[must_use]
    pub fn into_task_journal(self, task_id: &str) -> Option<TaskJournal> {
        let task = self.tasks.into_iter().find(|t| t.task_id == task_id)?;
        let unfinished = self
            .runs
            .iter()
            .any(|r| r.task_id.as_deref() == Some(task_id) && !r.status.is_finished());
        Some(TaskJournal {
            instance_id: task.instance_id,
            run_ids: task.run_ids,
            status: task.status,
            unfinished,
        })
    }
}
