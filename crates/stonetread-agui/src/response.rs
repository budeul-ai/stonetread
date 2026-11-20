//! Project the durable executions of one submitted request into its own AG-UI run.
//! Conversation subscribers keep the original IDs and sequence numbers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ag_ui::{Event, RunErrorEvent, RunFinishedEvent, RunOutcome};
use futures::{Stream, StreamExt};
use stonetread_core::{
    Error, ExecutionScope, MessageQuery, QuestionQuery, Result, RunId, RunRecord, RunRef,
    RunStatus, Store, ThreadId, ToolCallQuery, ToolCallStatus,
};

use super::{Frame, Subscription, Subscriptions};
use crate::{EventTailer, IDLE_POLL, PAGE, wire};

impl Subscriptions {
    /// Events of the work accepted for a single POST. The durable conversation cursor belongs
    /// to subscribe; this projection can use a different run ID even for shared executions.
    pub fn response(
        &self,
        thread: &ThreadId,
        id: RunId,
        runs: Vec<RunId>,
        history: Vec<ag_ui::Message>,
    ) -> Result<Subscription> {
        if self.closed.is_cancelled() || !self.tailer.is_ready() {
            return Err(Error::shut_down());
        }
        let scope = ExecutionScope::from(thread);
        let name = thread.clone();
        let store = self.store.clone();
        let closed = self.closed.clone();
        let tailer = self.tailer.clone();
        let projected = async_stream::try_stream! {
            yield frame(Event::run_started(name.as_str(), id.as_str()));
            let mut visited = HashSet::new();
            let mut interrupted = Vec::new();
            let mut pending = Vec::new();
            let mut cancelled = false;
            let mut failed = None;
            for run in runs {
                let events = execution(&store, &scope, run, &mut visited, &history, &tailer);
                futures::pin_mut!(events);
                loop {
                    let item = tokio::select! {
                        biased;
                        () = closed.cancelled() => Some(Err(Error::shut_down())),
                        next = events.next() => next,
                    };
                    match item {
                        None => break,
                        Some(Ok(Event::RunFinished(end))) => match end.outcome {
                            Some(RunOutcome::Interrupt { interrupts }) => interrupted.extend(interrupts),
                            Some(RunOutcome::SuccessWithPendingToolCalls { pending_tool_call_ids }) =>
                                pending.extend(pending_tool_call_ids),
                            Some(RunOutcome::Cancelled) => cancelled = true,
                            Some(RunOutcome::Success) | None => {}
                        },
                        Some(Ok(Event::RunError(error))) => {
                            failed.get_or_insert(error);
                        }
                        Some(Ok(event)) => yield frame(event),
                        Some(Err(error)) => {
                            yield frame(failure(&error));
                            return;
                        }
                    }
                }
            }
            if let Some(error) = failed {
                yield frame(Event::RunError(error));
                return;
            }
            let outcome = if cancelled {
                RunOutcome::Cancelled
            } else if !interrupted.is_empty() {
                RunOutcome::interrupt(interrupted)
            } else if !pending.is_empty() {
                RunOutcome::success_with_pending_tool_calls(pending)
            } else {
                RunOutcome::Success
            };
            let finished = RunFinishedEvent::new(name.as_str(), id.as_str()).with_outcome(outcome);
            yield frame(finished.into());
        };
        Ok(Subscription {
            thread_id: thread.clone(),
            frames: Box::pin(projected),
        })
    }
}

fn frame(event: Event) -> Frame {
    Frame {
        seq: None,
        event,
        payload: None,
    }
}

fn failure(error: &Error) -> Event {
    RunErrorEvent::new(error.message())
        .with_code(error.code().as_str())
        .into()
}

/// A merged reservation can acquire its final target after the POST commits.
fn execution<'a>(
    store: &'a Arc<dyn Store>,
    scope: &'a ExecutionScope,
    mut id: RunId,
    visited: &'a mut HashSet<RunId>,
    history: &'a [ag_ui::Message],
    tailer: &'a EventTailer,
) -> impl Stream<Item = Result<Event>> + 'a {
    async_stream::try_stream! {
        let mut after = None;
        if !visited.insert(id.clone()) {
            return;
        }
        let mut follow = tailer.follow(scope, false).await?;
        loop {
            let reference = RunRef::new(scope, id.clone());
            let run = store.run(&reference).await?
                .ok_or_else(|| Error::run_not_found(scope, &id))?;
            if let Some(target) = run.merged_into {
                if !visited.insert(target.clone()) {
                    return;
                }
                id = target;
                continue;
            }
            if let Some(first) = run.first_event_seq {
                let cursor = after.get_or_insert(first.saturating_sub(1));
                let page = store.event_page(scope, *cursor, run.last_event_seq, PAGE, crate::PAGE_BYTES).await?;
                let gap = page.iter().zip(cursor.saturating_add(1)..)
                    .any(|(row, expected)| row.seq != expected);
                if gap || (page.is_empty() && run.last_event_seq.is_some_and(|end| end > *cursor)) {
                    let head = store.thread(scope).await?.ok_or_else(|| Error::thread_not_found(scope))?;
                    if head.deleted_at.is_some() {
                        Err(crate::snapshot::deleted(scope))?;
                    }
                    if head.last_pruned_event_seq <= *cursor || !run.status.is_finished() {
                        Err(Error::store("response history is incomplete; reconnect to the conversation"))?;
                    }
                    // Later turns can change the shared conversation. Restore only the caller's
                    // input history and the messages written by this submission's executions.
                    let messages = restore_messages(store.as_ref(), scope, visited, history).await?;
                    yield Event::messages_snapshot(messages);
                    if Some(head.last_event_seq) == run.last_event_seq && let Some(state) = head.state {
                        yield Event::state_snapshot(state);
                    }
                    yield terminal(store.as_ref(), &run, None).await?;
                    return;
                }
                let more = page.last().is_some_and(|row| run.last_event_seq.is_none_or(|end| row.seq < end));
                for row in page {
                    *cursor = row.seq;
                    if row.run_id.as_ref() != Some(&id) {
                        continue;
                    }
                    let event = wire::decode(&row.payload)
                        .map_err(|_| Error::store(format!("invalid stored event at sequence {}", row.seq)))?;
                    match event {
                        Event::RunStarted(_) => {}
                        Event::RunFinished(end) => {
                            // The row may have finished between the status and event reads.
                            // The shared terminal frame covers all interrupts in a conversation.
                            let latest;
                            let finished = if run.status.is_finished() {
                                &run
                            } else {
                                latest = store.run(&reference).await?
                                    .ok_or_else(|| Error::run_not_found(scope, &id))?;
                                &latest
                            };
                            yield terminal(store.as_ref(), finished, end.outcome).await?;
                            return;
                        }
                        Event::RunError(_) => {
                            yield event;
                            return;
                        }
                        other => yield other,
                    }
                }
                if more {
                    continue;
                }
            }
            if run.status.is_finished() {
                yield terminal(store.as_ref(), &run, None).await?;
                return;
            }
            // Share wake-ups with all subscribers of this scope. A queued cancellation
            // can change only the run row; the idle poll covers that case.
            tokio::select! {
                head = follow.changed() => {
                    if head.is_none() { Err(Error::shut_down()) } else { Ok(()) }
                }
                () = tokio::time::sleep(IDLE_POLL) => Ok(()),
            }?;
        }
    }
}

async fn restore_messages(
    store: &dyn Store,
    scope: &ExecutionScope,
    runs: &HashSet<RunId>,
    history: &[ag_ui::Message],
) -> Result<Vec<ag_ui::Message>> {
    let mut stored = Vec::new();
    for run in runs {
        let query = MessageQuery::new(scope).run(run).visible_only();
        stored.extend(store.messages(&query).await?);
    }
    stored.sort_by_key(|row| row.seq);
    let mut messages = history.to_vec();
    let mut positions: HashMap<_, _> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| (message.id().clone(), index))
        .collect();
    for row in stored {
        if let Some(message) = wire::message(&row, Some(row.seq)) {
            let index = positions
                .entry(message.id().clone())
                .or_insert(messages.len());
            if *index == messages.len() {
                messages.push(message);
            } else {
                messages[*index] = message;
            }
        }
    }
    Ok(messages)
}

async fn success(store: &dyn Store, run: &RunRecord) -> Result<RunOutcome> {
    let query = ToolCallQuery::new(&run.scope)
        .run(&run.run_id)
        .statuses([ToolCallStatus::AwaitingClient])
        .without_result();
    let calls = store.tool_calls(&query).await?;
    Ok(if calls.is_empty() {
        RunOutcome::Success
    } else {
        RunOutcome::success_with_pending_tool_calls(calls.iter().map(|c| c.tool_call_id.as_str()))
    })
}

async fn terminal(
    store: &dyn Store,
    run: &RunRecord,
    recorded: Option<RunOutcome>,
) -> Result<Event> {
    let outcome = match run.status {
        RunStatus::Failed => {
            return Ok(run
                .error
                .as_ref()
                .map_or_else(|| Event::run_error("run failed"), failure));
        }
        RunStatus::Cancelled => RunOutcome::Cancelled,
        RunStatus::Interrupted => {
            let mut query = QuestionQuery::new(&run.scope).blocking(true);
            if let Some(RunOutcome::Interrupt { interrupts }) = recorded {
                query = query.ids(interrupts.iter().map(|item| item.id.as_str()));
            }
            let own: Vec<_> = store
                .questions(&query)
                .await?
                .into_iter()
                .filter(|question| question.run_id == run.run_id && question.is_interrupt())
                .map(|question| wire::interrupt(&question.to_pending()))
                .collect();
            if own.is_empty() {
                return Err(Error::store(
                    "the interrupted run's original questions are unavailable",
                ));
            }
            RunOutcome::interrupt(own)
        }
        RunStatus::Succeeded => success(store, run).await?,
        _ => return Err(Error::store("response target has no terminal outcome")),
    };
    Ok(RunFinishedEvent::new(
        run.scope.validate_conversation()?.as_str(),
        run.run_id.as_str(),
    )
    .with_outcome(outcome)
    .into())
}
