//! `ThreadProjection`: the catch-up events of each start (output.md "시작하는 방법"; phase 5
//! review §1; rulings items 1, 2, 3, 8, 9).
//!
//! The catch-up is made from what is stored, so it is the same on every process; it is not in
//! the log and has no sequence numbers. `RunProgress` and `Prelude` serve the run in progress
//! (and a run open at `n`); every other catch-up is built from the store. This module is pure:
//! it gets what `subscribe` read and returns events.

use std::collections::HashSet;

use ag_ui::client::Applier;
use ag_ui::server::{EventVerifier, Rule, RunProgress};
use ag_ui::{Event, Message, MessageId, RunFinishedEvent, RunOutcome, RunStartedEvent};
use serde_json::json;
use stonetread_core::{PendingQuestion, RunId, ThreadId};

use crate::wire;

/// What the store said, read in the order of `subscribe` (brief 2.7).
#[derive(Debug, Clone, Default)]
pub(crate) struct Stored {
    /// Every visible message with seq <= L, cards filled from their questions, as AG-UI
    /// messages.
    pub conversation: Vec<Message>,
    /// The thread's shared state as the last finished run left it.
    pub state: Option<serde_json::Value>,
    /// The thread's open interrupts (pending, blocking approval, input, retry questions).
    pub open_interrupts: Vec<PendingQuestion>,
}

/// A catch-up, and what refused part of it while it was built: the library's fold, the run's
/// replay or the check of the result. A refusal is reported; the catch-up is still sent (brief
/// 2.5, rulings item 4).
#[derive(Debug, Default)]
pub(crate) struct CatchUp {
    pub events: Vec<Event>,
    pub refusals: Vec<String>,
}

/// The catch-up run's id (rulings item 3): the same on every process, and never a stored run's
/// id, because core's id rule refuses a space (brief 6.13).
pub(crate) fn catch_up_run_id(thread_id: &ThreadId, position: u64) -> RunId {
    RunId::from(format!("catch-up {thread_id} {position}"))
}

/// `join` while a run is in progress (output.md's first sequence; review J1, J2, J9, J13).
/// `run_events`: the running run's stored events from its `RUN_STARTED` up to the position,
/// decoded.
pub(crate) fn join_running(
    thread_id: &ThreadId,
    position: u64,
    stored: &Stored,
    run_events: &[Event],
) -> CatchUp {
    let mut refusals = Vec::new();
    let (conversation, state) = completed(stored, run_events, &mut refusals);

    let mut progress = RunProgress::new();
    // A continuing run starts with the result of an earlier run's call: without the seed the
    // replay fails `UnknownId` (review J3).
    progress.seed(&stored.conversation);
    if let Err(error) = progress.replay(run_events) {
        // The progress stays as it was up to the refused event (review T2).
        refusals.push(format!("the running run's replay was refused: {error}"));
    }

    let mut events = Vec::new();
    // Another agent's open approval is shown at once, not when this run ends (rulings item 1;
    // review J9).
    if !stored.open_interrupts.is_empty() {
        let id = catch_up_run_id(thread_id, position);
        events.push(RunStartedEvent::new(thread_id.as_str(), id.as_str()).into());
        events.push(finished(thread_id, &id, &stored.open_interrupts));
    }
    events.extend(
        progress
            .prelude()
            .messages(conversation)
            .state(state)
            .into_events(),
    );
    checked(stored, events, refusals)
}

/// `join` while no run is in progress (output.md's second sequence; review J4): four events
/// from the store, the open interrupts read from the questions, whatever the last run ended
/// with and whether or not its events are pruned.
pub(crate) fn join_idle(thread_id: &ThreadId, position: u64, stored: &Stored) -> CatchUp {
    let id = catch_up_run_id(thread_id, position);
    let events = vec![
        RunStartedEvent::new(thread_id.as_str(), id.as_str()).into(),
        Event::messages_snapshot(stored.conversation.clone()),
        // A joining client's state is not trusted: always a snapshot, `{}` when there is none
        // (brief 6.14).
        Event::state_snapshot(stored.state.clone().unwrap_or_else(|| json!({}))),
        finished(thread_id, &id, &stored.open_interrupts),
    ];
    checked(stored, events, Vec::new())
}

/// A reopening catch-up, and whether its replay met a result for a call it did not know: the
/// caller then reads the conversation and reopens again with it as the seed (review F7).
#[derive(Debug)]
pub(crate) struct Reopened {
    pub catch_up: CatchUp,
    pub unknown_id: bool,
}

/// `after(n)` with a run open at `n` (output.md's third sequence; review J5, J8, J12): that
/// run's events from its `RUN_STARTED` up to `n`, decoded; `seed` is the stored conversation, or
/// nothing on a first try. Each open entity's start alone, no snapshot: the client holds the rest
/// already.
pub(crate) fn reopen(seed: &[Message], run_events: &[Event]) -> Reopened {
    let mut refusals = Vec::new();
    let mut progress = RunProgress::new();
    progress.seed(seed);
    let mut unknown_id = false;
    if let Err(error) = progress.replay(run_events) {
        unknown_id = error.rule == Rule::UnknownId;
        refusals.push(format!(
            "the run's replay up to the position was refused: {error}"
        ));
    }
    let events = progress.prelude().reopen_only().into_events();
    let stored = Stored {
        conversation: seed.to_vec(),
        ..Stored::default()
    };
    Reopened {
        catch_up: checked(&stored, events, refusals),
        // Only an unseeded replay is tried again.
        unknown_id: unknown_id && seed.is_empty(),
    }
}

/// The catch-up run of a subscription that would otherwise end with nothing (brief 2.7, review
/// Q2): `RUN_STARTED` and a `RUN_FINISHED` carrying the open interrupts, or success.
pub(crate) fn catch_up_run(
    thread_id: &ThreadId,
    position: u64,
    open: &[PendingQuestion],
) -> Vec<Event> {
    let id = catch_up_run_id(thread_id, position);
    vec![
        RunStartedEvent::new(thread_id.as_str(), id.as_str()).into(),
        finished(thread_id, &id, open),
    ]
}

/// `RUN_FINISHED` carrying the open interrupts, or success when there are none.
fn finished(thread_id: &ThreadId, run_id: &RunId, open: &[PendingQuestion]) -> Event {
    let outcome = if open.is_empty() {
        RunOutcome::Success
    } else {
        RunOutcome::interrupt(open.iter().map(wire::interrupt).collect::<Vec<_>>())
    };
    RunFinishedEvent::new(thread_id.as_str(), run_id.as_str())
        .with_outcome(outcome)
        .into()
}

/// The stored conversation completed from the running run's events (review §1 "What has to be
/// fed" 3; rulings item 2): a step's reasoning and answer are stored after the whole response,
/// and activities and the state change in rows only when the run finishes. The library's
/// client `Applier` folds the run, seeded with the stored activities and the thread's state
/// only (seeding it with stored text would apply their events twice). From it: the state; every
/// activity, replacing the stored one; every message not stored, appended in the fold's order.
fn completed(
    stored: &Stored,
    run_events: &[Event],
    refusals: &mut Vec<String>,
) -> (Vec<Message>, serde_json::Value) {
    let activities: Vec<Message> = stored
        .conversation
        .iter()
        .filter(|message| matches!(message, Message::Activity(_)))
        .cloned()
        .collect();
    let mut fold = Applier::new()
        .with_messages(activities)
        .with_state(stored.state.clone().unwrap_or_else(|| json!({})));
    for (index, event) in run_events.iter().enumerate() {
        if let Err(error) = fold.apply(event) {
            refusals.push(format!(
                "the conversation's fold refused the running run's event {index} ({}): {error}",
                event.event_type()
            ));
        }
    }
    let stored_ids: HashSet<&MessageId> = stored.conversation.iter().map(Message::id).collect();
    let mut conversation = stored.conversation.clone();
    for message in fold.messages() {
        if !stored_ids.contains(message.id()) {
            conversation.push(message.clone());
        } else if matches!(message, Message::Activity(_))
            && let Some(kept) = conversation
                .iter_mut()
                .find(|kept| kept.id() == message.id())
        {
            *kept = message.clone();
        }
    }
    (conversation, fold.state().clone())
}

/// Each catch-up is observed by a fresh producer-side verifier seeded with the stored
/// conversation, in debug builds and in tests; a refusal is reported and the catch-up is still
/// sent (brief 2.5 "Checked once when built"; review §2).
fn checked(stored: &Stored, events: Vec<Event>, mut refusals: Vec<String>) -> CatchUp {
    if cfg!(debug_assertions) {
        let mut verifier = EventVerifier::new();
        verifier.seed(&stored.conversation);
        for (index, event) in events.iter().enumerate() {
            if let Err(error) = verifier.observe(event) {
                refusals.push(format!("the catch-up's event {index} was refused: {error}"));
                break;
            }
        }
    }
    CatchUp { events, refusals }
}
