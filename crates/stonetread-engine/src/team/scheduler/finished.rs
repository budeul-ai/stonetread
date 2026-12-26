//! A finished run is an event at its persisted finish time. A blocking
//! question adds a second event at the last answer or expiry. Observe them
//! in order, even if a worker was asleep across both of those boundaries.
use super::{Inner, Job, RunRecord, RunStatus, TaskStatus, Team, TeamRecord, account_turn, owns};
use crate::body::StoreReads;
use stonetread_core::{Error, QuestionQuery, QuestionStatus, Result, RunId, RunRef};

fn millis(at: time::UtcDateTime) -> i64 {
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

enum Change {
    End(Box<RunRecord>),
    Continue {
        run: RunId,
        rejections: u8,
        status: TaskStatus,
    },
    Cancel,
}

struct Event {
    at: i64,
    id: String,
    change: Change,
}

impl Event {
    async fn apply(self, inner: &Inner, team: &mut Team) -> Result<()> {
        let Self { id, at, change } = self;
        team.expire(at);
        if team.job(&id)?.view.status.is_terminal() {
            return Ok(());
        }
        match change {
            Change::End(run) if run.status == RunStatus::Interrupted => {
                account_turn(team, &id, &run)?;
                team.job_mut(&id)?.view.status = TaskStatus::WaitingInput;
            }
            Change::End(run) => super::settle(inner, team, &id, &run, at).await?,
            Change::Continue {
                run,
                rejections,
                status,
            } => {
                let job = team.job_mut(&id)?;
                job.run = run;
                job.rejections = rejections;
                job.view.status = status;
            }
            Change::Cancel => team.stop(&id, TaskStatus::Cancelled, None),
        }
        team.resume_ready(at);
        Ok(())
    }
}

async fn resume_event(
    inner: &Inner,
    store: &StoreReads,
    row: &TeamRecord,
    job: &Job,
    run: &RunRecord,
    now: i64,
) -> Result<Option<Event>> {
    // Read the questions first. The transaction closing the first question
    // also reserves the carrier, so a concurrent answer cannot make us miss
    // both the open question and its successor.
    let query = QuestionQuery::new(&run.scope).run(&run.run_id);
    let mut questions = store.questions(&query).await?;
    // A late command can precede the expiry sweep. Let the store arbitrate
    // overdue questions against any concurrent answer. The scheduler only
    // records the resulting reservation here, never starts a model turn.
    let mut refresh = false;
    for q in &questions {
        if q.gates_call
            && q.status == QuestionStatus::Pending
            && q.expires_at.is_some_and(|end| millis(end) <= now)
        {
            inner.questions.expire(&run.scope, &q.question_id).await?;
            refresh = true;
        }
    }
    if refresh {
        questions = store.questions(&query).await?;
    }
    questions.retain(|q| q.gates_call && q.is_interrupt());
    if questions.is_empty() {
        return Err(Error::store("an interrupted task has no blocking question"));
    }
    if questions
        .iter()
        .any(|q| q.status == QuestionStatus::Pending)
    {
        return Ok(None);
    }
    let denied = withdrawn_calls(store, run, &questions).await?;
    let mut stopped = false;
    let mut at = run.finished_at.map_or(now, millis);
    for question in &questions {
        let end = match question.status {
            QuestionStatus::Pending => return Ok(None),
            QuestionStatus::Expired => question.expires_at,
            QuestionStatus::Answered => question.answered_at,
            QuestionStatus::Cancelled => {
                if question.kind == stonetread_core::QuestionKind::Retry {
                    // Keep the evidence reads off the common task-scheduling future.
                    let observed = Box::pin(super::super::reconciliation::observed_at(
                        store, run, question,
                    ))
                    .await?;
                    stopped |= observed.is_none();
                    observed
                } else if let Some(call) = denied
                    .iter()
                    .find(|call| stonetread_core::store::approval_withdrawn(question, call))
                {
                    call.finished_at
                } else {
                    stopped = true;
                    None
                }
            }
        };
        at = at.max(end.map_or(now, millis));
    }
    let change = if stopped {
        Change::Cancel
    } else {
        let next = store
            .first_continuation(&run.scope, &run.agent, &run.run_id)
            .await?
            .ok_or_else(|| Error::store("missing task continuation"))?;
        let carrier = store
            .run(&RunRef::new(run.scope.clone(), &next))
            .await?
            .filter(|c| c.continues.as_ref() == Some(&run.run_id) && owns(row, job, c))
            .ok_or_else(|| Error::store("invalid task continuation"))?;
        Change::Continue {
            run: carrier.run_id,
            status: if carrier.status == RunStatus::Running {
                TaskStatus::Running
            } else {
                TaskStatus::Queued
            },
            rejections: crate::subagents::question_limit(job.rejections, &questions),
        }
    };
    Ok(Some(Event {
        at,
        id: job.view.id.clone(),
        change,
    }))
}

/// A host can close a single approval without stopping its task. Read
/// only these calls, once, and preserve the stored policy decision time.
async fn withdrawn_calls(
    store: &StoreReads,
    run: &RunRecord,
    questions: &[stonetread_core::QuestionRecord],
) -> Result<Vec<stonetread_core::ToolCallRecord>> {
    let closed: Vec<_> = questions
        .iter()
        .filter(|q| {
            q.status == QuestionStatus::Cancelled
                && q.kind == stonetread_core::QuestionKind::Approval
        })
        .filter_map(|q| q.tool_call_id.as_ref())
        .collect();
    if closed.is_empty() {
        return Ok(Vec::new());
    }
    store
        .tool_calls(
            &stonetread_core::ToolCallQuery::new(&run.scope)
                .run(&run.run_id)
                .ids(closed)
                .statuses([stonetread_core::ToolCallStatus::Denied]),
        )
        .await
}

/// A reservation from this committed revision that was not a finished turn.
/// A newly resumed turn is deliberately not in this list: it must win its
/// revision before any worker may start executing its tools.
pub(super) struct Candidate {
    pub(super) id: String,
    pub(super) reserved: RunId,
    pub(super) run: Option<RunRecord>,
}

pub(super) async fn collect(
    inner: &Inner,
    row: &TeamRecord,
    team: &mut Team,
    now: i64,
) -> Result<Vec<Candidate>> {
    let mut events = Vec::new();
    let mut candidates = Vec::new();
    let store = StoreReads::new(inner.store.clone());
    for (id, job) in &team.jobs {
        if !matches!(
            job.view.status,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::WaitingInput
        ) {
            continue;
        }
        let record = inner
            .health
            .with_deadline(store.run(&job.reference()))
            .await?;
        match record {
            Some(run) if run.status.is_finished() && owns(row, job, &run) => {
                if run.status == RunStatus::Interrupted
                    && let Some(event) = inner
                        .health
                        .with_deadline(resume_event(inner, &store, row, job, &run, now))
                        .await?
                {
                    events.push(event);
                }
                if job.view.status != TaskStatus::WaitingInput {
                    let at = run.finished_at.map_or(now, millis);
                    // Insert the open before a close at exactly the same millisecond.
                    events.push(Event {
                        at,
                        id: id.clone(),
                        change: Change::End(Box::new(run)),
                    });
                }
            }
            run => candidates.push(Candidate {
                id: id.clone(),
                reserved: job.run.clone(),
                run,
            }),
        }
    }
    events.sort_by_key(|event| (event.at, !matches!(event.change, Change::End(_))));
    for event in events {
        event.apply(inner, team).await?;
    }
    team.expire(now);
    Ok(candidates)
}
