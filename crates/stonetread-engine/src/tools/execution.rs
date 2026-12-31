//! Start tools in bounded batches and settle their results on completion, cancellation or loss.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};

use futures::stream::{FuturesUnordered, StreamExt};
use stonetread_core::{
    AllowedBy, PostQuestion, Question, QuestionId, QuestionQuery, QuestionStatus, RunEvent,
    ToolCallQuery, ToolCallStarted, ToolCallStatus, ToolCallUpdate, ToolContext, ToolHost,
    ToolOutput, ToolsetCall, ToolsetCallError, check_tool_files,
};
use tracing::Instrument;

use super::{
    Batch, Exec, ask_for_call, choices_of, is_child, result_message, tool_context, unknown_rules,
    update,
};
use crate::assemble::CallKind;
use crate::questions;
use crate::run_loop::{Exit, Live, read};
use crate::sentences::{
    RESULT_UNKNOWN, RESULT_UNKNOWN_AFTER_RETRY, RESULT_UNKNOWN_GRANT_GONE, TOOL_CRASHED, asked,
    no_such_tool, tool_error, tool_said, tool_stopped, toolset_error,
};
use crate::skills;
use crate::tool_host::Host;

/// Earlier ordered tools may have changed a resource since this batch was
/// approved. Both a remembered grant and a person's approval or retry must
/// still match the original terms at the point of execution.
async fn recheck_resources(live: &Live, execs: Vec<Exec>) -> Result<Vec<Exec>, Exit> {
    use crate::recheck::{Recheck, recheck_gate};
    if !execs.iter().any(|exec| exec.resource_approval) {
        return Ok(execs);
    }
    let mut ready = Vec::new();
    let mut refused = Batch::default();
    for mut exec in execs {
        if exec.resource_approval {
            exec.preparation = stonetread_core::ToolPreparation::default();
            if !matches!(recheck_gate(live, &mut exec).await?, Recheck::Asks)
                || !exec.resource_approval
            {
                refused.resource_changed(live, &exec);
                continue;
            }
        }
        ready.push(exec);
    }
    refused.write(live).await?;
    Ok(ready)
}

impl Batch {
    fn resource_changed(&mut self, live: &Live, exec: &Exec) {
        use ToolCallStatus::{Approved, Denied, Pending, Unknown};
        let from = if exec.allowed_by == AllowedBy::Grant {
            Pending
        } else {
            Approved
        };
        let (to, message) = if exec.retry {
            (Unknown, tool_said(RESULT_UNKNOWN, exec.said.as_deref()))
        } else {
            (Denied, crate::sentences::PERMISSION_NOT_CHECKED.to_owned())
        };
        self.result(live, &exec.key, (from, to), message, None, None);
    }
}

/// One `start_tool_calls` for these calls, read by what was asked. Returns the calls to run.
async fn start_all(live: &mut Live, execs: Vec<Exec>) -> Result<Vec<Exec>, Exit> {
    let execs = recheck_resources(live, execs).await?;
    if execs.is_empty() {
        return Ok(Vec::new());
    }
    crate::team::guard(live).await?;
    crate::subagents::guard(live).await?;
    // No call is moved to `running` by a run that is stopped or near the end of its lease.
    crate::run_loop::may_start(live)?;
    let answers = live
        .owned
        .port
        .start_tool_calls(execs.iter().map(Exec::start).collect())
        .await?;
    // Cancellation won under the store's parent and child locks after the
    // guard. A mixed batch must still settle every call that did start.
    if (is_child(live) || live.invocation().is_some())
        && !answers.is_empty()
        && answers.iter().all(|result| {
            matches!(
                result,
                ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled)
            )
        })
    {
        return Err(Exit::Cancelled);
    }
    let timeout = live.question_timeout();
    let mut run = Vec::new();
    let mut batch = Batch::default();
    for (exec, answer) in execs.into_iter().zip(answers) {
        match answer {
            ToolCallStarted::Started => run.push(exec),
            ToolCallStarted::GrantGone | ToolCallStarted::WrongStatus(ToolCallStatus::Pending)
                if exec.allowed_by == AllowedBy::Grant && !exec.retry =>
            {
                // Match the resource check above even if revocation won
                // only at the store fence. Never reopen the old resource.
                if exec.resource_approval {
                    batch.resource_changed(live, &exec);
                    continue;
                }
                // The ordinary grant is gone: the call asks after all.
                if let Some((input, ask)) = &exec.ask {
                    let question = questions::gate_question(
                        &exec.shown(),
                        ask,
                        *input,
                        exec.requested_by.as_ref(),
                        timeout,
                    );
                    if let Some(reason) = ask_for_call(live, question) {
                        batch.cannot_ask(live, &exec.key, reason);
                    }
                }
            }
            // Only a retry the engine did not count reaches this: its own reads never start a
            // call that was retried once, and a second engine that raced it is fenced out
            // before the store would say so. The contract allows the answer (S4), so it is
            // handled.
            ToolCallStarted::RetryUsed if exec.retry => {
                let content = tool_said(RESULT_UNKNOWN_AFTER_RETRY, exec.said.as_deref());
                batch.unknown(live, &exec.key, content, None);
            }
            ToolCallStarted::GrantGone if exec.retry => {
                // Started once, not again: the remembered approval is gone.
                let content = tool_said(RESULT_UNKNOWN_GRANT_GONE, exec.said.as_deref());
                batch.unknown(live, &exec.key, content, None);
            }
            ToolCallStarted::WrongStatus(ToolCallStatus::Unknown) if exec.retry => {
                // A read-back cannot tell `RetryUsed` from `GrantGone`: the row can.
                let query =
                    ToolCallQuery::new(&live.owned.record.scope).ids(vec![exec.key.clone()]);
                let row = read(|| live.store().tool_calls(&query)).await?;
                let content = match row.first() {
                    // As `RetryUsed` above: only a retry the engine did not count.
                    Some(call) if call.retries >= 1 => RESULT_UNKNOWN_AFTER_RETRY,
                    _ if exec.allowed_by == AllowedBy::Grant => RESULT_UNKNOWN_GRANT_GONE,
                    _ => RESULT_UNKNOWN,
                };
                batch.unknown(
                    live,
                    &exec.key,
                    tool_said(content, exec.said.as_deref()),
                    None,
                );
            }
            // Someone else moved the call: a stop, another run.
            _ => {}
        }
    }
    batch.write(live).await?;
    Ok(run)
}

/// Starts batches within the configured parallelism and collects their results, applying the unknown rules to
/// those that end without one (and running again what they start).
pub(super) async fn run_calls(live: &mut Live, execs: Vec<Exec>) -> Result<(), Exit> {
    let mut waiting = std::collections::VecDeque::from(execs);
    let limit = live
        .owned
        .settings
        .limits
        .max_parallel_tools
        .unwrap_or(usize::MAX);
    while !waiting.is_empty() {
        // Ordered tools read activity state left by earlier calls. Do not start the next
        // one until both the preceding result and its snapshot have committed.
        let count = waiting
            .iter()
            .take(limit)
            .position(|exec| matches!(&exec.kind,CallKind::Server(t) if t.is_ordered()))
            .map_or_else(|| limit.min(waiting.len()), |n| n.max(1));
        let batch = waiting.drain(..count).collect();
        let started = start_all(live, batch).await?;
        let (commands, started): (Vec<_>, Vec<_>) = started
            .into_iter()
            .partition(|exec| matches!(exec.kind, CallKind::Team(_)));
        let mut completed = Batch::default();
        for exec in commands {
            let result = Box::pin(traced(
                &exec,
                crate::team::execute(live, &exec),
                result_state,
            ))
            .await;
            match result {
                Ok(result) => {
                    completed.ran(live, &exec, ToolCallStatus::Succeeded, result.into(), None);
                }
                Err(error) if error.code() == stonetread_core::ErrorCode::StoreFailed => {
                    return Err(Exit::Lost);
                }
                Err(error) => completed.ran(
                    live,
                    &exec,
                    ToolCallStatus::Failed,
                    error.message().into(),
                    Some(crate::limits::error_text(error.message())),
                ),
            }
        }
        completed.write(live).await?;
        let (asks, others): (Vec<Exec>, Vec<Exec>) = started
            .into_iter()
            .partition(|exec| matches!(exec.kind, CallKind::AskUser { .. }));
        waiting.extend(run_batch(live, others, &asks).await?);
    }
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    Ok(())
}

/// `ask_user` without waiting: the question, its card and the call's "asked" result in one
/// write.
async fn post_ask_user(live: &Live, exec: &Exec) -> Result<(), Exit> {
    if live.owned.signals.is_cancelled() {
        // After a stop no question is asked.
        let mut batch = Batch::default();
        let content = tool_error(crate::sentences::STOPPED_NO_QUESTION);
        batch.result(
            live,
            &exec.key,
            (ToolCallStatus::Running, ToolCallStatus::Failed),
            content.clone(),
            Some(content),
            None,
        );
        return batch.write(live).await;
    }
    let id = QuestionId::posted(&exec.key, 1);
    let query = QuestionQuery::new(&live.owned.record.scope).ids(vec![id.clone()]);
    if !read(|| live.store().questions(&query)).await?.is_empty() {
        // Run again: the question stands as it is; only the call's result is written.
        let mut batch = Batch::default();
        batch.result(
            live,
            &exec.key,
            (ToolCallStatus::Running, ToolCallStatus::Succeeded),
            asked(&id),
            None,
            None,
        );
        return batch.write(live).await;
    }
    let question = Question::new(exec.args["question"].as_str().unwrap_or_default())
        .choices(choices_of(&exec.args));
    let mut new = questions::posted(
        &exec.key,
        1,
        &question,
        exec.requested_by.as_ref(),
        live.question_timeout(),
    );
    new.body
        .agent_instance
        .clone_from(&live.owned.record.request.agent_instance);
    let card = questions::card(&new.question_id, &live.author);
    let card_event = RunEvent::QuestionCard {
        question: Box::new(questions::as_pending(
            &new,
            live.key(),
            &live.owned.record.scope,
            &live.owned.record.run_id,
        )),
        status: QuestionStatus::Pending,
    };
    let (message, result_event) = result_message(live, &exec.key, asked(&new.question_id));
    let mut result = update(
        &exec.key,
        ToolCallStatus::Running,
        ToolCallStatus::Succeeded,
    );
    result.result = Some(message);
    live.owned
        .port
        .post_question(
            PostQuestion {
                question: new,
                card,
                result: Some(result),
                events: Vec::new(),
            },
            vec![card_event, result_event],
        )
        .await?;
    Ok(())
}

async fn commit_activity(live: &Live, exec: &Exec, mut output: ToolOutput) -> Result<(), Exit> {
    let mut batch = Batch::default();
    let Some((message, kind, content)) = output.activity.take() else {
        unreachable!("activity result")
    };
    if output.content.len() > live.snapshot.context_policy.tool_result_limit
        || message.validate().is_err()
        || stonetread_core::limits::check_json(
            "activity",
            &serde_json::Value::Object(content.clone()),
        )
        .is_err()
    {
        let error = "The activity or result exceeds the configured limits".to_owned();
        batch.ran(
            live,
            exec,
            ToolCallStatus::Failed,
            tool_error(&error).into(),
            Some(error),
        );
        return batch.write(live).await;
    }
    batch.ran(live, exec, ToolCallStatus::Succeeded, output, None);
    batch.events.push(RunEvent::Activity {
        message: message.clone(),
        kind: kind.clone(),
        content: content.clone(),
    });
    batch.write(live).await?;
    live.shared().activities.insert(
        message,
        crate::run_loop::ActivitySoFar {
            kind,
            content: Some(content),
            pending_patches: Vec::new(),
            made_here: true,
        },
    );
    Ok(())
}

/// What a tool's task came back with.
enum Ran {
    Succeeded(ToolOutput),
    Failed(String),
    /// The tool said it stopped, with what it said.
    Stopped(String),
    /// Its result is unknown, with what the tool said when it could not tell (D31).
    Unknown(Option<String>),
}

async fn checked_output(cx: &ToolContext, output: ToolOutput) -> Ran {
    if !output.attachments.is_empty() || !output.model_files.is_empty() {
        // The operation already ran. A timeout while checking its files must
        // not cause a second dispatch. Never expose a storage diagnostic.
        cx.forbid_unknown_retry();
        if check_tool_files(cx, &output.attachments, &output.model_files)
            .await
            .is_err()
        {
            return Ran::Failed(tool_error(
                "The tool ran but its files could not be verified.",
            ));
        }
    }
    Ran::Succeeded(output)
}

fn result_state<T, E>(result: &Result<T, E>) -> &'static str {
    if result.is_ok() {
        "succeeded"
    } else {
        "failed"
    }
}

/// Capture the parent before spawning parallel work. Approval and client
/// requests never reach this point. A retry shares the generated call ID.
fn traced<T, F: Future<Output = T>>(
    exec: &Exec,
    call: F,
    state: fn(&T) -> &'static str,
) -> impl Future<Output = T> + use<T, F> {
    let span = tracing::info_span!(
        "stonetread.tool.execute",
        gen_ai.operation.name = "execute_tool",
        gen_ai.tool.name = crate::gen_ai::identifier(&exec.name),
        gen_ai.tool.call.id = %exec.key,
        retry = i64::from(exec.retries),
        stonetread.outcome = tracing::field::Empty,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );
    let trace = ToolTrace {
        span: span.clone(),
        state: "aborted",
    };
    async move {
        let mut trace = trace;
        let result = call.await;
        trace.state = state(&result);
        result
    }
    .instrument(span)
}

struct ToolTrace {
    span: tracing::Span,
    state: &'static str,
}

impl Drop for ToolTrace {
    fn drop(&mut self) {
        let state = if std::thread::panicking() {
            "panic"
        } else {
            self.state
        };
        crate::gen_ai::outcome(
            &self.span,
            state,
            matches!(state, "panic" | "failed" | "unknown"),
        );
    }
}

fn spawn_call(
    live: &Live,
    exec: Option<&Exec>,
    call: impl std::future::Future<Output = Ran> + Send + 'static,
) -> tokio::task::JoinHandle<Ran> {
    let timeout = live.owned.settings.limits.tool_timeout;
    let task = crate::run_loop::RUN_DATA.scope(live.parts.data.clone(), async move {
        if let Some(timeout) = timeout {
            tokio::time::timeout(timeout, call)
                .await
                .unwrap_or_else(|_| {
                    Ran::Unknown(Some("the tool exceeded its execution timeout".into()))
                })
        } else {
            call.await
        }
    });
    let Some(exec) = exec else {
        return tokio::spawn(task);
    };
    tokio::spawn(traced(exec, task, |result| match result {
        Ran::Succeeded(_) => "succeeded",
        Ran::Failed(_) => "failed",
        Ran::Unknown(_) => "unknown",
        Ran::Stopped(_) => "cancelled",
    }))
}

fn running_context(
    live: &Live,
    exec: &Exec,
) -> (stonetread_core::ToolContext, Arc<crate::tool_host::Binding>) {
    // Only the tool body owns this binding. A saved context cannot inspect
    // the call after return, panic or timeout, even before the result write.
    let binding = Arc::new(crate::tool_host::Binding {
        attempt: live.owned.record.attempt,
        id: exec.key.clone(),
        name: exec.name.clone(),
        arguments: exec.arguments.clone(),
        runs_on: exec.runs_on,
        retries: exec.retries,
        account: exec.account.clone(),
        owner: exec.owner.clone(),
        target: exec.target.clone(),
    });
    let host: Arc<dyn ToolHost> = Arc::new(Host {
        binding: Arc::downgrade(&binding),
        allowed_by: exec.allowed_by,
        grant: exec.grant_binding.clone(),
        port: live.owned.port.clone(),
        shared: live.shared.clone(),
        author: live.author.clone(),
        agent: live.key().clone(),
        agent_instance: live.owned.record.request.agent_instance.clone(),
        run: live.owned.record.run_id.clone(),
        // The requester of the call's run, which a carried call's tool also sees.
        requested_by: exec.requested_by.clone(),
        question_timeout: live.question_timeout(),
        posted: AtomicU32::new(0),
        signals: live.owned.signals.clone(),
        store: live.owned.store.clone(),
        thread: live.owned.record.scope.clone(),
        told_reserved: AtomicBool::new(false),
        child: is_child(live) || live.invocation().is_some(),
    });
    let cx = tool_context(live, exec, exec.approved_by.clone(), Some(host));
    (cx, binding)
}

fn spawn(live: &Live, exec: &Exec) -> tokio::task::JoinHandle<Ran> {
    let (cx, binding) = running_context(live, exec);
    let args = exec.args.clone();
    match &exec.kind {
        CallKind::Server(tool) => {
            let tool = tool.clone();
            spawn_call(live, Some(exec), async move {
                let result = tool.call_for_attempt(cx.clone(), args).await;
                drop(binding);
                match result {
                    Ok(output) => checked_output(&cx, output).await,
                    Err(error) if error.is_stopped() => Ran::Stopped(error.message().to_owned()),
                    // The tool cannot tell whether it took effect: `unknown` without a result,
                    // and the unknown rules at once, as for a toolset's.
                    Err(error) if error.is_unknown() => {
                        tracing::warn!(message = %error.message(), "a tool's result is unknown");
                        Ran::Unknown(Some(error.message().to_owned()))
                    }
                    Err(error) => Ran::Failed(tool_error(error.message())),
                }
            })
        }
        CallKind::Toolset { toolset, tool, .. } => {
            let toolset = toolset.clone();
            let call = ToolsetCall {
                tool: tool.name().to_owned(),
                arguments: args,
            };
            spawn_call(live, Some(exec), async move {
                // The start write can wait behind another transaction. Check a
                // user-provided Toolset again before handing it any arguments.
                if binding.account.as_deref() != toolset.account()
                    || binding.owner.as_ref() != toolset.account_owner()
                    || binding.target.as_ref() != toolset.target()
                {
                    return Ran::Failed(toolset_error(
                        stonetread_core::ErrorCode::ToolsetAccountChanged,
                        "the connection or destination changed before dispatch",
                    ));
                }
                let result = toolset.call(call, &cx).await;
                drop(binding);
                match result {
                    Ok(output) if output.is_error => Ran::Failed(output.content),
                    Ok(output) => {
                        let mut result = ToolOutput::new(output.content);
                        result.attachments = output.attachments;
                        result.model_files = output.model_files;
                        checked_output(&cx, result).await
                    }
                    Err(ToolsetCallError::Unknown(message)) => {
                        tracing::warn!(%message, "a toolset call has no answer; its result is unknown");
                        Ran::Unknown(None)
                    }
                    Err(error) => Ran::Failed(toolset_error(
                        error
                            .code()
                            .unwrap_or(stonetread_core::ErrorCode::ToolsetUnavailable),
                        error.message(),
                    )),
                }
            })
        }
        CallKind::ReadSkill | CallKind::ReadSkillFile => {
            let read = skills::read(live, exec);
            spawn_call(live, Some(exec), async move {
                match read.await {
                    Ok(content) => Ran::Succeeded(content.into()),
                    Err(error) => Ran::Failed(error),
                }
            })
        }
        CallKind::Client
        | CallKind::AskUser { .. }
        | CallKind::Delegate
        | CallKind::Team(_)
        | CallKind::BlockedToolset { .. }
        | CallKind::Missing => {
            let content = no_such_tool(&exec.name);
            spawn_call(live, None, async move { Ran::Failed(content) })
        }
    }
}

/// Runs calls side by side, each in its own task, writing each result as it comes. Returns the calls to start again under the same parallelism limit.
// One select over the tasks, the stop's grace and the loss; then the outcome table.
#[allow(clippy::too_many_lines)]
async fn run_batch(live: &mut Live, execs: Vec<Exec>, asks: &[Exec]) -> Result<Vec<Exec>, Exit> {
    let signals = live.owned.signals.clone();
    let mut running = FuturesUnordered::new();
    let mut aborts = Tasks(HashMap::new());
    for (index, exec) in execs.iter().enumerate() {
        let handle = spawn(live, exec);
        aborts.0.insert(index, handle.abort_handle());
        running.push(async move { (index, handle.await) });
    }
    for exec in asks {
        traced(exec, post_ask_user(live, exec), result_state).await?;
    }
    if execs.is_empty() {
        return Ok(Vec::new());
    }
    let mut again = Vec::new();
    let mut grace_until: Option<tokio::time::Instant> = None;
    loop {
        let next = tokio::select! {
            biased;
            () = signals.lost() => {
                // The tools' token fired with the loss: they get the grace to see it, then what
                // still runs is dropped with the batch. Nothing of theirs is written.
                let _ = tokio::time::timeout(live.parts.cancel_grace, async {
                    while running.next().await.is_some() {}
                })
                .await;
                return Err(Exit::Lost);
            }
            () = signals.cancelled(), if grace_until.is_none() => {
                // A stop: the tools see `cx.cancelled()` and get the grace.
                grace_until = Some(tokio::time::Instant::now() + live.parts.cancel_grace);
                continue;
            }
            () = tokio::time::sleep_until(grace_until.unwrap_or_else(tokio::time::Instant::now)), if grace_until.is_some() => {
                // Still running after the grace: dropped; the finish makes them unknown.
                for index in aborts.0.keys() {
                    live.pending.unfinished_calls.push(execs[*index].key.clone());
                }
                return Err(Exit::Cancelled);
            }
            next = running.next() => next,
        };
        let Some((index, joined)) = next else { break };
        aborts.0.remove(&index);
        let exec = &execs[index];
        let ran = match joined {
            Ok(ran) => ran,
            Err(error) if error.is_panic() => {
                // The effect is unknown, and the model is told so; no retry question.
                tracing::warn!(
                    thread = %live.owned.record.scope,
                    run = %live.owned.record.run_id,
                    tool = %exec.name,
                    call = %exec.key,
                    "a tool panicked after dispatch"
                );
                if live.invocation().is_some() {
                    Ran::Unknown(None)
                } else {
                    Ran::Failed(TOOL_CRASHED.to_owned())
                }
            }
            Err(_) => continue,
        };
        let written = match ran {
            Ran::Succeeded(output) if output.activity.is_some() => {
                commit_activity(live, exec, output).await
            }
            Ran::Succeeded(output) => {
                let mut batch = Batch::default();
                batch.ran(live, exec, ToolCallStatus::Succeeded, output, None);
                let written = batch.write(live).await;
                if written.is_ok()
                    && matches!(exec.kind, CallKind::ReadSkill)
                    && let Some(name) = exec.args["name"].as_str()
                {
                    live.table.read_succeeded(name);
                }
                written
            }
            Ran::Failed(content) => {
                let mut batch = Batch::default();
                batch.ran(
                    live,
                    exec,
                    ToolCallStatus::Failed,
                    content.clone().into(),
                    Some(content),
                );
                batch.write(live).await
            }
            Ran::Stopped(message) => {
                let mut batch = Batch::default();
                if message.is_empty() {
                    // No result: the model reads the stand-in (6.3).
                    batch.change(update(
                        &exec.key,
                        ToolCallStatus::Running,
                        ToolCallStatus::Cancelled,
                    ));
                } else {
                    // What the tool said reaches the model. It ran and
                    // came back, so its result says who let it through (the review of
                    // 2026-11-17, item 2).
                    batch.ran(
                        live,
                        exec,
                        ToolCallStatus::Cancelled,
                        tool_stopped(&message).into(),
                        Some(message),
                    );
                }
                batch.write(live).await
            }
            Ran::Unknown(said) if exec.preparation.forbids_unknown_retry() => {
                // Persist the final unknown and its result together. A new
                // worker must never see a retryable unknown between writes.
                let mut batch = Batch::default();
                batch.result(
                    live,
                    &exec.key,
                    (ToolCallStatus::Running, ToolCallStatus::Unknown),
                    tool_said(RESULT_UNKNOWN, said.as_deref()),
                    said,
                    None,
                );
                batch.write(live).await
            }
            Ran::Unknown(said) => {
                let mut batch = Batch::default();
                // What the tool said is the call's `error` (D31).
                batch.change(ToolCallUpdate {
                    error: said.clone(),
                    ..update(&exec.key, ToolCallStatus::Running, ToolCallStatus::Unknown)
                });
                match batch.write(live).await {
                    Ok(()) if !signals.is_cancelled() => {
                        let this_run = live.owned.record.clone();
                        let exec = Exec {
                            said,
                            ..exec.clone()
                        };
                        match unknown_rules(live, &exec, Some(&this_run)).await {
                            Ok(next) => {
                                again.extend(next);
                                Ok(())
                            }
                            Err(exit) => Err(exit),
                        }
                    }
                    other => other,
                }
            }
        };
        if let Err(exit) = written {
            if matches!(exit, Exit::Cancelled) && signals.is_cancelled() {
                // Continue settling siblings: completions within the normal cancellation
                // grace are written, and those still running are closed by the run finish.
                continue;
            }
            if matches!(exit, Exit::Lost) {
                let _ = tokio::time::timeout(live.parts.cancel_grace, async {
                    while running.next().await.is_some() {}
                })
                .await;
            }
            return Err(exit);
        }
    }
    Ok(again)
}

/// The tool tasks of one batch: aborted when the batch ends, however it ends (the body returns,
/// is aborted at the shutdown deadline, is lost, or panics).
struct Tasks(HashMap<usize, tokio::task::AbortHandle>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for abort in self.0.values() {
            abort.abort();
        }
    }
}
