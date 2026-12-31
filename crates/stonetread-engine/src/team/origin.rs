//! The originating model conversation and the host's task conversation can differ.
use super::{TaskHandle, decode, invalid, load, root_of, storage};
use crate::{RunHandle, run_loop::Live, tools::Exec, visibility};
use serde::{Deserialize, Serialize};
use stonetread_core::{AgentKey, Author, Error, Result, RunRef, TaskSource, ThreadId, ToolCallId};

/// Host-only correlation for a model-initiated task tree. No text or credentials.
/// The host authorizes both conversations before using these identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TaskOrigin {
    /// The actual turn that invoked the background tool.
    pub run: RunRef,
    /// The original request across blocking continuations.
    pub request: RunRef,
    /// The durable call identity in `run`.
    pub call: ToolCallId,
    /// A single verified public input in the model conversation, when unambiguous.
    pub source: Option<TaskSource>,
    /// Execution key of the foreground agent.
    pub launcher: AgentKey,
    /// Logical background binding, before host resolution.
    pub lead: AgentKey,
}

impl TaskOrigin {
    pub(super) async fn from_run(live: &Live, exec: &Exec, lead: &AgentKey) -> Result<Self> {
        let run = live.owned.record.run_ref();
        // begin_step can absorb a queued message since the worker was acquired.
        let record = visibility::read_run(live.store(), &run).await?;
        let by = record
            .requested_by
            .as_ref()
            .ok_or_else(|| invalid("missing requester"))?;
        let request = if record.continues.is_some() {
            let inner = live.owned.engine.upgrade().ok_or_else(Error::shut_down)?;
            RunHandle::new(&inner, &record).progress(by).await?.origin
        } else {
            run.clone()
        };
        // A later reader of a non-blocking reply is not the original
        // request's carrier. Never attribute its tool call to an older input.
        let source = record
            .request
            .source
            .filter(|_| record.continues.is_none() || request != run);
        Ok(Self {
            run,
            request,
            call: exec.key.clone(),
            source,
            launcher: record.agent,
            lead: lead.clone(),
        })
    }
}

impl TaskHandle {
    /// Return the root's foreground origin, including for a waiting child.
    /// Explicit submissions return `None`. Authenticate the requester first.
    /// This does not publish the result or grant access to the original thread.
    pub async fn origin(&self, by: &Author) -> Result<Option<TaskOrigin>> {
        by.validate()?;
        let record = load(&self.inner, root_of(&self.id)).await?;
        let team = decode(&record)?;
        if record.thread != self.thread || team.by != *by || !team.jobs.contains_key(&self.id) {
            return Err(invalid("unknown task"));
        }
        if let Some(origin) = &team.origin {
            let run = visibility::read_run(&self.inner.reads(), &origin.run).await?;
            if run.requested_by.as_ref() != Some(by)
                || run.request.task_roots.get(&origin.call) != Some(&record.root)
                || run.agent != origin.launcher
                || run.scope.conversation_id().is_none()
                || run.scope != origin.request.scope
            {
                return Err(invalid("unknown task"));
            }
        }
        visibility::ensure_thread(&*self.inner.store, &self.thread).await?;
        Ok(team.origin)
    }
}

impl RunHandle {
    /// Recover model-launched roots owned by `thread` for this request.
    /// Pass the host-selected task thread, which may differ from the run's.
    /// This follows the same blocking continuations as [`Self::progress`].
    /// Checks requester identity. The host must check current access to both
    /// conversations. No work is scheduled, resumed or published.
    pub async fn launched_tasks(&self, thread: &ThreadId, by: &Author) -> Result<Vec<TaskHandle>> {
        thread.validate()?;
        let source = self.scope.validate_conversation()?;
        let mut launches = Vec::new();
        let progress = self
            .read_progress(by, |row| {
                for (call, root) in &row.request.task_roots {
                    launches.push((row.run_ref(), call.clone(), root.clone()));
                }
            })
            .await?;
        let engine = self.engine();
        let inner = &engine.inner;
        let mut handles = Vec::new();
        for (run, call, root) in launches {
            let Some(record) = storage(inner)?.team(&root).await? else {
                continue;
            };
            if record.thread != *thread {
                continue;
            }
            let team = decode(&record)?;
            let valid = team.origin.as_ref().is_some_and(|o| {
                o.request == progress.origin
                    && o.run == run
                    && o.call == call
                    && o.launcher == progress.agent
            });
            let view = &team.job(&root)?.view;
            if !valid
                || team.by != *by
                || record.root != root
                || view.id != root
                || view.parent_id.is_some()
                || view.root_id != root
            {
                return Err(Error::store("invalid task launch link"));
            }
            handles.push(TaskHandle {
                inner: inner.clone(),
                thread: thread.clone(),
                id: root,
            });
        }
        visibility::ensure_thread(&*inner.store, source).await?;
        if source != thread {
            visibility::ensure_thread(&*inner.store, thread).await?;
        }
        Ok(handles)
    }
}
