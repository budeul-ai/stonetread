//! Plain reads of what is committed.

use stonetread_core::{
    AgentKey, CompactionRecord, Error, ErrorCode, ExecutionScope, MessageQuery, ModelCallRecord,
    QuestionQuery, QuestionRecord, QuestionStatus, Result, Role, RunId, RunQuery, RunRecord,
    RunRef, RunStatus, RunSummary, RunSummaryQuery, RunsOn, StoredConversation, StoredEvent,
    StoredMessage, ThreadHead, ThreadRecord, ToolCall, ToolCallQuery, ToolCallRecord,
    split_toolset_tool,
};

use super::state::World;

pub(super) fn thread(world: &World, scope: &ExecutionScope) -> Option<ThreadRecord> {
    world
        .scopes
        .get(scope)
        .and_then(|thread| thread.rows.thread_record())
}

/// RD8: one moment, under the world's lock.
pub(super) fn conversation(world: &World, scope: &ExecutionScope) -> Result<StoredConversation> {
    let Some(state) = world.scopes.get(scope) else {
        return Err(Error::thread_not_found(scope));
    };
    let Some(thread) = state.rows.thread_record() else {
        return Err(Error::thread_not_found(scope));
    };
    if thread.deleted_at.is_some() {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{scope}` is deleted"),
        ));
    }
    let visible = MessageQuery::new(scope.clone()).visible_only();
    Ok(StoredConversation {
        thread,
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

pub(super) fn thread_heads(world: &World, thread_ids: &[ExecutionScope]) -> Vec<ThreadHead> {
    let mut seen = std::collections::HashSet::new();
    thread_ids
        .iter()
        .filter(|scope| thread_ids.len() == 1 || seen.insert(*scope))
        .filter_map(|scope| world.scopes.get(scope))
        .map(|thread| {
            let record = &thread.rows;
            ThreadHead {
                scope: record.scope.clone(),
                last_event_seq: record.last_event_seq,
                last_pruned_event_seq: record.last_pruned_event_seq,
                running_run: record.running_run.clone(),
                deleted_at: record.deleted_at,
            }
        })
        .collect()
}

pub(super) fn run(world: &World, run: &RunRef) -> Option<RunRecord> {
    world.scopes.get(&run.scope)?.rows.run(&run.run_id).cloned()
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

pub(super) fn first_continuation(
    world: &World,
    scope: &ExecutionScope,
    agent: &AgentKey,
    asking: &RunId,
) -> Option<RunId> {
    world
        .scopes
        .get(scope)?
        .rows
        .runs
        .iter()
        // During a chunked purge the asking run can disappear first. Match
        // MySQL's ON DELETE SET NULL and only consider its later readers.
        .skip_while(|row| &row.run.run_id != asking)
        .skip(1)
        .find(|row| &row.run.agent == agent && row.run.continues.as_ref() == Some(asking))
        .map(|row| row.run.run_id.clone())
}

pub(super) fn runs(world: &World, query: &RunQuery) -> Vec<RunRecord> {
    let Some(thread) = world.scopes.get(&query.scope) else {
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
    let Some(thread) = world.scopes.get(&query.scope) else {
        return Vec::new();
    };
    let log = &thread.log;
    let page = if let Some(id) = &query.public_id_hint {
        let key = (String::new(), id.clone());
        let Some(row) = log.message_keys.get(&key).and_then(|&seq| log.message(seq)) else {
            return Vec::new();
        };
        if !row.visible || row.seq <= query.after_seq {
            return Vec::new();
        }
        std::slice::from_ref(row)
    } else {
        let from = log
            .messages
            .partition_point(|message| message.seq <= query.after_seq);
        &log.messages[from..]
    };
    let Some(start) = page.first() else {
        return Vec::new();
    };
    // Start both sorted lists at the page boundary. Only materialize calls for
    // messages that survived the filters and limit, while holding the store lock.
    let calls = &thread.rows.tool_calls;
    let first = calls.partition_point(|call| call.message_seq < start.seq);
    let mut calls = calls[first..].iter().peekable();
    page.iter()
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
                && query
                    .context_for
                    .as_ref()
                    .is_none_or(|key| message.is_read_by(key))
                && (!query.visible_only || message.visible)
                && (query.roles.is_empty() || query.roles.contains(&message.role))
        })
        .take(limit(query.limit))
        .map(|message| {
            let mut message = message.clone();
            if message.role == Role::Assistant {
                while let Some(call) = calls.next_if(|call| call.message_seq <= message.seq) {
                    if call.message_seq == message.seq {
                        message.message.tool_calls.push(stored_call(call));
                    }
                }
            }
            message
        })
        .collect()
}

fn stored_call(call: &ToolCallRecord) -> ToolCall {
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
    made.account_owner.clone_from(&call.account_owner);
    made.target.clone_from(&call.target);
    if let Some(account) = &call.account {
        made = made.account(account.clone());
    }
    made
}

pub(super) fn tool_calls(world: &World, query: &ToolCallQuery) -> Vec<ToolCallRecord> {
    let Some(thread) = world.scopes.get(&query.scope) else {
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

/// Parent membership is recorded by private run admission, never by the caller.
pub(super) fn delegated_questions(
    world: &World,
    thread: &stonetread_core::ThreadId,
    ids: &[stonetread_core::QuestionId],
) -> Vec<QuestionRecord> {
    let parent = ExecutionScope::from(thread);
    if world
        .scopes
        .get(&parent)
        .is_none_or(|entry| entry.rows.deleted_at.is_some())
    {
        return Vec::new();
    }
    world
        .scopes
        .values()
        .filter(|entry| {
            entry.rows.parent.as_ref() == Some(&parent) && entry.rows.deleted_at.is_none()
        })
        .flat_map(|entry| &entry.rows.questions)
        .map(|row| &row.question)
        .filter(|q| {
            let selected = if ids.is_empty() {
                q.status == QuestionStatus::Pending
            } else {
                ids.contains(&q.question_id)
            };
            selected && crate::checks::delegated_question(q, thread)
        })
        .cloned()
        .collect()
}

pub(super) fn question_candidates(
    world: &World,
    query: &stonetread_core::store::QuestionSearch,
    known: &std::collections::BTreeMap<String, (stonetread_core::ThreadId, u64)>,
) -> Result<(stonetread_core::store::QuestionBatch, Vec<String>)> {
    let mut result = Vec::new();
    for state in world.scopes.values() {
        let rows = &state.rows;
        if rows.is_closed() || query.run.as_ref().is_some_and(|r| r.scope != rows.scope) {
            continue;
        }
        let owner = if let Some(parent) = &rows.parent {
            let Some(entry) = world.scopes.get(parent) else {
                continue;
            };
            if entry.rows.is_closed() {
                continue;
            }
            &entry.rows
        } else {
            rows
        };
        if query
            .thread
            .as_ref()
            .is_some_and(|id| owner.scope.conversation_id() != Some(id))
        {
            continue;
        }
        for row in &rows.questions {
            let q = &row.question;
            let body = &q.body;
            if q.status != QuestionStatus::Pending
                || !q.gates_call
                || !q.is_interrupt()
                || q.expires_at.is_some_and(|t| t <= query.now)
                || query
                    .after
                    .is_some_and(|after| (q.created_at, row.order) <= after)
                || !query.recheck.is_empty() && !query.recheck.contains(&row.order)
                || body.origin.subagent.as_ref().is_some_and(|id| {
                    !owner.questions.iter().any(|parent| {
                        let wait = &parent.question;
                        wait.status == QuestionStatus::Pending
                            && wait.kind == stonetread_core::QuestionKind::Subagent
                            && wait.expires_at.is_none_or(|t| t > query.now)
                            && wait
                                .body
                                .subagent
                                .as_ref()
                                .is_some_and(|child| child.run_id == *id)
                    })
                })
                || query.responder.as_ref().is_some_and(|by| {
                    body.account_owner.as_ref().or(body.requested_by.as_ref()) != Some(by)
                })
                || query.kind.is_some_and(|kind| q.kind != kind)
                || query.run.as_ref().is_some_and(|r| q.run_id != r.run_id)
                || query
                    .task
                    .as_ref()
                    .is_some_and(|id| body.origin.task.as_ref() != Some(id))
                || query
                    .agent_instance
                    .as_ref()
                    .is_some_and(|id| body.agent_instance.as_ref() != Some(id))
            {
                continue;
            }
            crate::checks::question_parent(q, rows.parent.as_ref())?;
            result.push((row.order, q));
        }
    }
    result.sort_unstable_by_key(|(order, q)| (q.created_at, *order));
    let items: Vec<_> = result
        .into_iter()
        .take(query.limit as usize)
        .map(|(order, q)| (order, q.clone()))
        .collect();
    let mut batch = stonetread_core::store::QuestionBatch {
        items,
        ..Default::default()
    };
    let mut unchanged = Vec::new();
    for root in crate::checks::question_roots(&batch.items) {
        let Some(team) = world.teams.get(root).filter(|team| team.active) else {
            continue;
        };
        if known
            .get(root)
            .is_some_and(|(thread, version)| thread == &team.thread && *version == team.version)
        {
            unchanged.push(root.to_owned());
        } else {
            batch.teams.push(team.clone());
        }
    }
    Ok((batch, unchanged))
}

pub(super) fn questions(world: &World, query: &QuestionQuery) -> Vec<QuestionRecord> {
    let Some(thread) = world.scopes.get(&query.scope) else {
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
                && query.kind.is_none_or(|kind| question.kind == kind)
                && query.run.as_ref().is_none_or(|run| question.run_id == *run)
        })
        .cloned()
        .collect()
}

pub(super) fn latest_compaction(
    world: &World,
    scope: &ExecutionScope,
    agent: &AgentKey,
) -> Option<CompactionRecord> {
    world
        .scopes
        .get(scope)?
        .rows
        .compactions
        .iter()
        .filter(|compaction| compaction.agent == *agent)
        .max_by_key(|compaction| compaction.through_seq)
        .cloned()
}

pub(super) fn model_calls(world: &World, run: &RunRef) -> Vec<ModelCallRecord> {
    let Some(thread) = world.scopes.get(&run.scope) else {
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
    scope: &ExecutionScope,
    after_seq: u64,
    through_seq: Option<u64>,
    count: u32,
) -> Vec<StoredEvent> {
    let Some(thread) = world.scopes.get(scope) else {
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

pub(super) fn event_page(
    world: &World,
    scope: &ExecutionScope,
    after: u64,
    through: Option<u64>,
    count: u32,
    budget: usize,
) -> Vec<StoredEvent> {
    let Some(thread) = world.scopes.get(scope) else {
        return vec![];
    };
    let log = &thread.log.events;
    let start = log.partition_point(|row| row.seq <= after);
    let mut bytes = 0_usize;
    log[start..]
        .iter()
        .take(count as usize)
        .enumerate()
        .take_while(|(i, row)| {
            bytes = bytes.saturating_add(row.payload.to_string().len());
            through.is_none_or(|end| row.seq <= end) && (*i == 0 || bytes <= budget)
        })
        .map(|(_, row)| row.clone())
        .collect()
}

/// Newest first. A list of threads is a scope: an empty one matches nothing.
pub(super) fn run_summaries(world: &World, query: &RunSummaryQuery) -> Vec<RunSummary> {
    let mut found: Vec<(u64, &RunSummary)> = Vec::new();
    for (scope, thread) in &world.scopes {
        let Some(thread_id) = scope.conversation_id() else {
            continue;
        };
        if thread.rows.deleted_at.is_some() {
            continue;
        }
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
                found.push((row.order, summary));
            }
        }
    }
    found.sort_by_key(|(order, summary)| std::cmp::Reverse((summary.finished_at, *order)));
    found
        .into_iter()
        .take(limit(query.limit))
        .map(|(_, summary)| summary.clone())
        .collect()
}

fn limit(limit: Option<u32>) -> usize {
    limit.map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX))
}
