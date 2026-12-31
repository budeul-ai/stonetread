//! Read one request's carrier chain. Dispatch siblings, queue ordering and
//! readers of non-blocking replies do not carry a stopped step (C1 vs C3).

use std::collections::HashSet;

use crate::body::StoreReads;
use stonetread_core::{
    AgentKey, Author, Error, QuestionKind, QuestionQuery, QuestionStatus, Result, RunId, RunRecord,
    RunRef, RunStatus, Usage,
};

use super::{Followed, carried_on_by};
use crate::{RunHandle, visibility};

/// A view of one request, without waiting for the active run.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RunProgress {
    /// First run of the effective request, after resolving any merged alias.
    pub origin: RunRef,
    /// Agent shared by every run in this chain.
    pub agent: AgentKey,
    /// Current run. Waiting on a delegate projects as running, or interrupted
    /// if an answer is needed. Stopping the wait without a carrier projects
    /// as cancelled.
    /// The original stored status is available via [`RunHandle::current_status`].
    pub current: RunHandle,
    /// Sum of committed totals for these runs only, once per run. No child usage.
    pub usage: Usage,
}

enum Step {
    End,
    Stopped,
    Reserved(RunId),
    Next(RunId),
}

async fn step(store: &StoreReads, record: &mut RunRecord) -> Result<Step> {
    if !matches!(record.status, RunStatus::Succeeded | RunStatus::Interrupted) {
        return Ok(Step::End);
    }
    // Read the blocking set first. Closing a question and reserving a carrier
    // commit together. Partial answers may have reserved a queued carrier.
    let questions = store
        .questions(
            &QuestionQuery::new(&record.scope)
                .run(&record.run_id)
                .blocking(true),
        )
        .await?;
    let open = questions
        .iter()
        .filter(|q| q.status == QuestionStatus::Pending)
        .count();
    if open > 0 {
        // A parent can finish its turn while the request still waits for
        // delegates. Match wait() without exposing any child questions.
        record.status = match carried_on_by(store, record, &questions).await? {
            Followed::Wait => RunStatus::Running,
            Followed::Interrupted(_) => RunStatus::Interrupted,
            _ => record.status,
        };
    }
    if open != questions.len()
        && let Some(next) = store
            .first_continuation(&record.scope, &record.agent, &record.run_id)
            .await?
    {
        return Ok(if open == 0 {
            Step::Next(next)
        } else {
            Step::Reserved(next)
        });
    }
    if open > 0 {
        return Ok(Step::End);
    }
    if record.status == RunStatus::Interrupted
        || questions
            .iter()
            .any(|q| q.kind == QuestionKind::Subagent && q.status == QuestionStatus::Cancelled)
    {
        return Ok(Step::Stopped);
    }
    Ok(Step::End)
}

// Never follow an association into another requester, agent or plan.
async fn read(
    store: &StoreReads,
    at: &RunRef,
    by: &Author,
    from: Option<&RunRecord>,
) -> Result<RunRecord> {
    let row = visibility::read_run(store, at).await?;
    if row.requested_by.as_ref() != Some(by)
        || row.request.team.is_some()
        || row.request.subagent_parent.is_some()
        || crate::invocation::private_scope(&row.scope)
        || from.is_some_and(|p| {
            p.agent != row.agent
                || p.request.agent_instance != row.request.agent_instance
                || p.request.dispatch_id != row.request.dispatch_id
        })
    {
        return Err(Error::run_not_found(&at.scope, &at.run_id));
    }
    Ok(row)
}

impl RunHandle {
    /// Follow one caller's effective run and its blocking continuations.
    /// Reads only committed state. A caller can present a merged ID or any
    /// carrier in the chain. The host authorizes access to the scope.
    pub async fn progress(&self, by: &Author) -> Result<RunProgress> {
        self.read_progress(by, |_| {}).await
    }

    // Collect links only from the verified chain. A merged alias, a dispatch
    // sibling or a later non-blocking reader is not a separate launch.
    pub(crate) async fn read_progress(
        &self,
        by: &Author,
        mut inspect: impl FnMut(&RunRecord),
    ) -> Result<RunProgress> {
        let run = &self.run_ref();
        by.validate()?;
        let store = &self.inner.reads();
        let mut row = read(store, run, by, None).await?;
        let mut seen = HashSet::from([row.run_id.clone()]);
        let mut visit = |id: &RunId| {
            if !seen.insert(id.clone()) {
                return Err(Error::store("cycle in request history"));
            }
            Ok(RunRef::new(&run.scope, id))
        };
        while row.status == RunStatus::Merged {
            let id = row
                .merged_into
                .as_ref()
                .ok_or_else(|| Error::store("missing merge target"))?;
            row = read(store, &visit(id)?, by, Some(&row)).await?;
        }

        // For an observer of the last run, walk back only over canonical edges.
        // A later non-blocking reader may share the same continuation parent.
        inspect(&row);
        let mut origin = row.run_ref();
        let mut previous = row.continues.clone();
        let mut usage = Usage::default();
        let mut waiting = false;
        while let Some(id) = previous {
            let mut parent = read(store, &visit(&id)?, by, None).await?;
            // A delayed non-blocking reply to a finished dispatch step becomes
            // an ordinary reader with no dispatch ID of its own (C3).
            if row.agent != parent.agent
                || row.request.agent_instance != parent.request.agent_instance
                || row.request.dispatch_id != parent.request.dispatch_id
            {
                break;
            }
            let reserved = match step(store, &mut parent).await? {
                Step::Next(id) if id == origin.run_id => false,
                Step::Reserved(id) if id == row.run_id && row.status == RunStatus::Queued => true,
                _ => break,
            };
            inspect(&parent);
            usage.add(parent.totals.map_or_default(|t| t.usage));
            origin = parent.run_ref();
            previous = parent.continues.take();
            if reserved {
                waiting = true;
                row = parent;
            }
        }

        // A reservation returned by a partial answer still points at the open
        // step. Its totals were already counted while walking backwards.
        loop {
            if waiting {
                break;
            }
            usage.add(row.totals.map_or_default(|t| t.usage));
            match step(store, &mut row).await? {
                Step::End | Step::Reserved(_) => break,
                Step::Stopped => {
                    row.status = RunStatus::Cancelled;
                    break;
                }
                Step::Next(id) => {
                    let child = read(store, &visit(&id)?, by, Some(&row)).await?;
                    if child.continues.as_ref() != Some(&row.run_id) {
                        return Err(Error::store("invalid continuation link"));
                    }
                    inspect(&child);
                    row = child;
                }
            }
        }
        store.ensure_visible(&row).await?;
        Ok(RunProgress {
            origin,
            agent: row.agent.clone(),
            current: RunHandle::new(&self.inner, &row),
            usage,
        })
    }
}
