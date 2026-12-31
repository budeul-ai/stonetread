//! Optional operation limits. Account from durable run and model-call rows, including previous
//! attempts and sibling continuations. A scope executes only one run at a time.

mod history;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use stonetread_core::{
    Agent, Error, ErrorCode, RunId, RunRecord, ToolCallId, ToolCallQuery, ToolCallStatus, Usage,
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
    // Reuse the scope selection when agent assembly also enables tool limits.
    // Drop the IDs before the live loop, without retaining agent snapshots.
    previous: Option<Vec<RunId>>,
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
        if settings.limits.operation_max_model_calls.is_none()
            && settings.limits.operation_max_tokens.is_none()
            && settings.limits.operation_timeout.is_none()
        {
            return Ok(Self::default());
        }
        let mut budget = Self {
            calls_left: settings.limits.operation_max_model_calls,
            token_limit: settings.limits.operation_max_tokens,
            ..Self::default()
        };
        let records = history::runs(owned).await?;
        if let Some(limit) = settings.limits.operation_timeout {
            let checking_at = Instant::now();
            let active = active_time(owned, &records).await?;
            budget.deadline = Some(checking_at + limit.saturating_sub(active));
        }
        let mut previous = Vec::new();
        for record in records {
            budget.account_model_usage(owned, &record).await?;
            if record.run_id != owned.record.run_id {
                previous.push(record.run_id);
            }
        }
        budget.previous = Some(previous);
        Ok(budget)
    }

    async fn account_model_usage(
        &mut self,
        owned: &OwnedRun,
        record: &RunRecord,
    ) -> Result<(), Exit> {
        // Progress restores this run's own tokens on takeover. Count model
        // reservations across all attempts, including those of this run.
        let prior = record.run_id != owned.record.run_id;
        let need_tokens = prior && self.token_limit.is_some();
        let mut spent = record.totals.map(|t| tokens(t.usage));
        if self.calls_left.is_some() || (need_tokens && spent.is_none()) {
            let reference = record.run_ref();
            let calls = read(|| owned.store.model_calls(&reference)).await?;
            if let Some(left) = &mut self.calls_left {
                // Step totals alone omit compactions. Old history may also
                // have been pruned before the active-team retention rule.
                let count = u32::try_from(calls.len()).unwrap_or(u32::MAX);
                let steps = record.totals.map_or(0, |t| t.steps);
                *left = left.saturating_sub(count.max(steps));
            }
            if need_tokens && spent.is_none() {
                spent = Some(
                    calls
                        .iter()
                        .map(|call| tokens(call.usage))
                        .fold(0, u64::saturating_add),
                );
            }
        }
        if prior && let (Some(left), Some(used)) = (&mut self.token_limit, spent) {
            *left = left.saturating_sub(used);
        }
        Ok(())
    }

    pub(crate) async fn load_tools(
        &mut self,
        owned: &OwnedRun,
        agent: &Agent,
    ) -> Result<ToolBudget, Exit> {
        ToolBudget::load(owned, agent, self.previous.take()).await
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

/// Count running intervals only. Queueing and waits between turns are free.
async fn active_time(owned: &OwnedRun, runs: &[RunRecord]) -> Result<Duration, Exit> {
    let now = read(|| owned.store.now()).await?;
    let elapsed = |run: &RunRecord| {
        run.started_at.map_or(Duration::ZERO, |start| {
            Duration::try_from(run.finished_at.unwrap_or(now) - start).unwrap_or_default()
        })
    };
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
    async fn load(
        owned: &OwnedRun,
        agent: &Agent,
        previous: Option<Vec<RunId>>,
    ) -> Result<Self, Exit> {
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
        let previous = match previous {
            Some(ids) => ids,
            None if history::has_previous(&owned.record) => history::runs(owned)
                .await?
                .into_iter()
                .map(|r| r.run_id)
                .filter(|id| id != current)
                .collect(),
            None => Vec::new(),
        };
        for id in previous {
            let query = ToolCallQuery::new(&owned.record.scope).run(id);
            for call in read(|| owned.store.tool_calls(&query)).await? {
                budget.charge(&call.name);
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
