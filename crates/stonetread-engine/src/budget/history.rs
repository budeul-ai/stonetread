//! Resolve the accounting boundary before summing model calls, running time
//! or tool calls. The current attempt is part of the current run.
use crate::body::OwnedRun;
use crate::run_loop::{Exit, read};
use std::collections::{HashMap, HashSet};
use stonetread_core::{Error, RunQuery, RunRecord};

pub(super) fn has_previous(record: &RunRecord) -> bool {
    record.continues.is_some()
        || record
            .request
            .team
            .as_ref()
            .is_some_and(|link| link.instance != record.run_id.as_str())
}

pub(super) async fn runs(owned: &OwnedRun) -> Result<Vec<RunRecord>, Exit> {
    let current = &owned.record;
    if !has_previous(current) {
        return Ok(vec![current.clone()]);
    }
    let query = RunQuery::new(&current.scope).agent(current.agent.clone());
    let mut rows = read(|| owned.store.runs(&query)).await?;
    // Event and message turns have no continues link. A follow-up shares
    // the same journal but has a different task ID and a fresh budget.
    if let Some(link) = &current.request.team {
        rows.retain(|r| {
            r.request.team.as_ref() == Some(link) && r.requested_by == current.requested_by
        });
    }
    let parents: HashMap<_, _> = rows
        .iter()
        .map(|r| (&r.run_id, r.continues.as_ref()))
        .collect();
    let mut root = &current.run_id;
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
    if current.request.team.is_some() {
        return Ok(rows);
    }
    // Ordinary conversation requests may share the same agent and thread.
    // Only the continuation tree of this request counts.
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
