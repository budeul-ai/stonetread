//! Project the durable executions of one submitted request into its own AG-UI run.
//! Conversation subscribers keep the original IDs and sequence numbers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ag_ui::{
    Event, RunErrorEvent, RunFinishedEvent, RunOutcome, SubagentErrorEvent, SubagentFinishedEvent,
    SubagentOutcome,
};
use futures::{Stream, StreamExt};
use stonetread_core::{
    Error, ExecutionScope, MessageQuery, QuestionKind, QuestionQuery, QuestionRecord,
    QuestionStatus, Result, RunId, RunRecord, RunRef, RunStatus, StoredMessage, ThreadId,
    ToolCallQuery, ToolCallStatus,
};

#[path = "delegation_calls.rs"]
mod delegation_calls;

use super::{Frame, Subscription, Subscriptions};
use crate::delegated::{Delegated, ResponsePolicy, Suspension};
use crate::reads::SubscriptionReads;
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
        self.response_for(thread, id, runs, history, None)
    }

    /// A tracked response with the caller's visibility policy. Only this path
    /// can offer a private subagent interrupt.
    #[doc(hidden)]
    pub fn response_for(
        &self,
        thread: &ThreadId,
        id: RunId,
        runs: Vec<RunId>,
        mut history: Vec<ag_ui::Message>,
        policy: Option<Arc<dyn ResponsePolicy>>,
    ) -> Result<Subscription> {
        if self.closed.is_cancelled() || !self.tailer.is_ready() {
            return Err(Error::shut_down());
        }
        crate::media::redact_history(&mut history);
        let scope = ExecutionScope::from(thread);
        let name = thread.clone();
        let store = self.store.clone();
        let closed = self.closed.clone();
        let tailer = self.tailer.clone();
        let projected = async_stream::try_stream! {
            yield frame(&Event::run_started(name.as_str(), id.as_str()));
            let mut visited = HashSet::new();
            let mut admission = match Admission::read(&store, &scope, &id, policy).await {
                Ok(admission) => admission,
                Err(error) => {
                    yield frame(&failure(&error));
                    return;
                }
            };
            let mut interrupted = Vec::new();
            let mut pending = Vec::new();
            if runs.is_empty() {
                interrupted.extend(admission.cards(|_| true));
                pending.extend(client_calls(admission.open.iter()));
            }
            let mut cancelled = false;
            let mut failed = None;
            for run in runs {
                if admission.suspended {
                    break;
                }
                let events = execution(&store, &scope, run, &mut visited, &history, &tailer, &mut admission);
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
                        Some(Ok(event)) => yield frame(&event),
                        Some(Err(error)) => {
                            yield frame(&failure(&error));
                            return;
                        }
                    }
                }
            }
            if !admission.suspended && let Some(post) = &admission.delegated
                && let Err(error) = post.complete(&scope).await
            {
                yield frame(&failure(&error));
                return;
            }
            if let Some(error) = failed {
                yield frame(&Event::RunError(error));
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
            yield frame(&finished.into());
        };
        Ok(Subscription {
            thread_id: thread.clone(),
            frames: Box::pin(projected),
        })
    }
}

fn frame(event: &Event) -> Frame {
    Frame::generated(None, event)
}

fn failure(error: &Error) -> Event {
    RunErrorEvent::new(error.message())
        .with_code(error.code().as_str())
        .into()
}

/// A repeated wire ID observes the same interrupts even after another POST resolved them.
/// A new wire ID echoing an earlier message may instead have arrived after the answer.
#[derive(Default)]
struct Admission {
    suspended: bool,
    delegated: Option<Delegated>,
    through: Option<u64>,
    open: Vec<QuestionRecord>,
    blocked_elsewhere: Vec<stonetread_core::AgentKey>,
}

impl Admission {
    async fn read(
        store: &SubscriptionReads,
        scope: &ExecutionScope,
        id: &RunId,
        policy: Option<Arc<dyn ResponsePolicy>>,
    ) -> Result<Self> {
        let Some(boundary) = store.response_boundary(scope, id).await? else {
            return Ok(Self::default());
        };
        let delegated = policy.map(|policy| Delegated::new(id, policy, &boundary));
        let open = if boundary.interrupts.is_empty() {
            Vec::new()
        } else {
            store
                .questions(&QuestionQuery::new(scope).ids(boundary.interrupts))
                .await?
        };
        Ok(Self {
            suspended: false,
            delegated,
            through: Some(boundary.through_seq),
            open,
            blocked_elsewhere: boundary.blocked_elsewhere,
        })
    }

    fn cards(&self, select: impl Fn(&QuestionRecord) -> bool) -> Vec<ag_ui::Interrupt> {
        self.open
            .iter()
            .filter(|q| q.is_interrupt() && select(q))
            .map(|q| wire::interrupt(&q.to_pending()))
            .collect()
    }

    fn waiting(&self, select: impl Fn(&QuestionRecord) -> bool) -> Option<RunOutcome> {
        let cards = self.cards(&select);
        if !cards.is_empty() {
            return Some(RunOutcome::interrupt(cards));
        }
        let ids = client_calls(self.open.iter().filter(|q| select(q)));
        (!ids.is_empty()).then(|| RunOutcome::success_with_pending_tool_calls(ids))
    }

    fn ended_before_post(&self, run: &RunRecord) -> bool {
        self.through
            .zip(run.last_event_seq)
            .is_some_and(|(through, last)| last <= through)
    }

    /// O3 blocks an agent's queued run. Leave it in the queue for the eventual answer,
    /// but close this response with the questions that were blocking it at admission.
    fn blocked(&self, run: &RunRecord) -> Option<Event> {
        let through = self.through?;
        if run.first_event_seq.is_some_and(|first| first <= through) {
            return None;
        }
        let outcome = self.waiting(|q| q.agent == run.agent).or_else(|| {
            // The message was queued successfully. Never expose another user's question.
            self.blocked_elsewhere
                .contains(&run.agent)
                .then_some(RunOutcome::Success)
        })?;
        Some(
            RunFinishedEvent::new(run.scope.conversation_id()?.as_str(), run.run_id.as_str())
                .with_outcome(outcome)
                .into(),
        )
    }
}

/// A merged reservation can acquire its final target after the POST commits. A run that ends
/// `succeeded` waiting for nothing but its sub-agents is followed to the run that carries it on
/// (subagents.md "AG-UI"), within the one run the response is on the wire.
#[allow(clippy::too_many_lines)] // One loop: a run's events, then what follows its end.
fn execution<'a>(
    store: &'a SubscriptionReads,
    scope: &'a ExecutionScope,
    mut id: RunId,
    visited: &'a mut HashSet<RunId>,
    history: &'a [ag_ui::Message],
    tailer: &'a EventTailer,
    admission: &'a mut Admission,
) -> impl Stream<Item = Result<Event>> + 'a {
    async_stream::try_stream! {
        let mut after = None;
        if !visited.insert(id.clone()) {
            return;
        }
        let mut follow = tailer.follow(scope, false).await?;
        // The sub-agents this response opened and has not closed.
        let mut open = Subagents::default();
        let mut calls = delegation_calls::DelegationCalls::default();
        // The followed run's end, once its events are read: the run and the outcome its
        // `RUN_FINISHED` recorded.
        let mut ended: Option<(RunRecord, Option<RunOutcome>)> = None;
        loop {
            if let Some((finished, recorded)) = &ended {
                if let Some(post) = &mut admission.delegated
                    && (post.crossed_delegation()
                        || (!open.open.is_empty() && delegation_calls::can_ask(finished)))
                {
                    post.record_position(&finished.run_id, finished.last_event_seq);
                }
                match after_run(store, finished, admission).await? {
                    After::Suspend(stop) => {
                        admission.suspended = true;
                        for event in open.interrupt(scope, &finished.run_id, &stop)? {
                            yield event;
                        }
                        return;
                    }
                    After::Done => {
                        for event in open.suspend_all() {
                            yield event;
                        }
                        yield terminal(store, finished, recorded.clone(), admission).await?;
                        return;
                    }
                    After::Stopped => {
                        // The parked calls were closed and nothing carries the run on: each
                        // sub-agent is closed as the news closes a stopped one.
                        for event in open.stop_all() {
                            yield event;
                        }
                        let finished = RunFinishedEvent::new(
                            finished.scope.validate_conversation()?.as_str(),
                            finished.run_id.as_str(),
                        )
                        .with_outcome(RunOutcome::Cancelled);
                        yield finished.into();
                        return;
                    }
                    After::Next(carrier) => {
                        if !visited.insert(carrier.clone()) {
                            for event in open.suspend_all() {
                                yield event;
                            }
                            yield terminal(store, finished, recorded.clone(), admission).await?;
                            return;
                        }
                        id = carrier;
                        after = None;
                        ended = None;
                        continue;
                    }
                    // Its sub-agents work: wait below, then look again.
                    After::Wait => {}
                }
            } else {
                let reference = RunRef::new(scope, id.clone());
                let run = store.run(&reference).await?
                    .ok_or_else(|| Error::run_not_found(scope, &id))?;
                // Direct approvals and pending client tools on this POST
                // take precedence over a child asking in a separate scope.
                if let Some(blocked) = admission.blocked(&run) {
                    for event in open.suspend_all() {
                        yield event;
                    }
                    yield blocked;
                    return;
                }
                if after.is_none() && let Some(delegated) = &mut admission.delegated {
                    if let Some(stop) = delegated.before_run(store, &run).await? {
                        admission.suspended = true;
                        for event in open.interrupt(scope, &run.run_id, &stop)? {
                            yield event;
                        }
                        return;
                    }
                    // A delegated resume starts at the parent suspension. Its
                    // text and delegate_task calls belong to the previous POST.
                    if delegated.resumes(&run.run_id) && run.status.is_finished() {
                        ended = Some((run, None));
                        continue;
                    }
                }
                if let Some(target) = run.merged_into {
                    if !visited.insert(target.clone()) {
                        for event in open.suspend_all() {
                            yield event;
                        }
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
                        if head.last_pruned_event_seq <= *cursor || !run.status.is_finished()
                            || admission.delegated.as_ref().is_some_and(|post| post.needs_journal(&run))
                        {
                            Err(Error::store("response history is incomplete; reconnect to the conversation"))?;
                        }
                        // Later turns can change the shared conversation. Restore only the caller's
                        // input history and the messages written by this submission's executions.
                        let messages = restore_messages(store, scope, visited, history).await?;
                        yield Event::messages_snapshot(messages);
                        if Some(head.last_event_seq) == run.last_event_seq && let Some(state) = head.state {
                            yield Event::state_snapshot(state);
                        }
                        ended = Some((run, None));
                        continue;
                    }
                    let more = page.last().is_some_and(|row| run.last_event_seq.is_none_or(|end| row.seq < end));
                    for row in page {
                        *cursor = row.seq;
                        if row.run_id.as_ref() != Some(&id) {
                            continue;
                        }
                        let (_, event) = crate::tail::classify(&row.payload.to_string())
                            .map_err(|_| Error::store(format!("invalid stored event at sequence {}", row.seq)))?;
                        let Some(event)=event else {
                            tracing::warn!(seq=row.seq,"skipping an unknown event in a run response");
                            continue
                        };
                        match event {
                            Event::RunStarted(_) => {}
                            Event::RunFinished(end) => {
                                // The row may have finished between the status and event reads.
                                // The shared terminal frame covers all interrupts in a conversation.
                                let finished = if run.status.is_finished() {
                                    run.clone()
                                } else {
                                    store.run(&reference).await?
                                        .ok_or_else(|| Error::run_not_found(scope, &id))?
                                };
                                ended = Some((finished, end.outcome));
                                break;
                            }
                            Event::RunError(_) => {
                                if let Some(post) = &mut admission.delegated
                                    && post.crossed_delegation()
                                {
                                    // A live run may have failed since the status read.
                                    // The committed error row is the precise replay boundary.
                                    post.record_position(&run.run_id, Some(row.seq));
                                }
                                // A failed run abandons what it had open.
                                yield event;
                                return;
                            }
                            // Task news written during this run belongs to the thread.
                            Event::Custom(ref custom) if wire::is_task_news(&custom.name, &event) => {}
                            other => {
                                if admission.delegated.is_some() {
                                    if calls.hold(store, &run, &other).await? {
                                        continue;
                                    }
                                    match &other {
                                        Event::SubagentStarted(start) => {
                                            calls.restore(store, &run, start, history).await?;
                                        }
                                        Event::ToolCallResult(result) => {
                                            for call in calls.before_result(&result.tool_call_id, history) {
                                                yield call;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if let Some(event) = open.pass(other) {
                                    yield event;
                                }
                            }
                        }
                    }
                    if ended.is_some() || more {
                        continue;
                    }
                }
                if run.status.is_finished() {
                    ended = Some((run, None));
                    continue;
                }
            }
            // Share wake-ups with all subscribers of this scope. A queued cancellation
            // can change only the run row, and a sub-agent's result only the call and its
            // question; the idle poll covers those cases.
            tokio::select! {
                head = follow.changed() => {
                    if head.is_none() { Err(Error::shut_down()) } else { Ok(()) }
                }
                () = tokio::time::sleep(IDLE_POLL) => Ok(()),
            }?;
        }
    }
}

/// The sub-agents a response opened and has not closed, in the order they were opened, so that
/// on the wire each is started once and ended once (subagents.md "AG-UI").
#[derive(Default)]
struct Subagents {
    open: Vec<Opened>,
}

struct Opened {
    child: String,
    /// The marks of its `SUBAGENT_STARTED`, for a `SUBAGENT_FINISHED(suspended)` made here.
    metadata: Option<ag_ui::JsonObject>,
    /// The run that parked it ended and suspended it: the event, held back while the response
    /// follows the run that carries that run on.
    suspended: Option<Event>,
}

impl Subagents {
    /// What the response sends of a stored event: a sub-agent's suspension is held back, and
    /// the run that carries the parent on announces again a sub-agent the response holds open,
    /// which is dropped. The end of a sub-agent the response never opened (history read with a
    /// hole) is dropped too.
    fn pass(&mut self, event: Event) -> Option<Event> {
        match &event {
            Event::SubagentStarted(started) => {
                let child = started.subagent_run_id.as_str();
                if self.open.iter().any(|open| open.child == child) {
                    return None;
                }
                self.open.push(Opened {
                    child: child.to_owned(),
                    metadata: event.metadata().cloned(),
                    suspended: None,
                });
                Some(event)
            }
            Event::SubagentFinished(finished)
                if finished
                    .outcome
                    .as_ref()
                    .is_some_and(SubagentOutcome::is_suspended) =>
            {
                let child = finished.subagent_run_id.as_str();
                if let Some(open) = self.open.iter_mut().find(|open| open.child == child) {
                    open.suspended = Some(event);
                }
                None
            }
            Event::SubagentFinished(SubagentFinishedEvent {
                subagent_run_id, ..
            })
            | Event::SubagentError(SubagentErrorEvent {
                subagent_run_id, ..
            }) => {
                let at = self
                    .open
                    .iter()
                    .position(|open| open.child == subagent_run_id.as_str())?;
                self.open.remove(at);
                Some(event)
            }
            _ => Some(event),
        }
    }

    /// A resume or a queued request may have joined after `SUBAGENT_STARTED`.
    /// Re-announce the child in that case. Only this caller's suspension gets
    /// the IDs and the stored shared event is never modified.
    fn interrupt(
        &mut self,
        scope: &ExecutionScope,
        run: &RunId,
        stop: &Suspension,
    ) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        if let Some(parked) = &stop.parked {
            for event in crate::translate::subagent_working(parked) {
                if let Some(event) = self.pass(event) {
                    events.push(event);
                }
            }
        }
        for mut event in self.suspend_all() {
            if let Event::SubagentFinished(e) = &mut event
                && stop
                    .cards
                    .first()
                    .and_then(|card| card.subagent_run_id.as_ref())
                    == Some(&e.subagent_run_id)
            {
                e.outcome = Some(SubagentOutcome::suspended(
                    stop.cards
                        .iter()
                        .map(|card| card.id.clone())
                        .collect::<Vec<_>>(),
                ));
            }
            events.push(event);
        }
        let outcome = if stop.cards.is_empty() {
            RunOutcome::Success
        } else {
            RunOutcome::interrupt(stop.cards.clone())
        };
        events.push(
            RunFinishedEvent::new(scope.validate_conversation()?.as_str(), run.as_str())
                .with_outcome(outcome)
                .into(),
        );
        Ok(events)
    }

    /// Each sub-agent still open, suspended: the run ended on something the caller does
    /// (a client tool, an approval, an input), and the response that brings the answer shows
    /// the rest.
    fn suspend_all(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.open)
            .into_iter()
            .map(|open| {
                open.suspended.unwrap_or_else(|| {
                    let suspended = SubagentFinishedEvent::new(open.child.as_str()).with_outcome(
                        SubagentOutcome::Suspended {
                            interrupt_ids: None,
                        },
                    );
                    match open.metadata {
                        Some(metadata) => Event::from(suspended).with_metadata(metadata),
                        None => suspended.into(),
                    }
                })
            })
            .collect()
    }

    /// Each sub-agent still open, closed as stopped (`SUBAGENT_ERROR` with code `CANCELLED`).
    fn stop_all(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.open)
            .into_iter()
            .map(|open| {
                crate::translate::subagent_error(
                    &open.child,
                    crate::translate::SUBAGENT_STOPPED,
                    crate::translate::SUBAGENT_CANCELLED,
                )
            })
            .collect()
    }
}

/// What follows the end of a run a response follows.
enum After {
    /// One private child has an approval for this request.
    Suspend(Box<Suspension>),
    /// Its terminal frame: it waits for nothing, or for the caller too.
    Done,
    /// Its sub-agents work: look again later.
    Wait,
    /// This run carries it on.
    Next(RunId),
    /// Its parked calls were closed and nothing carries it on.
    Stopped,
}

/// For a run that ended `succeeded` after parking `delegate_task` calls: the run that carries it on
/// once its sub-agents are done, as `RunHandle::wait` follows it (subagents.md "세워 두기"). A
/// run waiting for the caller ends the response unless the interrupt was already closed
/// when this POST was accepted. In that case follow the answer recorded in its continuation.
async fn after_run(
    store: &SubscriptionReads,
    run: &RunRecord,
    admission: &mut Admission,
) -> Result<After> {
    let closed_at_admission =
        admission.ended_before_post(run) && !admission.open.iter().any(|q| q.run_id == run.run_id);
    let answered = run.status == RunStatus::Interrupted && closed_at_admission;
    // A stop while the parent still ran closed its parked calls. Their news is stored
    // after RUN_FINISHED, outside this response's run, so close them here as well.
    if run.status == RunStatus::Cancelled {
        return Ok(After::Stopped);
    }
    if run.status != RunStatus::Succeeded && !answered {
        return Ok(After::Done);
    }
    let questions = store
        .questions(&QuestionQuery::new(&run.scope).run(run.run_id.clone()))
        .await?;
    // A client-only wait ends with success. Apply the same admission
    // boundary as for approvals, including when a child worked beside it.
    let client_answered = closed_at_admission
        && questions
            .iter()
            .any(|q| q.blocking && q.kind == QuestionKind::ClientTool);
    let delegated: Vec<_> = questions
        .iter()
        .filter(|question| question.kind == QuestionKind::Subagent)
        .collect();
    if !delegated.is_empty()
        && let Some(post) = &mut admission.delegated
        && let Some(stop) = post.replay(store, run).await?
    {
        return Ok(After::Suspend(Box::new(stop)));
    }
    if !answered
        && !client_answered
        && questions
            .iter()
            .any(|q| q.blocking && q.kind != QuestionKind::Subagent)
    {
        return Ok(After::Done);
    }
    if delegated
        .iter()
        .any(|q| q.status == QuestionStatus::Pending)
    {
        if let Some(post) = &admission.delegated
            && let Some(stop) = post
                .choose(
                    store,
                    &run.scope,
                    &delegated,
                    run.last_event_seq.unwrap_or_default(),
                )
                .await?
        {
            return Ok(After::Suspend(Box::new(stop)));
        }
        return Ok(After::Wait);
    }
    if answered || client_answered {
        return resume_answer(store, run).await;
    }
    if delegated.is_empty() {
        return Ok(After::Done);
    }
    // The first run made to continue it reads the results (core C1).
    let first = store
        .first_continuation(&run.scope, &run.agent, &run.run_id)
        .await?;
    Ok(match first {
        Some(carrier) => After::Next(carrier),
        None if delegated
            .iter()
            .any(|question| question.status == QuestionStatus::Cancelled) =>
        {
            After::Stopped
        }
        None => After::Done,
    })
}

async fn resume_answer(store: &SubscriptionReads, run: &RunRecord) -> Result<After> {
    Ok(store
        .first_continuation(&run.scope, &run.agent, &run.run_id)
        .await?
        .map_or(After::Done, After::Next))
}

/// Delivery stores a sub-agent's result outside any run (A11). Restore it only when
/// replaying the carrier that announced it, so an earlier response that stopped at a
/// client tool or approval cannot acquire results from a later request.
async fn carried_results(store: &SubscriptionReads, run: &RunRecord) -> Result<Vec<StoredMessage>> {
    let Some(asking) = &run.continues else {
        return Ok(Vec::new());
    };
    let query = QuestionQuery::new(&run.scope)
        .run(asking)
        .kind(QuestionKind::Subagent)
        .status(QuestionStatus::Answered);
    let questions = store.questions(&query).await?;
    if questions.is_empty()
        || store
            .first_continuation(&run.scope, &run.agent, asking)
            .await?
            .as_ref()
            != Some(&run.run_id)
    {
        return Ok(Vec::new());
    }
    let calls = ToolCallQuery::new(&run.scope).ids(
        questions
            .into_iter()
            .filter_map(|question| question.tool_call_id),
    );
    let mut results = Vec::new();
    for seq in store
        .tool_calls(&calls)
        .await?
        .into_iter()
        .filter_map(|call| call.result_seq)
    {
        let message = MessageQuery::new(&run.scope)
            .after_seq(seq.saturating_sub(1))
            .through_seq(seq)
            .visible_only();
        results.extend(store.messages(&message).await?);
    }
    Ok(results)
}

async fn restore_messages(
    store: &SubscriptionReads,
    scope: &ExecutionScope,
    runs: &HashSet<RunId>,
    history: &[ag_ui::Message],
) -> Result<Vec<ag_ui::Message>> {
    let mut stored = Vec::new();
    for run in runs {
        let query = MessageQuery::new(scope).run(run).visible_only();
        stored.extend(store.messages(&query).await?);
        if let Some(record) = store.run(&RunRef::new(scope, run.clone())).await? {
            stored.extend(carried_results(store, &record).await?);
        }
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

fn client_calls<'a>(questions: impl Iterator<Item = &'a QuestionRecord>) -> Vec<ag_ui::ToolCallId> {
    questions
        .filter(|q| q.kind == QuestionKind::ClientTool && q.blocking)
        .filter_map(|q| q.tool_call_id.as_ref())
        .map(|id| ag_ui::ToolCallId::from(id.as_str()))
        .collect()
}

async fn success(store: &SubscriptionReads, run: &RunRecord) -> Result<RunOutcome> {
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
    store: &SubscriptionReads,
    run: &RunRecord,
    recorded: Option<RunOutcome>,
    admission: &Admission,
) -> Result<Event> {
    let outcome = match run.status {
        RunStatus::Failed => {
            return Ok(run
                .error
                .as_ref()
                .map_or_else(|| Event::run_error("run failed"), failure));
        }
        RunStatus::Cancelled => RunOutcome::Cancelled,
        RunStatus::Interrupted | RunStatus::Succeeded if admission.ended_before_post(run) => {
            admission
                .waiting(|q| q.run_id == run.run_id)
                .unwrap_or(RunOutcome::Success)
        }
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
        RunStatus::Succeeded if admission.through.is_some() => {
            // This run ended after the POST. Reconstruct the calls it left for the client
            // at that point even if a subsequent POST has already supplied their results.
            let query = QuestionQuery::new(&run.scope)
                .run(run.run_id.clone())
                .kind(QuestionKind::ClientTool);
            let questions = store.questions(&query).await?;
            let ids = client_calls(questions.iter());
            if ids.is_empty() {
                RunOutcome::Success
            } else {
                RunOutcome::success_with_pending_tool_calls(ids)
            }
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
