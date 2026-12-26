//! Optional operation limits. Account from durable run and model-call rows, including previous
//! attempts and sibling continuations. A scope executes only one run at a time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use stonetread_core::{
    Agent, Error, ErrorCode, RunQuery, RunRecord, ToolCallId, ToolCallQuery, ToolCallStatus, Usage,
};
use tokio::time::Instant;

use crate::body::{OwnedRun, Ownership};
use crate::run_loop::{Exit, read};

#[derive(Default)]
pub(crate) struct Budget {
    calls_left: Option<u32>,
    /// Threshold for this run, after accounting for each earlier run's usage.
    token_limit: Option<u64>,
    pub(crate) deadline: Option<Instant>,
}

pub(crate) fn exhausted(what: &str) -> Error {
    Error::new(
        ErrorCode::BudgetExceeded,
        format!("the operation exhausted its {what} budget"),
    )
}

fn tokens(usage: Usage) -> u64 {
    usage.input_tokens.saturating_add(usage.output_tokens)
}

impl Budget {
    pub(crate) async fn load(owned: &OwnedRun) -> Result<Self, Exit> {
        let settings = &owned.settings;
        if settings.operation_max_model_calls.is_none()
            && settings.operation_max_tokens.is_none()
            && settings.operation_timeout.is_none()
        {
            return Ok(Self::default());
        }
        let mut budget = Self {
            calls_left: settings.operation_max_model_calls,
            token_limit: settings.operation_max_tokens,
            deadline: None,
        };
        let records = family(owned).await?;
        if let Some(limit) = settings.operation_timeout {
            let checking_at = Instant::now();
            let active = active_time(owned, &records).await?;
            budget.deadline = Some(checking_at + limit.saturating_sub(active));
        }
        for record in records {
            if budget.calls_left.is_some() || budget.token_limit.is_some() {
                let reference = record.run_ref();
                let calls = read(|| owned.store.model_calls(&reference)).await?;
                if let Some(left) = &mut budget.calls_left {
                    *left = left.saturating_sub(u32::try_from(calls.len()).unwrap_or(u32::MAX));
                }
                // The progress counter includes this run's own earlier attempts.
                if record.run_id != owned.record.run_id
                    && let Some(left) = &mut budget.token_limit
                {
                    for call in calls {
                        *left = left.saturating_sub(tokens(call.usage));
                    }
                }
            }
        }
        Ok(budget)
    }

    pub(crate) fn check_tokens(&self, current: Usage) -> Result<(), Exit> {
        if self
            .token_limit
            .is_some_and(|limit| tokens(current) >= limit)
        {
            return Err(Exit::Failed(exhausted("token")));
        }
        Ok(())
    }

    pub(crate) fn admit(&mut self, current: Usage) -> Result<(), Exit> {
        if self.calls_left == Some(0) {
            return Err(Exit::Failed(exhausted("model call")));
        }
        self.check_tokens(current)?;
        if let Some(left) = &mut self.calls_left {
            *left -= 1;
        }
        Ok(())
    }
}

/// A message resumes a task in a fresh turn, outside the previous run's
/// continuation chain. Charge its earlier execution once and leave the gaps
/// between turns free. A follow-up can reuse the journal with a new task ID.
async fn active_time(owned: &OwnedRun, runs: &[RunRecord]) -> Result<Duration, Exit> {
    let now = read(|| owned.store.now()).await?;
    let elapsed = |run: &RunRecord| {
        run.started_at.map_or(Duration::ZERO, |start| {
            Duration::try_from(run.finished_at.unwrap_or(now) - start).unwrap_or_default()
        })
    };
    if let Some(link) = &owned.record.request.team
        && !runs.iter().any(|run| run.run_id.as_str() == link.instance)
    {
        let query = RunQuery::new(&owned.record.scope).agent(owned.record.agent.clone());
        let turns = read(|| owned.store.runs(&query)).await?;
        return Ok(turns
            .iter()
            .filter(|r| {
                r.request.team.as_ref() == Some(link) && r.requested_by == owned.record.requested_by
            })
            .map(elapsed)
            .fold(Duration::ZERO, Duration::saturating_add));
    }
    Ok(runs
        .iter()
        .map(elapsed)
        .fold(Duration::ZERO, Duration::saturating_add))
}

/// Charge model requests in the order in which the step was stored, before gates or parallel
/// execution can reorder them. Decisions for pending calls on takeover have already been charged.
pub(crate) struct ToolBudget {
    remaining: Option<u32>,
    by_name: BTreeMap<String, u32>,
    pending: HashMap<ToolCallId, bool>,
}

impl ToolBudget {
    pub(crate) async fn load(owned: &OwnedRun, agent: &Agent) -> Result<Self, Exit> {
        let mut budget = Self {
            remaining: agent.max_tool_calls(),
            by_name: agent.tool_call_limits().clone(),
            pending: HashMap::new(),
        };
        if let Some(limits) = owned
            .record
            .agent_snapshot
            .as_ref()
            .and_then(|s| s.tool_budget.as_ref())
        {
            if let Some(total) = &limits.total {
                budget.remaining = Some(budget.remaining.map_or(*total, |v| v.min(*total)));
            }
            for (name, limit) in &limits.by_name {
                let entry = budget.by_name.entry(name.clone()).or_insert(*limit);
                *entry = (*entry).min(*limit);
            }
        }
        if budget.remaining.is_none() && budget.by_name.is_empty() {
            return Ok(budget);
        }
        let current = &owned.record.run_id;
        if owned.record.continues.is_some() {
            for run in family(owned).await? {
                if run.run_id != *current {
                    let query = ToolCallQuery::new(&run.scope).run(run.run_id);
                    for call in read(|| owned.store.tool_calls(&query)).await? {
                        budget.charge(&call.name);
                    }
                }
            }
        }
        if matches!(owned.ownership, Ownership::TakenOver(_)) {
            // RD2 gives (message_seq, ordinal) order, including finished siblings of pending calls.
            let query = ToolCallQuery::new(&owned.record.scope).run(current);
            for call in read(|| owned.store.tool_calls(&query)).await? {
                let allowed = budget.charge(&call.name);
                if call.status == ToolCallStatus::Pending {
                    budget.pending.insert(call.tool_call_id, allowed);
                }
            }
        }
        Ok(budget)
    }

    pub(crate) fn admit(&mut self, id: &ToolCallId, name: &str) -> bool {
        self.pending.remove(id).unwrap_or_else(|| self.charge(name))
    }

    fn charge(&mut self, name: &str) -> bool {
        let mut allowed = true;
        for left in [self.remaining.as_mut(), self.by_name.get_mut(name)]
            .into_iter()
            .flatten()
        {
            allowed &= *left > 0;
            *left = left.saturating_sub(1);
        }
        allowed
    }
}

/// Runs of the same operation. An ordinary new request starts its own budget in a shared thread.
async fn family(owned: &OwnedRun) -> Result<Vec<RunRecord>, Exit> {
    if owned.record.continues.is_none() {
        return Ok(vec![owned.record.clone()]);
    }
    let query = RunQuery::new(&owned.record.scope).agent(owned.record.agent.clone());
    let rows = read(|| owned.store.runs(&query)).await?;
    let parents: HashMap<_, _> = rows
        .iter()
        .map(|r| (&r.run_id, r.continues.as_ref()))
        .collect();
    let mut root = &owned.record.run_id;
    if !parents.contains_key(root) {
        return Err(Exit::Failed(Error::store(
            "the current operation run could not be found",
        )));
    }
    let mut seen = HashSet::new();
    while let Some(parent) = parents.get(root).copied().flatten() {
        if !seen.insert(root) || !parents.contains_key(parent) {
            return Err(Exit::Failed(Error::store(
                "an operation's continuation history is incomplete",
            )));
        }
        root = parent;
    }
    let root = root.clone();
    let mut children = HashMap::<_, Vec<_>>::new();
    for record in rows {
        children
            .entry(record.continues.clone())
            .or_default()
            .push(record);
    }
    let mut runs = children.remove(&None).unwrap_or_default();
    runs.retain(|record| record.run_id == root);
    let mut i = 0;
    while i < runs.len() {
        if let Some(next) = children.remove(&Some(runs[i].run_id.clone())) {
            runs.extend(next);
        }
        i += 1;
    }
    Ok(runs)
}
