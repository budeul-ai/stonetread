//! A delegated server tool may outlive this response. AG-UI clients require
//! results for calls in the transcript before sending a resume. Keep the child
//! lifecycle live, but publish the parent's call and result together. Never
//! invent a result or change the private approval’s `tool_call_id`.

use std::collections::{HashMap, HashSet};

use ag_ui::{Event, Message, ToolCallId, ToolCallStartEvent};
use stonetread_core::{DELEGATE_TOOL_NAME, Error, Result, RunRecord, ToolCallQuery};

use crate::reads::SubscriptionReads;

#[derive(Default)]
pub(super) struct DelegationCalls {
    held: HashMap<ToolCallId, Vec<Event>>,
    announced: HashSet<ToolCallId>,
}

impl DelegationCalls {
    /// Pass all ordinary calls through in their original order. A snapshot pins
    /// the decision across workers, including replays after a settings change.
    pub(super) async fn hold(
        &mut self,
        store: &SubscriptionReads,
        run: &RunRecord,
        event: &Event,
    ) -> Result<bool> {
        let id = match event {
            Event::ToolCallStart(e) if e.tool_call_name == DELEGATE_TOOL_NAME => {
                let enabled = if run.agent_snapshot.is_some() {
                    can_ask(run)
                } else {
                    // The first page can arrive between reading a queued
                    // record and the agent committing its first step.
                    store
                        .run(&run.run_ref())
                        .await?
                        .as_ref()
                        .is_some_and(can_ask)
                };
                if !enabled {
                    self.announced.insert(e.tool_call_id.clone());
                    return Ok(false);
                }
                self.held
                    .entry(e.tool_call_id.clone())
                    .or_default()
                    .push(event.clone());
                return Ok(true);
            }
            Event::ToolCallArgs(e) => &e.tool_call_id,
            Event::ToolCallEnd(e) => &e.tool_call_id,
            _ => return Ok(false),
        };
        if let Some(frames) = self.held.get_mut(id) {
            frames.push(event.clone());
            return Ok(true);
        }
        Ok(false)
    }

    /// The continuation can be the first run this client sees. Recover only
    /// the exact original public call that the subagent announcement names.
    pub(super) async fn restore(
        &mut self,
        store: &SubscriptionReads,
        run: &RunRecord,
        start: &ag_ui::SubagentStartedEvent,
        history: &[Message],
    ) -> Result<()> {
        let (Some(parent), Some(id)) = (&run.continues, &start.parent_tool_call_id) else {
            return Ok(());
        };
        if self.held.contains_key(id) || self.announced.contains(id) || in_history(history, id) {
            return Ok(());
        }
        let parent_run = stonetread_core::RunRef::new(&run.scope, parent);
        if !store.run(&parent_run).await?.as_ref().is_some_and(can_ask) {
            return Ok(());
        }
        let calls = store
            .tool_calls(&ToolCallQuery::new(&run.scope).ids([id.as_str()]))
            .await?;
        let Some(call) = calls.first().filter(|call| call.name == DELEGATE_TOOL_NAME) else {
            return Err(Error::store(
                "the delegation's public call was not retained",
            ));
        };
        // A continuation can also delegate new work of its own.
        if call.run_id != *parent {
            return Ok(());
        }
        let mut started = ToolCallStartEvent::new(id.clone(), DELEGATE_TOOL_NAME);
        started
            .parent_message_id
            .clone_from(&start.parent_message_id);
        let mut events = vec![started.into()];
        if !call.arguments.is_empty() {
            events.push(Event::tool_call_args(id.clone(), &call.arguments));
        }
        events.push(Event::tool_call_end(id.clone()));
        self.held.insert(id.clone(), events);
        Ok(())
    }

    pub(super) fn before_result(&mut self, id: &ToolCallId, history: &[Message]) -> Vec<Event> {
        let Some(frames) = self.held.remove(id) else {
            return Vec::new();
        };
        self.announced.insert(id.clone());
        if in_history(history, id) {
            return Vec::new();
        }
        frames
    }
}

pub(super) fn can_ask(run: &RunRecord) -> bool {
    run.agent_snapshot.as_ref().is_some_and(|agent| {
        agent
            .subagents
            .iter()
            .any(|target| !target.refuse_questions)
    })
}

fn in_history(history: &[Message], id: &ToolCallId) -> bool {
    history.iter().any(|message| {
        matches!(
            message, Message::Assistant(a)
            if a.tool_calls.iter().flatten().any(|call| call.id == *id)
        )
    })
}
