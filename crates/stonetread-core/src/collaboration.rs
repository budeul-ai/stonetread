//! Collaboration is opt-in. A task can span several runs and an agent instance
//! can take several tasks while retaining its private journal.

use crate::{Error, EventPlan, NewRun, Result, RunRequested, StoreFuture, ThreadId, ThreadNews};
use serde::{Deserialize, Serialize};

/// Limits shared across one tree, including all its continuations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collaboration {
    /// Allow peers in the same tree to communicate.
    pub peer_messaging: bool,
    /// Enable the shared work list.
    pub shared_tasks: bool,
    /// Total tasks including the root.
    pub max_tasks: u32,
    /// Total explicitly sent messages.
    pub max_messages: u32,
    /// Maximum distance from the root.
    pub max_depth: u32,
    /// Total model steps in the tree.
    pub max_steps: u32,
}
impl Default for Collaboration {
    fn default() -> Self {
        Self::new()
    }
}
impl Collaboration {
    /// Parent/child messaging only by default.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            peer_messaging: false,
            shared_tasks: false,
            max_tasks: 32,
            max_messages: 128,
            max_depth: 1,
            max_steps: 128,
        }
    }
    /// Allow messages between workers on this task.
    #[must_use]
    pub const fn peer_messaging(mut self, yes: bool) -> Self {
        self.peer_messaging = yes;
        self
    }
    /// Let teammates publish and claim work.
    #[must_use]
    pub const fn shared_tasks(mut self, yes: bool) -> Self {
        self.shared_tasks = yes;
        self
    }
    /// Bound the size of the tree.
    #[must_use]
    pub const fn max_tasks(mut self, value: u32) -> Self {
        self.max_tasks = value;
        self
    }
    /// Bound the number of messages in the tree.
    #[must_use]
    pub const fn max_messages(mut self, value: u32) -> Self {
        self.max_messages = value;
        self
    }
    /// Bound delegation depth.
    #[must_use]
    pub const fn max_depth(mut self, value: u32) -> Self {
        self.max_depth = value;
        self
    }
    /// Bound total model steps in the tree.
    #[must_use]
    pub const fn max_steps(mut self, value: u32) -> Self {
        self.max_steps = value;
        self
    }
    /// Validate the per-team limits for a fixed or resolved lead.
    pub fn validate(&self) -> Result<()> {
        if !(1..=256).contains(&self.max_tasks)
            || !(1..=1024).contains(&self.max_messages)
            || !(1..=16).contains(&self.max_depth)
            || !(1..=4096).contains(&self.max_steps)
        {
            return Err(Error::invalid_argument(
                "collaboration limits: tasks 1–256, messages 1–1024, depth 1–16, steps 1–4096",
            ));
        }
        Ok(())
    }
}

/// The persisted state of an asynchronous task across all its runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TaskStatus {
    Queued,
    Running,
    Waiting,
    /// A blocking approval or input needs an answer.
    WaitingInput,
    Completed,
    Failed,
    Cancelled,
    Expired,
}

impl TaskStatus {
    /// Terminal tasks cannot be restarted. A follow-up gets a fresh identity.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Expired
        )
    }
}

/// Original public question verified against the root task's requester.
/// A child cannot inherit this link by supplying a message ID in its model input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSource {
    /// ID in the conversation identified by the enclosing link or origin.
    pub message_id: crate::MessageId,
    /// Its position in the shared conversation.
    pub seq: u64,
}

/// Task address pinned to the run by the scheduler, never supplied by model input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamLink {
    pub thread: ThreadId,
    pub root: String,
    pub task: String,
    pub instance: String,
}

impl TeamLink {
    /// The root key shared by a task tree. A child appends a numeric suffix.
    /// This is a lookup hint. The stored task and requester still have to match.
    #[must_use]
    pub fn root_of(task_id: &str) -> &str {
        task_id.split_once('.').map_or(task_id, |(root, _)| root)
    }
}

/// Versioned scheduler state. A single CAS covers the mailbox, waits and reservations.
/// The engine bounds the number of tasks and the size of the serialized state.
#[derive(Debug, Clone)]
pub struct TeamRecord {
    pub thread: ThreadId,
    pub root: String,
    pub version: u64,
    pub active: bool,
    pub state: serde_json::Value,
}

/// Public transcript change committed with a team revision.
#[derive(Clone, Copy, Debug)]
pub enum TeamMessage<'a> {
    /// A newly submitted question. Reject the revision if its expected sequence
    /// is no longer next, so the engine can take a fresh snapshot.
    Question {
        seq: u64,
        message: &'a crate::Message,
    },
    /// An explicitly authorized final answer. Its reserved message ID and
    /// `taskId` metadata must identify the same task in this team.
    Answer(&'a crate::Message),
}

/// The host instruction in a checked team revision. The conversation owns the
/// idempotency key even when the addressed task is a child.
#[derive(Clone, Copy)]
pub struct TeamSteer<'a> {
    /// Authenticated sender.
    pub by: &'a crate::Author,
    /// Shared with keyed answers from this sender.
    pub request_id: &'a str,
    /// Exact task, including the suffix of a child or follow-up.
    pub target: &'a str,
    /// Accepted instruction before delivery.
    pub text: &'a str,
}

/// Persistence operations needed by the collaboration scheduler. Implementations
/// commit the parent binding and the revision check in the same transaction.
pub trait TeamStore: Send + Sync {
    /// Load a root by stable identity.
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>>;
    /// Fetch distinct requested roots, including settled trees. The engine
    /// verifies each identity against the authorized conversation.
    fn teams_by_root<'a>(&'a self, roots: &'a [String]) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            let mut rows = Vec::new();
            for root in roots {
                if let Some(team) = self.team(root).await? {
                    rows.push(team);
                }
            }
            Ok(rows)
        })
    }
    /// Page through all roots, active or settled, in the given conversations.
    /// Return distinct rows ordered by (thread, root), strictly after the cursor.
    /// A short page means exhaustion. The engine passes sorted, distinct IDs.
    fn teams_by_thread<'a>(
        &'a self,
        threads: &'a [ThreadId],
        after: Option<(&'a ThreadId, &'a str)>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            let mut rows = Vec::new();
            let mut remaining = limit;
            for thread in threads {
                if remaining == 0 {
                    break;
                }
                let root = match after {
                    Some((at, _)) if thread < at => continue,
                    Some((at, key)) if thread == at => key,
                    _ => "",
                };
                let page = self.teams(Some(thread), root, remaining).await?;
                if page.iter().any(|row| row.thread != *thread) {
                    return Err(Error::store("unexpected team conversation"));
                }
                remaining -= u32::try_from(page.len())
                    .ok()
                    .filter(|&len| len <= remaining)
                    .ok_or_else(|| Error::store("oversized team page"))?;
                rows.extend(page);
            }
            Ok(rows)
        })
    }
    /// List roots in a conversation, or active roots across conversations for recovery.
    fn teams<'a>(
        &'a self,
        thread: Option<&'a ThreadId>,
        after: &'a str,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>>;
    /// Insert at version zero or replace the exact version and increment it.
    /// Returns false on a concurrent change. The event plan runs only for a winning write.
    fn save_team<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, bool> {
        self.save_team_checked(record, news, plan, None)
    }
    /// With an origin, check the named foreground run in the owning thread under
    /// the same lock as the team write. Reject a stale attempt, expired lease,
    /// cancelled or finished run before writing state or publishing notifications.
    fn save_team_checked<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a crate::RunId, u32)>,
    ) -> StoreFuture<'a, bool>;
    /// Check a private turn in its own execution scope under the same transaction
    /// as the team write. For a host-authorized second conversation, also
    /// verify the foreground scope, requester and pinned launcher under lock.
    /// A model launch also reserves the tool call in the originating run's
    /// [`task_roots`](crate::StoredRunRequest::task_roots) map in the same write.
    /// The same call cannot reserve a different root after a restart. Return
    /// false for an exact retry so the engine can verify the stored assignment.
    /// The default rejects all cross-scope writes.
    fn save_team_for_run<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a crate::RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        match origin {
            None => self.save_team_checked(record, news, plan, None),
            Some((run, attempt)) if run.scope.conversation_id() == Some(&record.thread) => {
                self.save_team_checked(record, news, plan, Some((&run.run_id, attempt)))
            }
            Some(_) => Box::pin(async {
                Err(Error::invalid_argument(
                    "store cannot validate the private worker",
                ))
            }),
        }
    }

    /// Bind a steering ID and write its team revision in one transaction.
    /// Return false on a revision conflict, true for an exact replay, and an
    /// error for a reused key with a different target, command or content.
    fn save_team_with_steer<'a>(
        &'a self,
        _record: TeamRecord,
        _news: Vec<ThreadNews>,
        _plan: EventPlan<'a>,
        _steer: TeamSteer<'a>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support keyed steering",
            ))
        })
    }

    /// Reserve automatic publication (no message), atomically accept a public
    /// question with its task, or publish the completed answer. Return false on
    /// a revision or sequence race. Include only newly stored messages in news.
    /// Unsupported stores reject the option before accepting work.
    fn save_team_with_message<'a>(
        &'a self,
        _record: TeamRecord,
        _news: Vec<ThreadNews>,
        _plan: EventPlan<'a>,
        _message: Option<TeamMessage<'a>>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support shared task messages",
            ))
        })
    }

    /// Admit an engine-created run only while the reservation version is still current.
    fn admit_team_run<'a>(
        &'a self,
        request: NewRun,
        version: u64,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<RunRequested>>;
}
