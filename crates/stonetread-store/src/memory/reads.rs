//! Plain reads of what is committed.

use std::collections::HashMap;

use stonetread_core::{
    AgentKey, CompactionRecord, Error, ErrorCode, MessageQuery, ModelCallRecord, QuestionQuery,
    QuestionRecord, QuestionStatus, Result, Role, RunQuery, RunRecord, RunRef, RunStatus,
    RunSummary, RunSummaryQuery, RunsOn, StoredConversation, StoredEvent, StoredMessage,
    ThreadHead, ThreadId, ThreadRecord, ToolCall, ToolCallQuery, ToolCallRecord,
    split_toolset_tool,
};

use super::state::{ThreadState, World};

pub(super) fn thread(world: &World, thread_id: &ThreadId) -> Option<ThreadRecord> {
    world
        .threads
        .get(thread_id)
        .map(|thread| thread.rows.thread.clone())
}

/// RD8: one moment, under the world's lock.
pub(super) fn conversation(world: &World, thread_id: &ThreadId) -> Result<StoredConversation> {
    let Some(state) = world.threads.get(thread_id) else {
        return Err(Error::thread_not_found(thread_id));
    };
    if state.rows.thread.deleted_at.is_some() {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{thread_id}` is deleted"),
        ));
    }
    let visible = MessageQuery::new(thread_id.clone()).visible_only();
    Ok(StoredConversation {
        thread: state.rows.thread.clone(),
        messages: messages(world, &visible),
        questions: state
            .rows
            .questions
            .iter()
            .map(|row| &row.question)
            .filter(|question| question.status == QuestionStatus::Pending || !question.blocking)
            .cloned()
            .collect(),
    })
}

pub(super) fn thread_heads(world: &World, thread_ids: &[ThreadId]) -> Vec<ThreadHead> {
    thread_ids
        .iter()
        .filter_map(|thread_id| world.threads.get(thread_id))
        .map(|thread| {
            let record = &thread.rows.thread;
            ThreadHead {
                thread_id: record.thread_id.clone(),
                last_event_seq: record.last_event_seq,
                last_pruned_event_seq: record.last_pruned_event_seq,
                running_run: record.running_run.clone(),
                deleted_at: record.deleted_at,
            }
        })
        .collect()
}

pub(super) fn run(world: &World, run: &RunRef) -> Option<RunRecord> {
    world
        .threads
        .get(&run.thread_id)?
        .rows
        .run(&run.run_id)
        .cloned()
}

/// X4: of these runs, the running ones whose stop was asked for.
pub(super) fn cancel_requests(world: &World, runs: &[RunRef]) -> Vec<RunRef> {
    runs.iter()
        .filter(|run| {
            self::run(world, run).is_some_and(|record| {
                record.status == RunStatus::Running && record.cancel_requested_at.is_some()
            })
        })
        .cloned()
        .collect()
}

pub(super) fn runs(world: &World, query: &RunQuery) -> Vec<RunRecord> {
    let Some(thread) = world.threads.get(&query.thread_id) else {
        return Vec::new();
    };
    // Made order (the rows are kept in it), or by `input_through_seq` from the highest, the
    // newer made first among equals; `limit` after the order (RD3).
    let mut found: Vec<&RunRecord> = thread
        .rows
        .runs
        .iter()
        .map(|row| &row.run)
        .filter(|run| {
            query.agent.as_ref().is_none_or(|agent| run.agent == *agent)
                && (query.statuses.is_empty() || query.statuses.contains(&run.status))
                && query
                    .created_before
                    .is_none_or(|before| run.created_at < before)
        })
        .collect();
    if query.highest_input_first {
        found.reverse();
        found.sort_by_key(|run| std::cmp::Reverse(run.input_through_seq));
    }
    found
        .into_iter()
        .take(limit(query.limit))
        .cloned()
        .collect()
}

/// Messages in order (RD1), of the roles asked for (RD7), with an assistant message's tool
/// calls filled back in from their rows (storage.md "tool call이 어떻게 허용됐는가").
pub(super) fn messages(world: &World, query: &MessageQuery) -> Vec<StoredMessage> {
    let Some(thread) = world.threads.get(&query.thread_id) else {
        return Vec::new();
    };
    let log = &thread.log.messages;
    let from = log.partition_point(|message| message.seq <= query.after_seq);
    let calls = calls_by_message(thread);
    log[from..]
        .iter()
        .take_while(|message| {
            query
                .through_seq
                .is_none_or(|through| message.seq <= through)
        })
        .filter(|message| {
            query
                .run
                .as_ref()
                .is_none_or(|run| message.run_id.as_ref() == Some(run))
                && (!query.visible_only || message.visible)
                && (query.roles.is_empty() || query.roles.contains(&message.role))
        })
        .take(limit(query.limit))
        .map(|message| {
            let mut message = message.clone();
            if message.role == Role::Assistant
                && let Some(calls) = calls.get(&message.seq)
            {
                message.message.tool_calls.clone_from(calls);
            }
            message
        })
        .collect()
}

fn calls_by_message(thread: &ThreadState) -> HashMap<u64, Vec<ToolCall>> {
    let mut calls: HashMap<u64, Vec<ToolCall>> = HashMap::new();
    for call in &thread.rows.tool_calls {
        let mut made = ToolCall::new(
            call.tool_call_id.clone(),
            call.name.clone(),
            call.arguments.clone(),
        )
        .runs_on(call.runs_on);
        // A toolset tool is named `toolset__tool`; the row keeps the name only.
        if call.runs_on == RunsOn::Toolset
            && let Some((toolset, _)) = split_toolset_tool(&call.name)
        {
            made = made.toolset(toolset);
        }
        if let Some(account) = &call.account {
            made = made.account(account.clone());
        }
        calls.entry(call.message_seq).or_default().push(made);
    }
    calls
}

pub(super) fn tool_calls(world: &World, query: &ToolCallQuery) -> Vec<ToolCallRecord> {
    let Some(thread) = world.threads.get(&query.thread_id) else {
        return Vec::new();
    };
    let agent_of = |call: &ToolCallRecord| -> Option<&AgentKey> {
        thread.rows.run(&call.run_id).map(|run| &run.agent)
    };
    let mut calls: Vec<ToolCallRecord> = thread
        .rows
        .tool_calls
        .iter()
        .filter(|call| {
            query
                .ids
                .as_ref()
                .is_none_or(|ids| ids.contains(&call.tool_call_id))
                && query.run.as_ref().is_none_or(|run| call.run_id == *run)
                && query
                    .agent
                    .as_ref()
                    .is_none_or(|agent| agent_of(call) == Some(agent))
                && (query.statuses.is_empty() || query.statuses.contains(&call.status))
                && (!query.without_result || call.result_seq.is_none())
        })
        .cloned()
        .collect();
    calls.sort_by_key(|call| (call.message_seq, call.ordinal));
    calls
}

pub(super) fn questions(world: &World, query: &QuestionQuery) -> Vec<QuestionRecord> {
    let Some(thread) = world.threads.get(&query.thread_id) else {
        return Vec::new();
    };
    thread
        .rows
        .questions
        .iter()
        .map(|row| &row.question)
        .filter(|question| {
            query
                .ids
                .as_ref()
                .is_none_or(|ids| ids.contains(&question.question_id))
                && query.status.is_none_or(|status| question.status == status)
                && query
                    .agent
                    .as_ref()
                    .is_none_or(|agent| question.agent == *agent)
                && query
                    .tool_call
                    .as_ref()
                    .is_none_or(|call| question.tool_call_id.as_ref() == Some(call))
                && query
                    .blocking
                    .is_none_or(|blocking| question.blocking == blocking)
        })
        .cloned()
        .collect()
}

pub(super) fn latest_compaction(
    world: &World,
    thread_id: &ThreadId,
    agent: &AgentKey,
) -> Option<CompactionRecord> {
    world
        .threads
        .get(thread_id)?
        .rows
        .compactions
        .iter()
        .filter(|compaction| compaction.agent == *agent)
        .max_by_key(|compaction| compaction.through_seq)
        .cloned()
}

pub(super) fn model_calls(world: &World, run: &RunRef) -> Vec<ModelCallRecord> {
    let Some(thread) = world.threads.get(&run.thread_id) else {
        return Vec::new();
    };
    thread
        .log
        .model_calls
        .iter()
        .filter(|call| call.run_id == run.run_id)
        .cloned()
        .collect()
}

pub(super) fn events(
    world: &World,
    thread_id: &ThreadId,
    after_seq: u64,
    through_seq: Option<u64>,
    count: u32,
) -> Vec<StoredEvent> {
    let Some(thread) = world.threads.get(thread_id) else {
        return Vec::new();
    };
    let log = &thread.log.events;
    let from = log.partition_point(|event| event.seq <= after_seq);
    log[from..]
        .iter()
        .take_while(|event| through_seq.is_none_or(|through| event.seq <= through))
        .take(limit(Some(count)))
        .cloned()
        .collect()
}

/// Newest first. A list of threads is a scope: an empty one matches nothing.
pub(super) fn run_summaries(world: &World, query: &RunSummaryQuery) -> Vec<RunSummary> {
    let mut found: Vec<(u64, RunSummary)> = Vec::new();
    for (thread_id, thread) in &world.threads {
        if let Some(threads) = &query.threads
            && !threads.contains(thread_id)
        {
            continue;
        }
        for row in &thread.rows.runs {
            let run = &row.run;
            if run.status == RunStatus::Succeeded
                && query.agent.as_ref().is_none_or(|agent| run.agent == *agent)
                && let Some(summary) = &run.summary
            {
                found.push((row.order, summary.clone()));
            }
        }
    }
    found.sort_by_key(|(order, summary)| std::cmp::Reverse((summary.finished_at, *order)));
    found
        .into_iter()
        .take(limit(query.limit))
        .map(|(_, summary)| summary)
        .collect()
}

fn limit(limit: Option<u32>) -> usize {
    limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX))
}
