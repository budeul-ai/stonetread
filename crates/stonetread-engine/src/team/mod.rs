//! Durable, opt-in task trees. A task handle is independent of the runs that
//! execute its turns. Each agent instance owns one private journal.
mod board;
mod commands;
mod foreground;
pub(crate) use foreground::foreground_specs;
mod scheduler;
mod state;

use std::sync::Arc;
use std::time::Duration;

use crate::engine::{Engine, Inner};
pub(crate) use commands::{before_step, execute, guard, specs};
pub(crate) use scheduler::{Scheduler, kick, sweep};
use sha2::{Digest, Sha256};
pub use state::{TaskSnapshot, TaskStatus};
use state::{Team, invalid, text};
use stonetread_core::{
    AgentKey, Author, Error, ErrorCode, Result, TeamRecord, TeamStore, ThreadId,
};

pub(crate) fn policies(
    agents: &[stonetread_core::Agent],
) -> Result<std::collections::HashMap<AgentKey, stonetread_core::Collaboration>> {
    let collaborators: std::collections::HashMap<_, _> = agents
        .iter()
        .filter_map(|agent| {
            agent
                .collaboration()
                .cloned()
                .map(|policy| (agent.key().clone(), policy))
        })
        .collect();
    for agent in agents {
        if let Some(target) = agent.background_agent()
            && !collaborators.contains_key(target)
        {
            return Err(Error::invalid_argument(format!(
                "background agent `{target}` must be registered with collaboration enabled"
            )));
        }
    }
    Ok(collaborators)
}

fn storage(inner: &Inner) -> Result<&dyn TeamStore> {
    inner
        .store
        .team_store()
        .ok_or_else(|| invalid("this store does not support agent teams"))
}

fn decode(record: &TeamRecord) -> Result<Team> {
    serde_json::from_value(record.state.clone())
        .map_err(|e| Error::store(format!("invalid stored team: {e}")))
}

pub(crate) async fn configuration(
    inner: &Inner,
    link: &stonetread_core::TeamLink,
) -> Result<(stonetread_core::Collaboration, u32)> {
    let team = decode(&load(inner, &link.root).await?)?;
    let depth = team.job(&link.task)?.depth;
    Ok((team.policy, depth))
}

async fn now_ms(inner: &Inner) -> Result<i64> {
    Ok(
        i64::try_from(inner.store.now().await?.unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
    )
}

async fn load(inner: &Inner, root: &str) -> Result<TeamRecord> {
    storage(inner)?
        .team(root)
        .await?
        .ok_or_else(|| invalid("unknown task"))
}

type Origin<'a> = Option<(&'a stonetread_core::RunRef, u32)>;

async fn save(
    inner: &Inner,
    mut record: TeamRecord,
    team: &Team,
    origin: Origin<'_>,
) -> Result<bool> {
    let previous = if record.version == 0 {
        None
    } else {
        Some(decode(&record)?)
    };
    let news = team
        .jobs
        .iter()
        .filter(|(id, j)| {
            previous
                .as_ref()
                .and_then(|old| old.jobs.get(*id))
                .is_none_or(|old| {
                    old.view.status != j.view.status
                        || old.view.progress.len() != j.view.progress.len()
                        || old.view.input_tokens != j.view.input_tokens
                        || old.view.output_tokens != j.view.output_tokens
                })
        })
        .map(|(_, j)| j.view.news())
        .collect();
    record.active = team.active();
    record.state = serde_json::to_value(team).map_err(|e| Error::store(e.to_string()))?;
    let written = storage(inner)?
        .save_team_for_run(
            record,
            news,
            &|moment| inner.translator.news(moment),
            origin,
        )
        .await?;
    if written {
        inner.notify();
    }
    Ok(written)
}

/// All mutations are pure and replayable on a lost compare-and-swap. Actual
/// execution is driven only from committed reservations.
async fn update<T>(
    inner: &Inner,
    root: &str,
    origin: Origin<'_>,
    edit: impl Fn(&mut Team, i64) -> Result<T>,
) -> Result<T> {
    for attempt in 0..64 {
        let record = load(inner, root).await?;
        let mut team = decode(&record)?;
        let now = now_ms(inner).await?;
        let result = edit(&mut team, now)?;
        team.resume_ready(now);
        if serde_json::to_value(&team).map_err(|e| Error::store(e.to_string()))? == record.state
            || save(inner, record, &team, origin).await?
        {
            return Ok(result);
        }
        tokio::time::sleep(Duration::from_millis(attempt.min(8))).await;
    }
    Err(Error::store("too much contention on the task"))
}

fn root_of(id: &str) -> &str {
    id.split_once('.').map_or(id, |(root, _)| root)
}

fn root_key(thread: &ThreadId, key: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(thread.as_str().as_bytes());
    hash.update([0]);
    hash.update(key.as_bytes());
    format!("team-{}", hex::encode(&hash.finalize()[..16]))
}

/// Stable reference to one logical task. The app authorizes the conversation
/// before returning a handle. Dropping it never cancels work.
#[derive(Clone)]
pub struct TaskHandle {
    inner: Arc<Inner>,
    thread: ThreadId,
    id: String,
}

impl TaskHandle {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn thread_id(&self) -> &ThreadId {
        &self.thread
    }

    /// The latest committed state of this task.
    pub async fn snapshot(&self) -> Result<TaskSnapshot> {
        let record = load(&self.inner, root_of(&self.id)).await?;
        if record.thread != self.thread {
            return Err(invalid("unknown task"));
        }
        Ok(decode(&record)?.job(&self.id)?.view.clone())
    }
    /// Wait for this task, independently of other work in the conversation.
    pub async fn wait(&self) -> Result<TaskSnapshot> {
        let mut changed = self.inner.changed.subscribe();
        loop {
            changed.mark_unchanged();
            match self.snapshot().await {
                Ok(view) if view.status.is_terminal() => return Ok(view),
                Err(e) if e.code() != ErrorCode::StoreFailed => return Err(e),
                _ => {}
            }
            self.inner.open()?;
            let _ = tokio::time::timeout(Duration::from_millis(500), changed.changed()).await;
        }
    }
    /// Idempotent instruction targeted at this task. No other request can
    /// absorb it, including another request by this author in this thread.
    pub async fn steer(&self, by: &Author, message_id: &str, message: &str) -> Result<()> {
        self.steer_from(by, message_id, message, None).await
    }
    async fn steer_from(
        &self,
        by: &Author,
        message_id: &str,
        message: &str,
        origin: Origin<'_>,
    ) -> Result<()> {
        self.inner.open()?;
        stonetread_core::MessageId::from(message_id).validate()?;
        let root = root_of(&self.id);
        let delivered = update(&self.inner, root, origin, |team, now| {
            if team.by.id() != by.id() {
                return Err(invalid("only the original requester can steer a task"));
            }
            let key = format!("user/{message_id}");
            let value = serde_json::json!([self.id, message]);
            if let Some(old) = team.receipts.get(&key) {
                return if old == &value {
                    Ok(true)
                } else {
                    Err(invalid(
                        "this message id already targets another task or instruction",
                    ))
                };
            }
            // Commit expiry before rejecting a new instruction. Replayed
            // receipts above still acknowledge earlier successful delivery.
            if team.job(&self.id)?.deadline <= now {
                team.expire(now);
                return Ok(false);
            }
            team.send(by.id(), &self.id, message, true)?;
            team.receipts.insert(key, value);
            Ok(true)
        })
        .await?;
        kick(&self.inner, root);
        if !delivered {
            return Err(invalid("task deadline elapsed"));
        }
        Ok(())
    }
    /// Stop this task and the work it owns. A late completion cannot reopen it.
    pub async fn cancel(&self) -> Result<()> {
        self.cancel_from(None).await
    }
    async fn cancel_from(&self, origin: Origin<'_>) -> Result<()> {
        self.inner.open()?;
        let root = root_of(&self.id);
        update(&self.inner, root, origin, |team, now| {
            team.expire(now);
            team.stop(&self.id, TaskStatus::Cancelled, None);
            Ok(())
        })
        .await?;
        scheduler::reconcile(&self.inner, root).await
    }
}

impl Engine {
    /// Start or reattach to a background collaboration. Submission does not
    /// depend on this process continuing to run after the commit.
    pub async fn start_task(
        &self,
        thread: &ThreadId,
        agent: AgentKey,
        by: &Author,
        request_id: &str,
        instruction: &str,
    ) -> Result<TaskHandle> {
        self.start_task_from(thread, agent, by, request_id, instruction, None)
            .await
    }
    async fn start_task_from(
        &self,
        thread: &ThreadId,
        agent: AgentKey,
        by: &Author,
        request_id: &str,
        instruction: &str,
        origin: Origin<'_>,
    ) -> Result<TaskHandle> {
        self.inner.open()?;
        thread.validate()?;
        agent.validate()?;
        by.validate()?;
        stonetread_core::MessageId::from(request_id).validate()?;
        text(instruction)?;
        let policy = self
            .inner
            .collaborators
            .get(&agent)
            .ok_or_else(|| invalid("enable collaboration on the team lead"))?;
        let root = root_key(thread, request_id);
        let now = now_ms(&self.inner).await?;
        let duration = self
            .inner
            .settings
            .operation_timeout
            .unwrap_or(self.inner.settings.subagent_timeout);
        let deadline = now.saturating_add(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX));
        let team = Team::new(
            &root,
            agent.as_str(),
            by,
            instruction,
            policy.clone(),
            deadline,
        );
        let record = TeamRecord {
            thread: thread.clone(),
            root: root.clone(),
            version: 0,
            active: true,
            state: serde_json::Value::Null,
        };
        if !save(&self.inner, record, &team, origin).await? {
            let previous = decode(&load(&self.inner, &root).await?)?;
            let old = &previous.job(&root)?.view;
            if old.agent != agent.as_str()
                || old.instruction != instruction
                || previous.by.id() != by.id()
            {
                return Err(invalid("task id was already used with a different request"));
            }
        }
        kick(&self.inner, &root);
        Ok(TaskHandle {
            inner: self.inner.clone(),
            thread: thread.clone(),
            id: root,
        })
    }
    /// Attach to an authorized task in the given conversation.
    pub async fn task_handle(&self, thread: &ThreadId, id: &str) -> Result<TaskHandle> {
        thread.validate()?;
        let handle = TaskHandle {
            inner: self.inner.clone(),
            thread: thread.clone(),
            id: id.into(),
        };
        handle.snapshot().await?;
        Ok(handle)
    }
    /// Application-level task history. Enforce the caller's access before displaying it.
    pub async fn tasks(&self, thread: &ThreadId) -> Result<Vec<TaskSnapshot>> {
        thread.validate()?;
        let mut tasks = Vec::new();
        let mut after = String::new();
        loop {
            let page = storage(&self.inner)?
                .teams(Some(thread), &after, 32)
                .await?;
            for record in &page {
                after.clone_from(&record.root);
                tasks.extend(decode(record)?.jobs.into_values().map(|j| j.view));
            }
            if page.len() < 32 {
                break;
            }
        }
        Ok(tasks)
    }

    pub(crate) async fn stop_teams(&self, thread: &ThreadId) -> Result<()> {
        if self.inner.store.team_store().is_none() {
            return Ok(());
        }
        for task in self.tasks(thread).await? {
            if task.parent_id.is_none() && !task.status.is_terminal() {
                self.task_handle(thread, &task.id).await?.cancel().await?;
            }
        }
        Ok(())
    }
}
