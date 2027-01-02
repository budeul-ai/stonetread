//! Read one request's carrier chain. Dispatch siblings, queue ordering and
//! readers of non-blocking replies do not carry a stopped step (C1 vs C3).

use std::collections::{HashMap, HashSet};

use crate::body::StoreReads;
use stonetread_core::{
    AgentKey, Author, Error, QuestionKind, QuestionQuery, QuestionRecord, QuestionStatus, Result,
    RunId, RunRecord, RunRef, RunStatus, Usage,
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
    /// Whether any run in this request's verified chain recorded a task launch.
    /// This is a snapshot, not a visibility grant. Use [`RunHandle::launched_tasks`]
    /// with the authorized destination to resolve the tasks.
    pub has_task_launch: bool,
}

enum Step {
    End,
    Stopped,
    Reserved(RunId),
    Next(RunId),
}

async fn step(
    store: &StoreReads,
    record: &mut RunRecord,
    first: Option<Vec<QuestionRecord>>,
) -> Result<Step> {
    if !matches!(record.status, RunStatus::Succeeded | RunStatus::Interrupted) {
        return Ok(Step::End);
    }
    // Read the blocking set first. Closing a question and reserving a carrier
    // commit together. Partial answers may have reserved a queued carrier.
    let questions = match first {
        Some(rows) => rows,
        None => {
            store
                .questions(
                    &QuestionQuery::new(&record.scope)
                        .run(&record.run_id)
                        .blocking(true),
                )
                .await?
        }
    };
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
    if !permitted(&row, by)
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

fn permitted(row: &RunRecord, by: &Author) -> bool {
    row.requested_by.as_ref() == Some(by)
        && row.request.team.is_none()
        && row.request.subagent_parent.is_none()
        && !crate::invocation::private_scope(&row.scope)
}

impl crate::Engine {
    /// Retrieve only the requested runs. Follow-up reads are necessary only
    /// for aliases, continuations, and runs with delegate waits.
    pub async fn run_progress(
        &self,
        requests: &[(RunRef, Author)],
    ) -> Result<Vec<Option<RunProgress>>> {
        let mut pending = HashMap::<RunRef, Vec<usize>>::new();
        for (i, (key, by)) in requests.iter().enumerate() {
            by.validate()?;
            key.scope.validate()?;
            key.run_id.validate()?;
            pending.entry(key.clone()).or_default().push(i);
        }
        let keys = pending.keys().cloned().collect::<Vec<_>>();
        let mut results = vec![None; requests.len()];
        let store = self.inner.reads();
        for chunk in keys.chunks(100) {
            for (row, questions) in store.progress_rows(chunk).await? {
                let key = row.run_ref();
                let indices = pending
                    .remove(&key)
                    .ok_or_else(|| Error::store("unexpected progress row"))?;
                let Some(by) = row
                    .requested_by
                    .as_ref()
                    .filter(|by| {
                        permitted(&row, by) && indices.iter().any(|i| &requests[*i].1 == *by)
                    })
                    .cloned()
                else {
                    continue;
                };
                if questions
                    .iter()
                    .any(|q| q.run_id != key.run_id || q.scope != key.scope || !q.blocking)
                {
                    return Err(Error::store("unexpected progress question"));
                }
                let handle = RunHandle::new(&self.inner, &row);
                let progress = handle
                    .follow(&store, &by, row, Some(questions), |_| {})
                    .await?;
                for i in indices {
                    if requests[i].1 == by {
                        results[i] = Some(progress.clone());
                    }
                }
            }
        }
        let scopes = keys
            .into_iter()
            .filter_map(|r| r.scope.conversation_id().is_some().then_some(r.scope))
            .collect::<Vec<_>>();
        if !scopes.is_empty()
            && self
                .inner
                .store
                .thread_heads(&scopes)
                .await?
                .iter()
                .any(|h| h.deleted_at.is_some())
        {
            return Err(Error::new(
                stonetread_core::ErrorCode::ThreadDeleted,
                "thread is deleted",
            ));
        }
        Ok(results)
    }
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
        inspect: impl FnMut(&RunRecord),
    ) -> Result<RunProgress> {
        by.validate()?;
        let store = &self.inner.reads();
        // As in the batched path, authorize before inspecting the chain and
        // check the conversation tombstone once, after the last read. Keep the
        // narrower run read here: a live run needs no question lookup.
        let row = visibility::load_record(store, &self.run_ref())
            .await?
            .ok_or_else(|| Error::run_not_found(&self.scope, &self.run_id))?;
        if !permitted(&row, by) {
            store.ensure_visible(&row).await?;
            return Err(Error::run_not_found(&self.scope, &self.run_id));
        }
        self.follow(store, by, row, None, inspect).await
    }

    async fn follow(
        &self,
        store: &StoreReads,
        by: &Author,
        mut row: RunRecord,
        mut first: Option<Vec<QuestionRecord>>,
        mut inspect: impl FnMut(&RunRecord),
    ) -> Result<RunProgress> {
        let run = &self.run_ref();
        let batched = first.is_some();
        let mut seen = HashSet::from([row.run_id.clone()]);
        let mut visit = |id: &RunId| {
            if !seen.insert(id.clone()) {
                return Err(Error::store("cycle in request history"));
            }
            Ok(RunRef::new(&run.scope, id))
        };
        while row.status == RunStatus::Merged {
            first = None;
            let id = row
                .merged_into
                .as_ref()
                .ok_or_else(|| Error::store("missing merge target"))?;
            row = read(store, &visit(id)?, by, Some(&row)).await?;
        }

        let mut has_task_launch = false;
        let mut inspect = |record: &RunRecord| {
            has_task_launch |= !record.request.task_roots.is_empty();
            inspect(record);
        };
        let (origin, mut usage, waiting) =
            ancestors(store, by, &mut row, &mut visit, &mut inspect).await?;
        // A reservation returned by a partial answer still points at the open
        // step. Its totals were already counted while walking backwards.
        loop {
            if waiting {
                break;
            }
            usage.add(row.totals.map_or_default(|t| t.usage));
            match step(store, &mut row, first.take()).await? {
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
        if !batched {
            store.ensure_visible(&row).await?;
        }
        Ok(RunProgress {
            origin,
            agent: row.agent.clone(),
            current: RunHandle::new(&self.inner, &row),
            usage,
            has_task_launch,
        })
    }
}

// An observer gets the actual carrier's history only. A later continuation
// must never change the set of tasks attached to a redelivered earlier event.
async fn ancestors(
    store: &StoreReads,
    by: &Author,
    row: &mut RunRecord,
    visit: &mut impl FnMut(&RunId) -> Result<RunRef>,
    inspect: &mut impl FnMut(&RunRecord),
) -> Result<(RunRef, Usage, bool)> {
    // For an observer of the last run, walk back only over canonical edges.
    // A later non-blocking reader may share the same continuation parent.
    inspect(row);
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
        let reserved = match step(store, &mut parent, None).await? {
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
            *row = parent;
        }
    }

    Ok((origin, usage, waiting))
}

pub(super) async fn observer_links(
    store: &StoreReads,
    record: &RunRecord,
    event: &mut stonetread_core::FinishedRun,
) -> Result<()> {
    let Some(by) = record
        .requested_by
        .as_ref()
        .filter(|by| permitted(record, by))
    else {
        return Ok(());
    };
    if record.status == RunStatus::Merged {
        return Ok(());
    }
    let mut collect = |row: &RunRecord| {
        event
            .task_roots
            .extend(row.request.task_roots.values().cloned());
    };
    event.request = Some(if record.continues.is_some() {
        let mut seen = HashSet::from([record.run_id.clone()]);
        let mut visit = |id: &RunId| {
            if !seen.insert(id.clone()) {
                return Err(Error::store("cycle in request history"));
            }
            Ok(RunRef::new(&record.scope, id))
        };
        ancestors(store, by, &mut record.clone(), &mut visit, &mut collect)
            .await?
            .0
    } else {
        collect(record);
        record.run_ref()
    });
    Ok(())
}
