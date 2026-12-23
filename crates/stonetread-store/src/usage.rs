//! Common projection for the two stores. Task state supplies identity, ancestry and
//! status only. All costs come from retained run rows, once per run in its scope.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use stonetread_core::{
    AgentKey, ExecutionScope, RunId, RunKind, RunStatus, RunTotals, RunUsage, TaskStatus,
    TaskUsage, TeamLink, ThreadId, ThreadUsage, Usage,
};

/// The public metadata in a task view. Deserializing only this subset also keeps
/// failures and private inputs out of the report.
#[derive(Deserialize)]
pub(crate) struct Task {
    pub id: String,
    pub root_id: String,
    pub parent_id: Option<String>,
    pub instance_id: String,
    pub agent: AgentKey,
    pub status: TaskStatus,
}

/// One run in a scope owned by the conversation, after requester filtering.
pub(crate) struct Run {
    pub scope: ExecutionScope,
    pub id: RunId,
    pub agent: AgentKey,
    pub status: RunStatus,
    pub totals: Option<RunTotals>,
    pub parent: Option<RunId>,
    pub team: Option<TeamLink>,
}

pub(crate) struct Report {
    thread: ThreadUsage,
    tasks: BTreeMap<String, TaskUsage>,
    parents: BTreeSet<RunId>,
}

impl Report {
    pub fn new(thread_id: &ThreadId, pending: bool) -> Self {
        Self {
            thread: ThreadUsage {
                thread_id: thread_id.clone(),
                usage: Usage::default(),
                active: pending,
                runs: Vec::new(),
                tasks: Vec::new(),
            },
            tasks: BTreeMap::new(),
            parents: BTreeSet::new(),
        }
    }

    pub fn task(&mut self, task: Task, active: bool) {
        self.thread.active |= active || !task.status.is_terminal();
        self.tasks.insert(
            task.id.clone(),
            TaskUsage {
                task_id: task.id,
                root_id: task.root_id,
                parent_id: task.parent_id,
                instance_id: task.instance_id,
                agent: task.agent,
                status: task.status,
                usage: Usage::default(),
                subtree_usage: Usage::default(),
                run_ids: Vec::new(),
            },
        );
    }

    /// Only query the private journal after checking the team and requester.
    pub fn task_scope(&self, task_id: &str) -> Option<ExecutionScope> {
        let instance = &self.tasks.get(task_id)?.instance_id;
        Some(ExecutionScope::standalone(&RunId::from(instance.as_str())))
    }

    /// Runs arrive in admission order, so a child cannot precede its parent. A task
    /// with several turns is grouped by its task ID, never just the instance ID.
    pub fn run(&mut self, run: Run) {
        let usage = run.totals.map(|totals| totals.usage);
        let kind = match (run.scope.standalone_root(), &run.team, &run.parent) {
            (None, None, None) => {
                self.parents.insert(run.id.clone());
                RunKind::Thread
            }
            (Some(_), None, Some(parent)) if self.parents.contains(parent) => RunKind::Subagent,
            (Some(instance), Some(link), None) => {
                let Some(task) = self.tasks.get_mut(&link.task) else {
                    return;
                };
                if link.thread != self.thread.thread_id
                    || link.root != task.root_id
                    || link.instance != task.instance_id
                    || instance.as_str() != task.instance_id
                    || run.agent != task.agent
                {
                    return;
                }
                task.run_ids.push(run.id.clone());
                if let Some(usage) = usage {
                    task.usage.add(usage);
                }
                RunKind::Team
            }
            _ => return,
        };
        if let Some(usage) = usage {
            self.thread.usage.add(usage);
        }
        self.thread.active |= !run.status.is_finished();
        self.thread.runs.push(RunUsage {
            run_id: run.id,
            agent: run.agent,
            status: run.status,
            kind,
            task_id: run.team.map(|link| link.task),
            parent_run_id: run.parent,
            steps: run.totals.map_or(0, |t| t.steps),
            usage,
        });
    }

    pub fn finish(mut self) -> ThreadUsage {
        // Add each task's direct cost to each visible ancestor exactly once. A
        // malformed historical link cannot cross teams or cause an endless walk.
        for id in self.tasks.keys().cloned().collect::<Vec<_>>() {
            let usage = self.tasks[&id].usage;
            let root = self.tasks[&id].root_id.clone();
            let mut next = Some(id);
            let mut seen = BTreeSet::new();
            while let Some(id) = next.take() {
                let Some(task) = self.tasks.get_mut(&id) else {
                    break;
                };
                if task.root_id != root || !seen.insert(id) {
                    break;
                }
                task.subtree_usage.add(usage);
                next.clone_from(&task.parent_id);
            }
        }
        self.thread.tasks = self.tasks.into_values().collect();
        self.thread
    }
}
