//! The world lock serializes both journals. Complete all fallible work in
//! the child transaction, then add the parent's receipt before releasing it.
use std::sync::Arc;
use stonetread_core::{
    Error, EventPlan, ExecutionScope, ResponseEnd, ResponseRecorded, Result, RunId, RunRef,
    ThreadInput,
};
use time::UtcDateTime;

use super::state::{World, message_key};
use super::{input, request};
use crate::receipt::{self, Entry, ResponseInput};

pub(super) fn record(
    world: &mut World,
    now: UtcDateTime,
    response: &ResponseInput,
    input: ThreadInput,
    child: &RunRef,
    plan: EventPlan<'_>,
) -> Result<ResponseRecorded> {
    let thread = input.scope.clone();
    let conversation = world
        .scopes
        .get(&thread)
        .ok_or_else(|| Error::thread_not_found(&thread))?;
    if let Some(key) = response.request_key()
        && let Some(prior) = receipt::lookup(&conversation.rows.receipts, key)?
    {
        return response.delegated_replay(prior);
    }
    for message in &input.messages {
        let prior = conversation
            .log
            .message_keys
            .get(&message_key(message))
            .and_then(|seq| conversation.log.message(*seq))
            .ok_or_else(receipt::mixed_input)?;
        crate::rules::check_message_owner(
            message,
            false,
            Some((prior.role.as_str(), prior.run_id.is_none(), !prior.visible)),
        )?;
        crate::rules::check_message_files(message, &prior.parts, &prior.deliverables)?;
    }
    let input = response.child_input(input, child)?;
    let parent = world
        .scopes
        .get(&child.scope)
        .filter(|s| s.rows.parent.as_ref() == Some(&thread))
        .and_then(|s| s.rows.run(&child.run_id))
        .and_then(|r| r.request.subagent_parent.as_ref())
        .filter(|parent| parent.scope() == &thread)
        .ok_or_else(|| Error::invalid_argument("unknown delegated run"))?
        .run_id()
        .clone();
    let target = response.response_target(conversation.rows.run(&parent))?;
    let last = conversation.rows.last_message_seq;
    let outcome = input::record_input(world, now, input, plan)?;
    let (record, writes) = response.delegated_record(outcome, target, last);
    if let Some(writes) = writes {
        let rows = &mut world
            .scopes
            .get_mut(&thread)
            .expect("the child transaction cannot remove its locked parent")
            .rows;
        let entries = writes.entries(rows.last_event_seq, rows.response_questions(), false);
        Arc::make_mut(&mut rows.receipts).extend(entries);
    }
    Ok(record)
}

pub(super) fn blocked(
    world: &World,
    scope: &ExecutionScope,
    viewer: receipt::Viewer<'_>,
    now: UtcDateTime,
) -> bool {
    let Some(conversation) = world.scopes.get(scope) else {
        return false;
    };
    conversation.rows.questions.iter().any(|row| {
        let park = &row.question;
        let Some(child) = viewer.other_child(park, now) else {
            return false;
        };
        world
            .scopes
            .get(&ExecutionScope::standalone(&child.run_id))
            .is_some_and(|journal| {
                journal.rows.parent.as_ref() == Some(scope)
                    && journal.rows.deleted_at.is_none()
                    && journal
                        .rows
                        .questions
                        .iter()
                        .any(|q| receipt::blocks(park, &q.question, now))
            })
    })
}

pub(super) fn finish(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    request: &RunId,
    end: ResponseEnd,
) -> Result<ResponseEnd> {
    request::refuse_closed(world, scope)?;
    let conversation = world
        .scopes
        .get(scope)
        .ok_or_else(|| Error::thread_not_found(scope))?;
    let key = format!("r:{request}");
    let Some(Entry::Request(receipt)) = conversation.rows.receipts.get(&key) else {
        return Err(Error::invalid_argument("untracked response"));
    };
    if let Some(first) = receipt.boundary.as_ref().and_then(|b| b.end.as_ref()) {
        return Ok(first.clone());
    }
    if receipt.queued_ack(&end)
        && let Some(viewer) = receipt.queued_viewer(&end, conversation.rows.run(&end.parent))?
        && !blocked(world, scope, viewer, now)
    {
        return Err(receipt::not_waiting());
    }
    if let Some(child) = &end.child {
        receipt.check_end_owner(conversation.rows.run(&end.parent))?;
        let journal = world
            .scopes
            .get(&child.scope)
            .filter(|s| s.rows.parent.as_ref() == Some(scope))
            .ok_or_else(|| Error::invalid_argument("unknown delegated run"))?;
        let parent = journal
            .rows
            .run(&child.run_id)
            .and_then(|r| r.request.subagent_parent.as_ref())
            .filter(|parent| parent.scope() == scope && parent.run_id() == &end.parent)
            .ok_or_else(|| Error::invalid_argument("wrong delegated parent"))?;
        if !conversation.rows.waits_for_child(parent, now) {
            return Err(receipt::not_waiting());
        }
        receipt::check_pending(
            scope,
            child,
            &end,
            now,
            journal.rows.questions.iter().map(|q| &q.question),
        )?;
    }
    let rows = &mut world
        .scopes
        .get_mut(scope)
        .ok_or_else(|| Error::thread_not_found(scope))?
        .rows;
    let Some(Entry::Request(record)) = Arc::make_mut(&mut rows.receipts).get_mut(&key) else {
        return Err(Error::invalid_argument("untracked response"));
    };
    receipt::bind_end(record, rows.last_event_seq, end)
}
