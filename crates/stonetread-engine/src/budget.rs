//! Optional operation limits. Account from durable run and model-call rows, including previous
//! attempts and sibling continuations. A scope executes only one run at a time.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use stonetread_core::{Error, ErrorCode, RunQuery, RunRecord, Usage};
use tokio::time::Instant;

use crate::body::OwnedRun;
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
        let mut active = Duration::ZERO;
        let checking_at = Instant::now();
        let now = if settings.operation_timeout.is_some() {
            Some(read(|| owned.store.now()).await?)
        } else {
            None
        };
        let records = family(owned).await?;
        for record in records {
            if let (Some(now), Some(start)) = (now, record.started_at) {
                let end = record.finished_at.unwrap_or(now);
                active = active.saturating_add(Duration::try_from(end - start).unwrap_or_default());
            }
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
        budget.deadline = settings
            .operation_timeout
            .map(|limit| checking_at + limit.saturating_sub(active));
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
