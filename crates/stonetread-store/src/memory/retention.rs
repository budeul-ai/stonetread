//! Retention decisions and bounded removal under the world lock.
use super::state::{ScopeRows, World};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use stonetread_core::QuestionStatus;
use time::UtcDateTime;

/// Whether a standalone operation still has work or a history newer than the cutoff.
/// An active team can resume a waiting task or reuse a finished worker's journal.
pub(super) fn held(world: &World, rows: &ScopeRows, cutoff: UtcDateTime) -> bool {
    unsettled(&world.teams, rows)
        || rows.runs.iter().any(|row| {
            row.run.finished_at.is_some_and(|at| at >= cutoff)
                || row
                    .run
                    .request
                    .task_roots
                    .values()
                    .any(|root| world.teams.get(root).is_some_and(|team| team.active))
        })
}

// A turn can be terminal while its task is waiting. Both retention paths
// must preserve the model calls needed to reconstruct the next turn's limits.
fn unsettled(teams: &BTreeMap<String, stonetread_core::TeamRecord>, rows: &ScopeRows) -> bool {
    rows.runs.iter().any(|row| {
        row.run.finished_at.is_none()
            || row
                .run
                .request
                .team
                .as_ref()
                .and_then(|link| teams.get(&link.root))
                .is_some_and(|team| team.active)
    }) || rows
        .questions
        .iter()
        .any(|row| row.question.status == QuestionStatus::Pending)
        || rows
            .tool_calls
            .iter()
            .any(|call| !call.status.is_final() && call.result_seq.is_none())
        || rows.outbox.iter().any(|row| row.abandoned_at.is_none())
}

pub(super) fn prune_history(
    world: &mut World,
    now: UtcDateTime,
    grants: Option<UtcDateTime>,
    models: Option<UtcDateTime>,
    max_rows: u32,
) -> u32 {
    let mut remaining = max_rows;
    if let Some(cutoff) = grants {
        let referenced: HashSet<_> = world
            .scopes
            .values()
            .flat_map(|scope| {
                scope
                    .rows
                    .tool_calls
                    .iter()
                    .filter_map(|call| call.grant_id)
            })
            .collect();
        world.grants.retain(|row| {
            let old = [row.grant.revoked_at, row.grant.expires_at]
                .into_iter()
                .flatten()
                .any(|at| at < cutoff && at <= now);
            if remaining > 0
                && old
                && row.grant.question_id.is_none()
                && !referenced.contains(&row.grant.id)
            {
                remaining -= 1;
                false
            } else {
                true
            }
        });
    }
    if let Some(cutoff) = models
        && remaining > 0
    {
        remaining -= prune_models(world, cutoff, remaining);
    }
    max_rows - remaining
}

/// Match MySQL's global `ORDER BY finished_at, id LIMIT`. The model call
/// counter is shared across scopes. Keep at most one batch of keys.
fn prune_models(world: &mut World, cutoff: UtcDateTime, limit: u32) -> u32 {
    let mut oldest = BTreeSet::new();
    for scope in world.scopes.values() {
        if scope.log.model_calls.is_empty() || unsettled(&world.teams, &scope.rows) {
            continue;
        }
        let old_runs: HashSet<_> = scope
            .rows
            .runs
            .iter()
            .filter(|row| row.run.finished_at.is_some_and(|at| at < cutoff))
            .map(|row| &row.run.run_id)
            .collect();
        for call in &scope.log.model_calls {
            if let Some(at) = call.finished_at
                && at < cutoff
                && old_runs.contains(&call.run_id)
            {
                oldest.insert((at, call.id));
                if oldest.len() > limit as usize {
                    oldest.pop_last();
                }
            }
        }
    }
    let mut ids: HashSet<_> = oldest.into_iter().map(|(_, id)| id).collect();
    let count = u32::try_from(ids.len()).expect("bounded by the u32 batch limit");
    for scope in world.scopes.values_mut() {
        if ids.is_empty() {
            break;
        }
        scope.log.model_calls.retain(|call| !ids.remove(&call.id));
    }
    count
}
