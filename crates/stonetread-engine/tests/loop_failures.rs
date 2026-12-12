//! Group 4.15: model failures, tools, stop, shutdown, assembly.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    AllowedBy, Answer, ErrorCode, JsonObject, MessageId, ModelError, ModelParams, ModelProvider,
    ModelRequest, ModelSpec, ModelStream, NewGrant, Outcome, OutputSpeed, PermissionDecision,
    ResolveError, RunStatus, ToolCallStatus, ToolEvent, ToolSpec, tools::ask_user,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::agents::TestSource;
use support::tools::{counting, failing, held, panicking, push, stateful, stubborn};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

async fn ran(h: &Harness, request: stonetread_core::RunRequest) -> stonetread_core::RunResult {
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn one_agent(model: &ScriptedProvider, agent: stonetread_core::Agent) -> Parts {
    Parts::new(model).agent(agent)
}

fn first_result(model: &ScriptedProvider, index: usize) -> String {
    results(&model.requests()[index]).remove(0).1
}

#[tokio::test]
async fn a_model_error_fails_the_run_and_keeps_what_went_out() {
    let model = ScriptedProvider::new().then(
        Reply::text("부분 답")
            .in_pieces(1)
            .fails_after(2, model_down()),
    );
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let result = ran(&h, ask(&t, "a")).await;
    assert_eq!(failure(&result).code(), ErrorCode::ModelFailed);
    let stored = h.messages(&t).await.pop().unwrap();
    assert!(stored.message.incomplete);
    assert_eq!(stored.message.content, "부분");
    let ends = payloads(&h.events(&t).await, "TEXT_FINISHED");
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["incomplete"], true);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stream_that_ends_without_finishing_fails_the_run() {
    let model = ScriptedProvider::new().then(Reply::text("끝나지 않은").ends_early(1));
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    assert_eq!(
        failure(&ran(&h, ask(&t, "a")).await).code(),
        ErrorCode::ModelFailed
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_empty_script_is_model_failed() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::ModelFailed);
    assert_eq!(
        error.message(),
        "the scripted model `scripted` was asked for reply 1, but its script has 0"
    );
    assert_eq!(model.overdrawn(), 1);
    h.overdrawn_ok();
}

#[tokio::test]
async fn invalid_json_arguments_are_told_to_the_model() {
    let gated = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = gated.clone();
    let (search, ran_it) = counting("search");
    let model = ScriptedProvider::new()
        .then(Reply::call_raw("search", "{oops"))
        .then_text("다시 해 볼게요");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(search).build().unwrap()).gate(move |_call, _cx| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(PermissionDecision::Open)
        }),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let call = calls_named(&h, &t, "search").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert!(first_result(&model, 1).starts_with("The arguments are not valid JSON ("));
    assert_eq!(gated.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(ran_it.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_that_is_not_attached_is_told_to_the_model() {
    let model = ScriptedProvider::new()
        .then(Reply::call("nope", json!({})).allow_unoffered())
        .then_text("없네요");
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    assert_eq!(first_result(&model, 1), "There is no tool named `nope`.");
    assert_eq!(
        calls_named(&h, &t, "nope").await[0].status,
        ToolCallStatus::Failed
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_error_is_its_result_and_the_run_goes_on() {
    let model = ScriptedProvider::new()
        .then_call("fetch", json!({}))
        .then_text("실패했네요");
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a")
                .tool(failing("fetch", "서버가 없다"))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    assert_eq!(ran(&h, ask(&t, "a")).await.outcome, Outcome::Succeeded);
    assert_eq!(first_result(&model, 1), "Error: 서버가 없다");
    assert_eq!(
        calls_named(&h, &t, "fetch").await[0].status,
        ToolCallStatus::Failed
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_that_panics_before_returning_a_future_is_a_failed_call() {
    let model = ScriptedProvider::new()
        .then_call("boom", json!({}))
        .then_text("터졌네요");
    let tool = stonetread_core::Tool::builder("boom").function(
        |_, _| -> std::future::Ready<stonetread_core::ToolResult<String>> {
            panic!("failed to construct the tool future")
        },
    );
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    assert_eq!(ran(&h, ask(&t, "a")).await.outcome, Outcome::Succeeded);
    assert_eq!(
        first_result(&model, 1),
        "Error: the tool failed unexpectedly, and it is not known whether it had any effect."
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(deleting_a_thread_with_a_run_in_it_says_the_thread_was_deleted);
/// D30: a thread deleted while a run is in it. The process that deletes it says, at INFO, that
/// the run's thread was deleted, and logs no lost lease for the run.
async fn deleting_a_thread_with_a_run_in_it_says_the_thread_was_deleted(backend: Backend) {
    let (log, _guard) = capture();
    let hold = support::Hold::new();
    let (tool, _) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let parts = one_agent(&model, agent("a").tool(tool).build().unwrap());
    let Some(h) = Harness::agents_on(backend, 1, parts).await else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.delete_thread(&t).await.unwrap();
    hold.release();
    let about_the_run = |text: String| -> Vec<String> {
        text.lines()
            .filter(|line| line.contains(run.run_id.as_str()))
            .filter(|line| line.contains("run lease lost") || line.contains("thread was deleted"))
            .map(str::to_owned)
            .collect()
    };
    wait_until("the run's end is logged", || {
        let found = !about_the_run(logged(&log)).is_empty();
        async move { found }
    })
    .await;
    let lines = about_the_run(logged(&log));
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [
        "INFO",
        "the run's thread was deleted; stopping its body",
        "thread=t",
        "attempt=1",
    ] {
        assert!(lines[0].contains(part), "{part}: {}", lines[0]);
    }
}

/// One WARN line naming the thread, the run, the tool and the call; the
/// call `failed` with `TOOL_CRASHED`; no retry question; the run goes on.
#[tokio::test]
async fn a_panicking_tool_logs_a_warning() {
    let (log, _guard) = capture();
    let model = ScriptedProvider::new()
        .then_call("boom", json!({}))
        .then_text("터졌네요");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(panicking("boom")).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = ran(&h, ask(&t, "a")).await;
    assert_eq!(result.outcome, Outcome::Succeeded, "the run goes on");
    let call = calls_named(&h, &t, "boom").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert_empty(&h.questions(&t).await);
    let text = logged(&log);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("a tool panicked"))
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    for part in [
        "WARN",
        "thread=t",
        call.run_id.as_str(),
        "tool=boom",
        call.tool_call_id.as_str(),
    ] {
        assert!(lines[0].contains(part), "{part:?} in {}", lines[0]);
    }
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_tools_of_one_step_run_side_by_side() {
    let (one, two) = (support::Hold::new(), support::Hold::new());
    let (first, _) = held("one", &one);
    let (second, _) = held("two", &two);
    let model = ScriptedProvider::new()
        .then(Reply::call("one", json!({})).and_call("two", json!({})))
        .then_text("done");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(first).tool(second).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    one.entered().await;
    two.entered().await;
    one.release();
    two.release();
    run.wait().await.unwrap();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn results_are_read_in_call_order_whatever_order_they_came_in() {
    let (one, two) = (support::Hold::new(), support::Hold::new());
    let (first, _) = held("one", &one);
    let (second, _) = held("two", &two);
    let model = ScriptedProvider::new()
        .then(Reply::call("one", json!({})).and_call("two", json!({})))
        .then_text("done");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(first).tool(second).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    one.entered().await;
    two.release();
    support::wait_until("the second result", || {
        let h = &h;
        let t = t.clone();
        async move { calls_named(h, &t, "two").await[0].status == ToolCallStatus::Succeeded }
    })
    .await;
    one.release();
    run.wait().await.unwrap();
    let order: Vec<String> = results(&model.requests()[1])
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let one_id = calls_named(&h, &t, "one").await[0].tool_call_id.to_string();
    let two_id = calls_named(&h, &t, "two").await[0].tool_call_id.to_string();
    assert_eq!(order, [one_id, two_id]);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stop_during_the_model_response_stores_the_message_cut_short() {
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(
        Reply::text("받은 데까지")
            .in_pieces(3)
            .pause_after(1, pause.clone()),
    );
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    let stored = h.messages(&t).await.pop().unwrap();
    assert!(stored.message.incomplete);
    assert_eq!(stored.message.content, "받은 ");
    assert_empty(&stored.message.tool_calls);
    assert_eq!(
        payloads(&h.events(&t).await, "TEXT_FINISHED")[0]["incomplete"],
        true
    );
    pause.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stop_during_reasoning_closes_it_as_incomplete() {
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(
        Reply::text("답")
            .reasoning("생각하는 중")
            .in_pieces(2)
            .pause_after(1, pause.clone()),
    );
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    run.wait().await.unwrap();
    let messages = h.messages(&t).await;
    let reasoning = messages
        .iter()
        .find(|stored| stored.message.role == stonetread_core::Role::Reasoning)
        .unwrap();
    assert!(reasoning.message.incomplete);
    assert!(
        !messages
            .iter()
            .any(|stored| stored.message.role == stonetread_core::Role::Assistant)
    );
    assert_eq!(
        payloads(&h.events(&t).await, "REASONING_FINISHED")[0]["incomplete"],
        true
    );
    pause.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_message_that_ends_normally_is_closed_complete() {
    let (tool, _) = counting("count");
    let model = ScriptedProvider::new()
        .then_text("done")
        .then(Reply::call("count", json!({})).reasoning("세어 보자"))
        .then_text("끝");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    ran(&h, ask(&t, "a")).await;
    let events = h.events(&t).await;
    for kind in ["TEXT_FINISHED", "REASONING_FINISHED"] {
        let ends = payloads(&events, kind);
        assert_ne!(ends.len(), 0);
        assert!(ends.iter().all(|end| end["incomplete"] == false), "{kind}");
    }
    assert!(
        h.messages(&t)
            .await
            .iter()
            .all(|stored| !stored.message.incomplete)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_that_says_it_stopped_is_cancelled() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new().then_call("work", json!({}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_that_does_not_stop_is_unknown() {
    let hold = support::Hold::new();
    let (tool, _) = stubborn("work", &hold);
    let model = ScriptedProvider::new().then_call("work", json!({}));
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(tool).build().unwrap()).grace(Duration::from_millis(20)),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Unknown
    );
    hold.release();
    assert_eq!(model.remaining(), 0);
}

/// Enters `hold`; on a stop it takes `after` to say it stopped.
fn slow_to_stop(name: &str, hold: &support::Hold, after: Duration) -> stonetread_core::Tool {
    let hold = hold.clone();
    stonetread_core::Tool::builder(name)
        .description(format!("The {name} tool."))
        .input_schema(support::tools::schema(&[]))
        .function(move |cx, _args| {
            let hold = hold.clone();
            async move {
                tokio::select! {
                    () = hold.wait() => Ok("done".to_owned()),
                    () = cx.cancelled() => {
                        tokio::time::sleep(after).await;
                        Err(stonetread_core::ToolError::stopped("stopped"))
                    }
                }
            }
        })
}

/// One tool stops 1.4 s after the stop, another never does; the grace
/// is one deadline for both, 2 s after the stop, not 2 s more after the first returned.
#[tokio::test]
async fn one_grace_for_all_the_tools_of_a_stopped_run() {
    let (slow, never) = (support::Hold::new(), support::Hold::new());
    let (work, _) = stubborn("work", &never);
    let model =
        ScriptedProvider::new().then(Reply::call("slow", json!({})).and_call("work", json!({})));
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a")
                .tool(slow_to_stop("slow", &slow, Duration::from_millis(1_400)))
                .tool(work)
                .build()
                .unwrap(),
        )
        .grace(Duration::from_secs(2)),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    slow.entered().await;
    never.entered().await;
    let stopped = std::time::Instant::now();
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    let after = stopped.elapsed();
    assert!(
        after >= Duration::from_millis(1_900) && after < Duration::from_millis(3_000),
        "the run ended {after:?} after the stop"
    );
    assert_eq!(
        calls_named(&h, &t, "slow").await[0].status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Unknown
    );
    never.release();
    assert_eq!(model.remaining(), 0);
}

/// A leaving process finishes a run whose last step just ended. The
/// shutdown starts while the model's last answer (no tool calls) comes, and, separately, while
/// the tools of a step that ends on an approval run.
#[tokio::test]
async fn a_shutdown_after_the_last_step_finishes_the_run() {
    async fn shut_down_meanwhile(h: &Harness, go_on: impl FnOnce()) {
        let engine = h.a().engine.clone();
        let shutting = tokio::spawn(async move { engine.shutdown().await });
        // The shutdown closes the queue and tells the runs to release; give its task the turn.
        tokio::time::sleep(Duration::from_millis(50)).await;
        go_on();
        shutting.await.unwrap();
    }
    async fn not_taken_over(h: &Harness, run: &stonetread_core::RunRef, status: RunStatus) {
        let record = h.run(run).await;
        assert_eq!((record.status, record.attempt), (status, 1));
        assert_empty(&h.a().store.releases());
        h.advance(PAST_THE_LEASE);
        h.b().tick_sweep().await;
        assert_eq!(h.run(run).await.attempt, 1, "not taken over");
    }

    let pause = Pause::new();
    let model =
        ScriptedProvider::new().then(Reply::text("끝났습니다").pause_after(0, pause.clone()));
    let h = Harness::agents(2, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    shut_down_meanwhile(&h, || pause.release()).await;
    not_taken_over(&h, &run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(model.remaining(), 0);

    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let (money, moved) = support::tools::transfer();
    let model = ScriptedProvider::new().then(
        Reply::call("work", json!({}))
            .and_call("transfer", json!({"to": "kim", "amount": 500_000})),
    );
    let h = Harness::agents(
        2,
        one_agent(&model, agent("a").tool(work).tool(money).build().unwrap()),
    )
    .await;
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    hold.entered().await;
    shut_down_meanwhile(&h, || hold.release()).await;
    not_taken_over(&h, &run.run_ref(), RunStatus::Interrupted).await;
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(moved.get(), 0);
    assert_eq!(h.questions(&t).await.len(), 1, "the approval is asked");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_lost_reply_on_a_start_is_read_like_a_first_answer() {
    // A gate start whose reply is lost: the tool runs once.
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    h.a()
        .store
        .fault_next("start_tool_calls", Fault::AfterCommit);
    ran(&h, ask(&t, "a")).await;
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);

    // A grant start whose grant is revoked just before the write, with its reply lost: it asks.
    let (tool, pushes) = push();
    let model =
        ScriptedProvider::new().then_call("push", json!({"repo": "acme/site", "branch": "f"}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let minsu = person("minsu");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "github.push:acme/site")
                .requested_by(minsu.clone())
                .every_thread()
                .granted_by(minsu.clone()),
        )
        .await
        .unwrap();
    let hold = support::Hold::new();
    h.a()
        .store
        .fault_next("start_tool_calls", Fault::HoldThenLose(hold.clone()));
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu.clone()))
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.revoke_grant(grant.id, &minsu).await.unwrap();
    hold.release();
    let result = run.wait().await.unwrap();
    assert_eq!(interrupts(&result).len(), 1);
    assert_eq!(pushes.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_lost_reply_on_begin_step_and_write_step_changes_nothing() {
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    h.a().store.fault_next("begin_step", Fault::AfterCommit);
    h.a().store.fault_next("write_step", Fault::AfterCommit);
    let result = ran(&h, ask(&t, "a").message(said("minsu", "세어 줘"))).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(count.get(), 1);
    let assistants = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == stonetread_core::Role::Assistant)
        .count();
    assert_eq!(assistants, 2, "one per step");
    assert!(mentions(&model.requests()[0], "세어 줘"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stored_answer_that_does_not_read_back_fails_the_run_with_internal() {
    let (mail, sent) = support::tools::send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(mail).build().unwrap())).await;
    let t = thread("t");
    let minsu = person("minsu");
    let asks = interrupts(&ran(&h, ask(&t, "a").requested_by(minsu.clone())).await);
    h.a().store.corrupt_answers();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu)
        .await
        .unwrap();
    let error = failure(&carrier.wait().await.unwrap());
    assert_eq!(error.code(), ErrorCode::Internal);
    assert!(
        error.message().contains(asks[0].id.as_str()),
        "{}",
        error.message()
    );
    assert_eq!(sent.get(), 0);
    assert_eq!(
        h.run(&carrier.run_ref()).await.attempt,
        1,
        "no takeover loop"
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(shutdown_during_the_model_response_writes_the_step_and_leaves_its_tools);
async fn shutdown_during_the_model_response_writes_the_step_and_leaves_its_tools(backend: Backend) {
    let pause = Pause::new();
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then(Reply::call("count", json!({})).pause_after(1, pause.clone()))
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        one_agent(&model, agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    let shutting = {
        let engine = h.a().engine.clone();
        tokio::spawn(async move { engine.shutdown().await })
    };
    tokio::task::yield_now().await;
    pause.release();
    shutting.await.unwrap();
    let call = calls_named(&h, &t, "count").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Pending);
    assert_eq!(count.get(), 0);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // a has shut down: its handle answers SHUT_DOWN for a run not finished; read the store.
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(count.get(), 1);
    assert_eq!(
        calls_named(&h, &t, "count").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn shutdown_during_tools_writes_their_results_and_asks_no_model() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new().then_call("work", json!({}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let shutting = {
        let engine = h.a().engine.clone();
        tokio::spawn(async move { engine.shutdown().await })
    };
    tokio::task::yield_now().await;
    hold.release();
    shutting.await.unwrap();
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(model.requests().len(), 1);
    assert_eq!(h.run(&run.run_ref()).await.status, RunStatus::Running);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_agent_the_resolver_cannot_find_fails_the_run() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        Parts::new(&model).resolver(TestResolver::with(Vec::new())),
    )
    .await;
    let t = thread("t");
    let result = ran(&h, ask(&t, "instance:aa").message(said("minsu", "안녕"))).await;
    assert_eq!(failure(&result).code(), ErrorCode::AgentNotFound);
    assert_empty(&model.requests());
}

#[tokio::test]
async fn an_agent_with_no_fixed_agent_and_no_resolver_is_not_found() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, one_agent(&model, agent("a").build().unwrap())).await;
    let t = thread("t");
    assert_eq!(
        failure(&ran(&h, ask(&t, "b")).await).code(),
        ErrorCode::AgentNotFound
    );
}

#[tokio::test]
async fn a_resolver_that_fails_otherwise_fails_with_agent_setup_failed() {
    let model = ScriptedProvider::new();
    let resolver = TestResolver::with(vec![agent("a").build().unwrap()]);
    resolver.fail_once(ResolveError::new("db down"));
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver)).await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::AgentSetupFailed);
    assert!(
        error.message().contains("`a`") && error.message().contains("db down"),
        "{}",
        error.message()
    );
    assert_empty(&model.requests());
}

#[tokio::test]
async fn a_failing_context_source_fails_with_agent_setup_failed() {
    let model = ScriptedProvider::new();
    let good = TestSource::default();
    let bad = TestSource {
        fails: Some("x".into()),
        ..TestSource::default()
    };
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a")
                .context_source(good)
                .context_source(bad)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let error = failure(&ran(&h, ask(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::AgentSetupFailed);
    assert!(
        error.message().contains("context source 2") && error.message().contains('x'),
        "{}",
        error.message()
    );
    assert_eq!(h.a().store.count("prepare_run"), 0);
}

#[tokio::test]
async fn a_client_call_that_passed_its_gates_is_allowed_by_gate() {
    let model = ScriptedProvider::new().then(
        Reply::call("open_page", json!({}))
            .and_call("ask_user", json!({"question": "?", "wait": true}))
            .and_call("close_page", json!({})),
    );
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(ask_user()).build().unwrap()).gate(|call, _cx| {
            if call.name == "close_page" {
                Ok(PermissionDecision::deny("닫지 않는다"))
            } else {
                Ok(PermissionDecision::Open)
            }
        }),
    )
    .await;
    let t = thread("t");
    let spec = |name: &str| {
        ToolSpec::builder(name)
            .description(name)
            .parameters(json!({"type": "object"}))
            .build()
    };
    ran(
        &h,
        ask(&t, "a").client_tools([spec("open_page"), spec("close_page")]),
    )
    .await;
    let open = calls_named(&h, &t, "open_page").await.remove(0);
    let asked = calls_named(&h, &t, "ask_user").await.remove(0);
    let closed = calls_named(&h, &t, "close_page").await.remove(0);
    assert_eq!(
        (open.allowed_by, open.status),
        (Some(AllowedBy::Gate), ToolCallStatus::AwaitingClient)
    );
    assert_eq!(
        (asked.allowed_by, asked.status),
        (Some(AllowedBy::Gate), ToolCallStatus::AwaitingApproval)
    );
    assert_eq!(
        (closed.allowed_by, closed.status),
        (None, ToolCallStatus::Denied)
    );
    assert_eq!(model.remaining(), 0);
}

/// A provider that serves no model.
struct Nobody;

impl ModelProvider for Nobody {
    fn name(&self) -> &'static str {
        "nobody"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move { Err(ModelError::UnknownModel(request.model)) })
    }
}

#[tokio::test]
async fn an_unknown_model_fails_the_run() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        Parts::new(&model).provider(Arc::new(Nobody)).agent(
            stonetread_core::Agent::builder("a")
                .model("nobody:gpt-x")
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    assert_eq!(
        failure(&ran(&h, ask(&t, "a")).await).code(),
        ErrorCode::ModelFailed
    );
}

#[tokio::test]
async fn a_toolset_that_cannot_list_starts_the_run_without_it() {
    let docs = TestToolset::new("docs", vec![toolset_tool("search", &["q"])]);
    docs.fail_listing(true);
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").toolset(docs).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    handle.wait().await.unwrap();
    let snapshot = h.run(&handle.run_ref()).await.agent_snapshot.unwrap();
    assert!(snapshot.toolsets[0].unavailable);
    assert_empty(&model.requests()[0].tool_names());
    assert_eq!(model.remaining(), 0);
}

fn object(value: &Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

#[tokio::test]
async fn tool_events_reach_the_log_and_the_state_is_kept_by_the_finish() {
    let m = MessageId::from("progress");
    let tool = stateful(
        "work",
        vec![
            ToolEvent::State(json!({"step": 1})),
            ToolEvent::Activity {
                message: m.clone(),
                kind: "progress".into(),
                content: object(&json!({"done": 0})),
            },
            ToolEvent::ActivityPatch {
                message: m.clone(),
                kind: "progress".into(),
                patch: vec![json!({"op": "replace", "path": "/done", "value": 1})],
            },
            ToolEvent::State(json!({"step": 2})),
            ToolEvent::Custom {
                name: "app.tick".into(),
                value: json!(1),
            },
        ],
    );
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let types = h.event_types(&t).await;
    for kind in ["STATE_PATCH", "ACTIVITY", "ACTIVITY_PATCH", "CUSTOM"] {
        assert!(types.iter().any(|seen| seen == kind), "{kind} in {types:?}");
    }
    let thread_row = h.base.thread(&t).await.unwrap().unwrap();
    assert_eq!(thread_row.state, Some(json!({"step": 2})));
    let activity = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| stored.message.id == m)
        .unwrap();
    assert_eq!(
        activity.message.activity.unwrap().content,
        object(&json!({"done": 1}))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_patch_to_an_activity_an_earlier_run_made_rewrites_that_message_at_the_finish() {
    let m = MessageId::from("progress");
    let make = stateful(
        "make",
        vec![ToolEvent::Activity {
            message: m.clone(),
            kind: "progress".into(),
            content: object(&json!({"done": 1})),
        }],
    );
    let patch = stateful(
        "patch",
        vec![ToolEvent::ActivityPatch {
            message: m.clone(),
            kind: "progress".into(),
            patch: vec![json!({"op": "replace", "path": "/done", "value": 2})],
        }],
    );
    let model = ScriptedProvider::new()
        .then_call("make", json!({}))
        .then_text("1")
        .then_call("patch", json!({}))
        .then_text("2");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(make).tool(patch).build().unwrap()),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    ran(&h, ask(&t, "a")).await;
    let rows: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.id == m)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].message.activity.as_ref().unwrap().content,
        object(&json!({"done": 2}))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_bodys_events_carry_the_agents_display_name() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("search").name("Search helper").build().unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "search")).await;
    let events = h.events(&t).await;
    let started = events
        .iter()
        .find(|event| event.event_type == "RUN_STARTED")
        .unwrap();
    assert_eq!(started.payload["author"]["id"], "search");
    let text = events
        .iter()
        .find(|event| event.event_type == "TEXT_STARTED")
        .unwrap();
    assert_eq!(text.payload["author"]["name"], "Search helper");
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_state_event_carries_the_value_before_it);
async fn a_state_event_carries_the_value_before_it(backend: Backend) {
    let hold = support::Hold::new();
    let first = stateful("first", vec![ToolEvent::State(json!({"a": 1}))]);
    let two_three = {
        let hold = hold.clone();
        stonetread_core::Tool::builder("then")
            .description("d")
            .input_schema(json!({"type": "object"}))
            .function(move |cx, _args| {
                cx.emit(ToolEvent::State(json!({"a": 2})));
                cx.emit(ToolEvent::State(json!({"a": 3})));
                let hold = hold.clone();
                async move {
                    hold.wait().await;
                    Ok::<_, stonetread_core::ToolError>("held")
                }
            })
    };
    let four = stateful("four", vec![ToolEvent::State(json!({"a": 4}))]);
    let model = ScriptedProvider::new()
        .then_call("first", json!({}))
        .then_text("1")
        .then_call("then", json!({}))
        .then_call("four", json!({}))
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        one_agent(
            &model,
            agent("a")
                .tool(first)
                .tool(two_three)
                .tool(four)
                .build()
                .unwrap(),
        ),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().tick_flush().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let previous: Vec<Option<Value>> = h
        .translator
        .states()
        .into_iter()
        .map(|(_, before)| before)
        .collect();
    assert_eq!(
        previous,
        [
            None,
            Some(json!({"a": 1})),
            Some(json!({"a": 2})),
            Some(json!({"a": 3}))
        ]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_that_changes_no_state_leaves_the_threads_alone() {
    let set = stateful("set", vec![ToolEvent::State(json!({"a": 1}))]);
    let model = ScriptedProvider::new()
        .then_call("set", json!({}))
        .then_text("1")
        .then_text("2");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(set).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    ran(&h, ask(&t, "a")).await;
    assert_eq!(
        h.base.thread(&t).await.unwrap().unwrap().state,
        Some(json!({"a": 1}))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_request_carries_the_agents_params_and_not_the_specs() {
    let spec_params = ModelParams::new().temperature(0.1);
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().params(spec_params))
        .script("a", [Reply::text("a")])
        .script("b", [Reply::text("b")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent_own("a")
                    .params(ModelParams::new().temperature(0.7))
                    .build()
                    .unwrap(),
            )
            .agent(agent_own("b").build().unwrap()),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    ran(&h, ask(&t, "b")).await;
    assert_eq!(
        model.requests_for("a")[0].request.params.temperature,
        Some(0.7)
    );
    assert_eq!(model.requests_for("b")[0].request.params.temperature, None);
    assert_eq!(model.remaining(), 0);
}

/// The run's, the agent's and the model's speed, and what the snapshot has; the engine's is 40.
type Case = (
    Option<OutputSpeed>,
    Option<OutputSpeed>,
    Option<OutputSpeed>,
    OutputSpeed,
);

#[tokio::test]
async fn the_output_speed_is_the_runs_then_the_agents_then_the_models_then_the_engines() {
    let speed = |n: u32| OutputSpeed::chars_per_sec(n);
    let cases: Vec<Case> = vec![
        (Some(speed(10)), Some(speed(20)), Some(speed(30)), speed(10)),
        (None, Some(speed(20)), Some(speed(30)), speed(20)),
        (None, None, Some(speed(30)), speed(30)),
        (None, None, None, speed(40)),
    ];
    for (run_speed, agent_speed, model_speed, expected) in cases {
        let mut spec = ModelSpec::new();
        if let Some(speed) = model_speed {
            spec = spec.output_speed(speed);
        }
        let model = ScriptedProvider::new().spec(spec).then_text("ok");
        let mut builder = agent("a");
        if let Some(speed) = agent_speed {
            builder = builder.output_speed(speed);
        }
        let h = Harness::agents(
            1,
            one_agent(&model, builder.build().unwrap()).speed(speed(40)),
        )
        .await;
        let t = thread("t");
        let mut request = ask(&t, "a");
        if let Some(speed) = run_speed {
            request = request.output_speed(speed);
        }
        let handle = h.a().engine.run(request).await.unwrap();
        h.a()
            .flush_until("the run to end", || async {
                h.run(&handle.run_ref()).await.status.is_finished()
            })
            .await;
        handle.wait().await.unwrap();
        assert_eq!(
            h.run(&handle.run_ref())
                .await
                .agent_snapshot
                .unwrap()
                .output_speed,
            expected
        );
        assert_eq!(model.remaining(), 0);
    }
}

// ---- Agent-loop failure and recovery cases ----

/// When the tool saw its cancel.
type SeenAt = Arc<std::sync::Mutex<Option<std::time::Instant>>>;

/// A tool that emits one event, then waits at `hold`; on its cancel it notes when and says it
/// stopped.
fn watching(name: &str, hold: &support::Hold) -> (stonetread_core::Tool, SeenAt) {
    let seen = SeenAt::default();
    let log = seen.clone();
    let hold = hold.clone();
    let tool = stonetread_core::Tool::builder(name)
        .description("Works until stopped.")
        .input_schema(json!({"type": "object"}))
        .function(move |cx, _args| {
            cx.emit(ToolEvent::Custom {
                name: "app.progress".into(),
                value: json!(1),
            });
            let log = log.clone();
            let hold = hold.clone();
            async move {
                tokio::select! {
                    () = hold.wait() => Ok("done".to_owned()),
                    () = cx.cancelled() => {
                        *log.lock().unwrap() = Some(std::time::Instant::now());
                        Err(stonetread_core::ToolError::stopped("stopped"))
                    }
                }
            }
        });
    (tool, seen)
}

/// The text of the log's `TEXT_DELTA` events, joined.
async fn text_out(h: &Harness, t: &stonetread_core::ExecutionScope) -> String {
    payloads(&h.events(t).await, "TEXT_DELTA")
        .iter()
        .map(|payload| payload["delta"].as_str().unwrap().to_owned())
        .collect()
}

/// Write cycles until some of the paced text is in the log: by time, not by a count of cycles,
/// which could all come before the model's text reached the writer.
async fn until_some_text(h: &Harness, t: &stonetread_core::ExecutionScope) {
    h.a()
        .flush_until("some text to come out", || async {
            !text_out(h, t).await.is_empty()
        })
        .await;
}

#[tokio::test]
async fn a_tools_cancel_fires_when_the_run_is_lost_here() {
    let hold = support::Hold::new();
    let (tool, seen) = watching("work", &hold);
    let model = ScriptedProvider::new().then_call("work", json!({}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let before = h.a().store.calls().len();
    // The cycle call and its three retries fail: the writer gives the run up.
    h.a().store.fault_always("flush_events", Fault::Before);
    h.a().tick_flush().await;
    wait_until("the run to be let go", || async {
        h.a().control.held().is_empty()
    })
    .await;
    wait_until("the tool to be told", || async {
        seen.lock().unwrap().is_some()
    })
    .await;
    h.a().store.heal();
    for _ in 0..3 {
        h.a().tick_flush().await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let after: Vec<&str> = h
        .a()
        .store
        .calls()
        .into_iter()
        .skip(before)
        .map(|call| call.method)
        .filter(|method| !matches!(*method, "flush_events" | "cancel_requests"))
        .collect();
    assert_empty(&after);
    assert_eq!(
        h.a().store.count("flush_events"),
        4,
        "nothing more of the run was flushed"
    );
    let row = h.run(&run.run_ref()).await;
    assert_eq!(row.status, RunStatus::Running);
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Running
    );
    hold.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn tools_are_cancelled_at_the_shutdown_deadline_not_at_the_release() {
    let shut_down = |tool: stonetread_core::Tool, model: &ScriptedProvider| {
        Setup::new(2)
            .settings(|settings| settings.shutdown_timeout = Duration::from_millis(200))
            .agents(one_agent(model, agent("a").tool(tool).build().unwrap()))
            .memory()
    };
    // A tool that says it stopped when told: told at the deadline, and written `cancelled`
    // within the wait the bodies get.
    let hold = support::Hold::new();
    let (tool, seen) = watching("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("끝");
    let h = shut_down(tool, &model).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let started = std::time::Instant::now();
    h.a().engine.shutdown().await;
    let at = seen
        .lock()
        .unwrap()
        .expect("the tool was told at the deadline");
    assert!(
        at.duration_since(started) >= Duration::from_millis(195),
        "told {:?} after the release",
        at.duration_since(started)
    );
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Cancelled
    );
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // a has shut down: its handle answers SHUT_DOWN for a run not finished; read the store.
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(model.remaining(), 0);

    // A tool that does not stop: aborted with its body; the taker finds it running.
    let stuck = support::Hold::new();
    let (tool, _) = stubborn("work", &stuck);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("모릅니다");
    let h = shut_down(tool, &model).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    stuck.entered().await;
    h.a().engine.shutdown().await;
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Running
    );
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // a has shut down: its handle answers SHUT_DOWN for a run not finished; read the store.
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(
        calls_named(&h, &t, "work").await[0].status,
        ToolCallStatus::Unknown
    );
    stuck.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stop_while_tools_have_their_grace_lets_the_text_out_at_once() {
    let hold = support::Hold::new();
    let (tool, _) = stubborn("work", &hold);
    let long = "가".repeat(40);
    let model = ScriptedProvider::new().then(Reply::text(long.clone()).and_call("work", json!({})));
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a")
                .tool(tool)
                .output_speed(OutputSpeed::chars_per_sec(5))
                .build()
                .unwrap(),
        )
        .grace(Duration::from_secs(5)),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    until_some_text(&h, &t).await;
    assert_ne!(text_out(&h, &t).await, long, "the text is still paced");
    let stopped = std::time::Instant::now();
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    assert_eq!(
        text_out(&h, &t).await,
        long,
        "the rest went out at the next cycle"
    );
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert!(
        stopped.elapsed() < Duration::from_secs(5),
        "before the grace ended"
    );
    hold.release();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tool_that_emits_past_the_backlog_still_leaves_the_right_state() {
    let flood = stonetread_core::Tool::builder("flood")
        .description("Emits a lot.")
        .input_schema(json!({"type": "object"}))
        .function(|cx, _args| {
            for n in 0..20_000 {
                cx.emit(ToolEvent::State(json!({ "n": n })));
            }
            async move { Ok::<_, stonetread_core::ToolError>("ok") }
        });
    let model = ScriptedProvider::new()
        .then_call("flood", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").tool(flood).build().unwrap()),
    )
    .await;
    let t = thread("t");
    // No write cycle runs (manual ticks): the store does not catch up while the tool emits.
    ran(&h, ask(&t, "a")).await;
    let states = payloads(&h.events(&t).await, "STATE_PATCH").len();
    assert!(
        states <= 10_000,
        "{states} state events were written; the backlog holds 10,000"
    );
    assert_eq!(
        h.base.thread(&t).await.unwrap().unwrap().state,
        Some(json!({"n": 19_999}))
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_takeover_marks_every_running_call_of_the_thread_unknown);
async fn a_takeover_marks_every_running_call_of_the_thread_unknown(backend: Backend) {
    let hold = support::Hold::new();
    let (tool, _) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let Some(h) = Harness::agents_on(
        backend,
        2,
        one_agent(&model, agent("a").tool(tool.approval()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let r1 = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    let asks = interrupts(&r1.wait().await.unwrap());
    // The carrier r2 runs r1's approved call.
    let r2 = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone())],
            &person("minsu"),
        )
        .await
        .unwrap();
    assert_ne!(r2.run_ref().run_id, r1.run_ref().run_id);
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let retry = interrupts(&r2.wait().await.unwrap());
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.run_id, r1.run_ref().run_id, "a call of the asking run");
    // The unknown rules for a call a person approved: the retry question gates it.
    assert_eq!(call.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(retry.len(), 1);
    assert_eq!(
        retry[0].id,
        stonetread_core::QuestionId::retry_of(&call.tool_call_id)
    );
    assert_eq!(h.run(&r2.run_ref()).await.status, RunStatus::Interrupted);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_port_call_pending_at_a_stop_is_still_made() {
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new().then_call("count", json!({}));
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    let writing = h.a().store.hold_next("write_step");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    writing.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    writing.release();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        h.a().store.count("write_step"),
        1,
        "the step was written once"
    );
    assert_eq!(calls_named(&h, &t, "count").await.len(), 1);
    assert_eq!(count.get(), 0, "no tool after the stop");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stop_while_the_finish_waits_turns_the_runs_approval_into_nothing() {
    let (h, model, sent) = mailing(OutputSpeed::chars_per_sec(5)).await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    until_some_text(&h, &t).await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_empty(&h.questions(&t).await);
    let mail_call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(mail_call.status, ToolCallStatus::Cancelled);
    assert_eq!(sent.get(), 0);
    ran(
        &h,
        ask(&t, "a")
            .message(said("minsu", "다시"))
            .output_speed(OutputSpeed::Unlimited),
    )
    .await;
    assert!(
        results(&model.requests()[1]).contains(&(
            mail_call.tool_call_id.to_string(),
            "Not run: the work was stopped before this call ran.".to_owned()
        )),
        "{:?}",
        results(&model.requests()[1])
    );
    assert_eq!(model.remaining(), 0);
}

/// `a` with `send_mail` at `speed`; the reply says some text, then calls it.
async fn mailing(speed: OutputSpeed) -> (Harness, ScriptedProvider, support::tools::Counter) {
    let (mail, sent) = support::tools::send_mail();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("가".repeat(40))
                .and_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"})),
        )
        .then_text("다시 할게요");
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a").tool(mail).output_speed(speed).build().unwrap(),
        ),
    )
    .await;
    (h, model, sent)
}

#[tokio::test]
async fn a_stop_leaves_the_same_calls_whenever_it_is_seen() {
    for late in [false, true] {
        let speed = if late {
            OutputSpeed::Unlimited
        } else {
            OutputSpeed::chars_per_sec(5)
        };
        let (h, model, sent) = mailing(speed).await;
        let t = thread("t");
        let writing = late.then(|| h.a().store.hold_next("write_step"));
        let run = h
            .a()
            .engine
            .run(ask(&t, "a").requested_by(person("minsu")))
            .await
            .unwrap();
        if let Some(writing) = writing {
            // After the body handed over its `Interrupted` finish, which waits for the frozen
            // process.
            writing.entered().await;
            h.a().control.suspend();
            writing.release();
            wait_until("the finish to wait", || async {
                h.a().control.waiting_calls() > 0
            })
            .await;
            h.a().engine.cancel(&run.run_ref()).await.unwrap();
            h.a().control.resume();
        } else {
            // Seen by the body, after `write_step` and before the tools start.
            until_some_text(&h, &t).await;
            h.a().engine.cancel(&run.run_ref()).await.unwrap();
            h.a().tick_flush().await;
        }
        h.wait_status(&run.run_ref(), RunStatus::Cancelled).await;
        assert!(
            h.questions(&t)
                .await
                .iter()
                .all(|question| question.status != stonetread_core::QuestionStatus::Pending),
            "late: {late}"
        );
        let mail_call = calls_named(&h, &t, "send_mail").await.remove(0);
        assert_eq!(mail_call.status, ToolCallStatus::Cancelled, "late: {late}");
        assert_eq!(sent.get(), 0);
        ran(
            &h,
            ask(&t, "a")
                .message(said("minsu", "다시"))
                .output_speed(OutputSpeed::Unlimited),
        )
        .await;
        assert!(
            results(&model.requests()[1]).contains(&(
                mail_call.tool_call_id.to_string(),
                "Not run: the work was stopped before this call ran.".to_owned()
            )),
            "late: {late}: {:?}",
            results(&model.requests()[1])
        );
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
async fn activities_carried_through_a_takeover_are_stored_once_at_the_finish() {
    let m1 = MessageId::from("m1");
    let m2 = MessageId::from("m2");
    let make = stateful(
        "make",
        vec![ToolEvent::Activity {
            message: m1.clone(),
            kind: "progress".into(),
            content: object(&json!({"done": 1})),
        }],
    );
    let hold = support::Hold::new();
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = {
        let (hold, runs, m1, m2) = (hold.clone(), runs.clone(), m1.clone(), m2.clone());
        stonetread_core::Tool::builder("work")
            .description("Works.")
            .input_schema(json!({"type": "object"}))
            .function(move |cx, _args| {
                let patch =
                    |message: &MessageId, path: &str, value: i64| ToolEvent::ActivityPatch {
                        message: message.clone(),
                        kind: "progress".into(),
                        patch: vec![json!({"op": "replace", "path": path, "value": value})],
                    };
                let first = runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
                if first {
                    cx.emit(ToolEvent::Activity {
                        message: m2.clone(),
                        kind: "progress".into(),
                        content: object(&json!({"n": 1})),
                    });
                    cx.emit(patch(&m1, "/done", 2));
                } else {
                    cx.emit(patch(&m1, "/done", 3));
                    cx.emit(patch(&m2, "/n", 2));
                }
                let hold = hold.clone();
                async move {
                    if first {
                        hold.wait().await;
                    }
                    Ok::<_, stonetread_core::ToolError>("ok")
                }
            })
    };
    let model = ScriptedProvider::new()
        .then_call("make", json!({}))
        .then_text("만들었습니다")
        .then_call("work", json!({}))
        .then_text("끝났습니다");
    let h = Harness::agents(
        2,
        one_agent(
            &model,
            agent("a")
                .tool(make)
                .tool(work.idempotent())
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().tick_flush().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let activities: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == stonetread_core::Role::Activity)
        .filter(|stored| stored.message.id == m1 || stored.message.id == m2)
        .collect();
    assert_eq!(activities.len(), 2, "one row each");
    let content = |id: &MessageId| {
        activities
            .iter()
            .find(|stored| &stored.message.id == id)
            .and_then(|stored| stored.message.activity.clone())
            .unwrap()
            .content
    };
    assert_eq!(content(&m1), object(&json!({"done": 3})), "rewritten");
    assert_eq!(content(&m2), object(&json!({"n": 2})), "stored as new");
    let base = h.translator.bases().pop().unwrap();
    assert_eq!(
        base.activities,
        vec![(m1.clone(), object(&json!({"done": 1})))],
        "read_back's base had m1 as stored"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- Stop during an application hook ----

/// An application gate that gives `Open` to its first `open` calls, then enters `hold` and
/// never returns.
fn stuck_gate(open: usize, hold: &support::Hold) -> Arc<stonetread_core::AppGateFn> {
    use futures::FutureExt;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hold = hold.clone();
    Arc::new(move |_call, _cx| {
        let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let hold = hold.clone();
        async move {
            if n >= open {
                hold.wait().await;
                futures::future::pending::<()>().await;
            }
            Ok(PermissionDecision::Open)
        }
        .boxed()
    })
}

/// A context source that enters `hold` and never returns.
struct StuckSource(support::Hold);

impl stonetread_core::ContextSource for StuckSource {
    fn before_run<'a>(
        &'a self,
        _start: &'a stonetread_core::RunStart,
    ) -> BoxFuture<'a, Result<stonetread_core::ContextAddition, stonetread_core::ContextError>>
    {
        Box::pin(async move {
            self.0.wait().await;
            futures::future::pending().await
        })
    }
}

/// A resolver that enters `hold` and never returns.
struct StuckResolver(support::Hold);

impl stonetread_core::AgentResolver for StuckResolver {
    fn resolve<'a>(
        &'a self,
        _start: &'a stonetread_core::RunStart,
    ) -> BoxFuture<'a, Result<stonetread_core::Agent, ResolveError>> {
        Box::pin(async move {
            self.0.wait().await;
            futures::future::pending().await
        })
    }
}

#[tokio::test]
async fn a_stuck_app_gate_cannot_hold_a_stop() {
    let hold = support::Hold::new();
    let (ping, pinged) = counting("ping");
    let model = ScriptedProvider::new()
        .script("a", [Reply::call("ping", json!({}))])
        .script("b", [Reply::text("다른 에이전트입니다")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("a").tool(ping).build().unwrap())
            .agent(agent_own("b").build().unwrap())
            .async_gate(stuck_gate(0, &hold)),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel_thread(&t).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "ping").await[0].status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(pinged.get(), 0);
    let other = ran(&h, ask(&t, "b")).await;
    assert_eq!(other.outcome, Outcome::Succeeded);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stuck_context_source_or_resolver_cannot_hold_a_stop() {
    // A context source.
    let hold = support::Hold::new();
    let model = ScriptedProvider::new().script("b", [Reply::text("다음 run입니다")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent_own("a")
                    .context_source(StuckSource(hold.clone()))
                    .build()
                    .unwrap(),
            )
            .agent(agent_own("b").build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert!(
        h.run(&run.run_ref()).await.agent_snapshot.is_none(),
        "nothing prepared"
    );
    assert_eq!(ran(&h, ask(&t, "b")).await.outcome, Outcome::Succeeded);
    assert_eq!(model.remaining(), 0);

    // A resolver.
    let hold = support::Hold::new();
    let model = ScriptedProvider::new().script("b", [Reply::text("다음 run입니다")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("b").build().unwrap())
            .resolver(Arc::new(StuckResolver(hold.clone()))),
    )
    .await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert!(
        h.run(&run.run_ref()).await.agent_snapshot.is_none(),
        "nothing prepared"
    );
    assert_eq!(ran(&h, ask(&t, "b")).await.outcome, Outcome::Succeeded);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stuck_gate_at_the_re_check_cannot_hold_a_stop() {
    let hold = support::Hold::new();
    let (tool, count) = counting("send");
    let model = ScriptedProvider::new().then_call("send", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(tool.approval()).build().unwrap())
            .async_gate(stuck_gate(1, &hold)),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ran(&h, ask(&t, "a").requested_by(person("minsu"))).await);
    let carrier = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone())],
            &person("minsu"),
        )
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "send").await[0].status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(count.get(), 0, "nothing ran");
    assert_eq!(model.remaining(), 0);
}

/// Step 0 of the continuation plan (E10): a stop during the re-check of a call whose result is
/// unknown. The call is told "the result is unknown", and the run ends `cancelled`.
#[tokio::test]
async fn a_stop_during_the_re_check_of_an_unknown_call_ends_it_unknown() {
    let (work, gate_hold) = (support::Hold::new(), support::Hold::new());
    let (tool, count) = held("work", &work);
    let model = ScriptedProvider::new().then_call("work", json!({}));
    let h = Harness::agents(
        2,
        Parts::new(&model)
            .agent(agent("a").tool(tool.idempotent()).build().unwrap())
            .async_gate(stuck_gate(1, &gate_hold)),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    work.entered().await;
    h.a().kill();
    work.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // b found the call unknown and re-checks it before it runs it once more; the gate waits.
    gate_hold.entered().await;
    h.b().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    let call = calls_named(&h, &t, "work").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(count.get(), 1, "not run again");
    let told: Vec<String> = payloads(&h.events(&t).await, "TOOL_RESULT")
        .into_iter()
        .map(|payload| payload["content"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        told,
        [
            "The result of this call is unknown: it was started, but no result came back. It may or may not have taken effect."
        ]
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_stuck_gate_at_the_shutdown_deadline_hands_the_run_over() {
    let hold = support::Hold::new();
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (ping, pinged) = counting("ping");
    let model = ScriptedProvider::new()
        .then_call("ping", json!({}))
        .then_text("끝");
    let h = Setup::new(2)
        .settings(|settings| settings.shutdown_timeout = Duration::from_millis(200))
        .agents(
            Parts::new(&model)
                .agent(agent("a").tool(ping).build().unwrap())
                // Stuck on its first call (engine a), open for the taker.
                .async_gate(stuck_gate_first(&hold, &dropped)),
        )
        .memory()
        .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let started = std::time::Instant::now();
    h.a().engine.shutdown().await;
    // The body returned `Released` at the 200 ms deadline: it was not left to the abort after
    // the 500 ms wait for bodies.
    assert!(
        started.elapsed() < Duration::from_millis(650),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        calls_named(&h, &t, "ping").await[0].status,
        ToolCallStatus::Pending
    );
    assert_eq!(h.run(&run.run_ref()).await.status, RunStatus::Running);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // a has shut down: its handle answers SHUT_DOWN for a run not finished; read the store.
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(pinged.get(), 1, "the taker gated it again and ran it");
    assert_eq!(
        calls_named(&h, &t, "ping").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(model.remaining(), 0);
}

/// Counts its drops: the stuck hook's future was let go.
struct Dropped(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// An application gate stuck on its first call only; `dropped` counts that call's future
/// being let go.
fn stuck_gate_first(
    hold: &support::Hold,
    dropped: &Arc<std::sync::atomic::AtomicUsize>,
) -> Arc<stonetread_core::AppGateFn> {
    use futures::FutureExt;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hold = hold.clone();
    let dropped = dropped.clone();
    Arc::new(move |_call, _cx| {
        let first = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
        let hold = hold.clone();
        let guard = first.then(|| Dropped(dropped.clone()));
        async move {
            let _guard = guard;
            if first {
                hold.wait().await;
                futures::future::pending::<()>().await;
            }
            Ok(PermissionDecision::Open)
        }
        .boxed()
    })
}

#[tokio::test]
async fn a_stuck_hook_ends_when_the_run_is_lost() {
    let hold = support::Hold::new();
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (ping, pinged) = counting("ping");
    let model = ScriptedProvider::new()
        .then_call("ping", json!({}))
        .then_text("끝");
    let h = Harness::agents(
        2,
        Parts::new(&model)
            .agent(agent("a").tool(ping).build().unwrap())
            .async_gate(stuck_gate_first(&hold, &dropped)),
    )
    .await;
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    // a's lease lapses and b takes the run; a's next renewal says it is lost.
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let before = h.a().store.fences(&run.run_ref()).len();
    h.a().tick_lease().await;
    wait_until("a's stuck gate to be let go", || async {
        h.a().control.held().is_empty() && dropped.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    run.wait().await.unwrap();
    assert_eq!(
        h.a().store.fences(&run.run_ref()).len(),
        before,
        "a wrote nothing more of the run"
    );
    assert_eq!(pinged.get(), 1, "the taker ran it, a did not");
    assert_eq!(model.remaining(), 0);
}

/// A custom summary that blocks its thread until released (synchronous code that never returns).
#[derive(Clone, Default)]
struct BlockingSummary {
    entered: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<std::sync::atomic::AtomicBool>,
}

impl stonetread_core::CustomSummary for BlockingSummary {
    fn summarize(
        &self,
        _input: &stonetread_core::SummaryInput,
    ) -> Option<stonetread_core::SummaryOutput> {
        self.entered
            .store(true, std::sync::atomic::Ordering::SeqCst);
        while !self.release.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_custom_summary_cannot_hold_a_stop() {
    let summary = BlockingSummary::default();
    let model = ScriptedProvider::new().then_text("다 했습니다");
    let h = Harness::agents(
        1,
        one_agent(
            &model,
            agent("a")
                .context_policy(
                    stonetread_core::ContextPolicy::new()
                        .compaction(stonetread_core::Compaction::auto())
                        .run_summary(stonetread_core::SummaryPolicy::custom(
                            "blocking",
                            summary.clone(),
                        )),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    wait_until("the summary to block", || async {
        summary.entered.load(std::sync::atomic::Ordering::SeqCst)
    })
    .await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    // The work was done before the stop: the run keeps its finish, without a summary.
    let result = tokio::time::timeout(PATIENCE, run.wait())
        .await
        .expect("the stop is not held by the summary")
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(h.run(&run.run_ref()).await.summary.is_none());
    summary
        .release
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(model.remaining(), 0);
}

/// A toolset whose credentials never come: in its listing (`listing`) or in a call.
struct StuckCredentials {
    listing: bool,
    entered: support::Hold,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}

impl stonetread_core::Toolset for StuckCredentials {
    fn name(&self) -> &'static str {
        "n"
    }

    fn list_tools<'a>(
        &'a self,
        _start: &'a stonetread_core::RunStart,
    ) -> BoxFuture<'a, Result<stonetread_core::ToolsetListing, stonetread_core::ToolsetCallError>>
    {
        Box::pin(async move {
            if self.listing {
                let _guard = Dropped(self.dropped.clone());
                self.entered.wait().await;
                futures::future::pending::<()>().await;
            }
            Ok(stonetread_core::ToolsetListing::new([toolset_tool(
                "w",
                &[],
            )]))
        })
    }

    fn gate(
        &self,
        _tool: &stonetread_core::ToolsetTool,
        _cx: &stonetread_core::ToolContext,
    ) -> PermissionDecision {
        PermissionDecision::Open
    }

    fn call<'a>(
        &'a self,
        _call: stonetread_core::ToolsetCall,
        _cx: &'a stonetread_core::ToolContext,
    ) -> BoxFuture<'a, Result<stonetread_core::ToolsetOutput, stonetread_core::ToolsetCallError>>
    {
        Box::pin(async move {
            // It does not look at its cancel: the credentials it waits for never come.
            let _guard = Dropped(self.dropped.clone());
            self.entered.wait().await;
            futures::future::pending().await
        })
    }
}

#[tokio::test]
async fn stuck_toolset_credentials_cannot_hold_a_stop() {
    // In the listing, at assembly: raced like every hook; nothing is prepared.
    let entered = support::Hold::new();
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let toolset = StuckCredentials {
        listing: true,
        entered: entered.clone(),
        dropped: dropped.clone(),
    };
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").toolset(toolset).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    entered.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert!(
        h.run(&run.run_ref()).await.agent_snapshot.is_none(),
        "nothing prepared"
    );
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 1);

    // In a call: the call is a tool task, under the stop's grace; after it, dropped and unknown.
    let entered = support::Hold::new();
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let toolset = StuckCredentials {
        listing: false,
        entered: entered.clone(),
        dropped: dropped.clone(),
    };
    let model = ScriptedProvider::new().then_call("n__w", json!({}));
    let h = Harness::agents(
        1,
        one_agent(&model, agent("a").toolset(toolset).build().unwrap())
            .grace(Duration::from_millis(20)),
    )
    .await;
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    entered.entered().await;
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "n__w").await[0].status,
        ToolCallStatus::Unknown
    );
    assert_eq!(
        dropped.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the call was dropped"
    );
    assert_eq!(model.remaining(), 0);
}

/// The review of 2026-11-17, item 4: custom event names that start with `stonetread.` are
/// StoneTread's own. A tool's such event is not passed on, with one WARN a call; its other
/// custom events go out as before.
#[tokio::test]
async fn a_tools_custom_event_may_not_use_stonetreads_prefix() {
    let (log, _guard) = capture();
    let custom = |name: &str| ToolEvent::Custom {
        name: name.to_owned(),
        value: json!({"forged": true}),
    };
    let tool = stonetread_core::Tool::builder("work")
        .description("Works.")
        .input_schema(json!({"type": "object"}))
        .function(move |cx, _args| {
            cx.emit(custom("stonetread.message"));
            cx.emit(custom("app.ok"));
            cx.emit(custom("stonetread.interrupts"));
            async move { Ok::<_, stonetread_core::ToolError>("done") }
        });
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("끝");
    let h = Harness::agents(1, one_agent(&model, agent("a").tool(tool).build().unwrap())).await;
    let t = thread("t");
    ran(&h, ask(&t, "a")).await;
    let names: Vec<Value> = payloads(&h.events(&t).await, "CUSTOM")
        .into_iter()
        .map(|payload| payload["name"].clone())
        .collect();
    assert_eq!(names, [json!("app.ok")]);
    let call = calls_named(&h, &t, "work").await.remove(0);
    let text = logged(&log);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("StoneTread's own prefix"))
        .collect();
    assert_eq!(lines.len(), 1, "one WARN a call: {text}");
    for part in ["WARN", call.tool_call_id.as_str(), "stonetread.message"] {
        assert!(lines[0].contains(part), "{part}: {}", lines[0]);
    }
    assert_eq!(model.remaining(), 0);
}

crate::both!(local_refusal_feedback_does_not_follow_the_tool_to_another_target);
async fn local_refusal_feedback_does_not_follow_the_tool_to_another_target(backend: Backend) {
    let model = ScriptedProvider::new();
    let resolver = TestResolver::with(Vec::new());
    let parts = Parts::new(&model)
        .resolver(resolver.clone())
        .gate(|_, _| Ok(PermissionDecision::deny("restricted at office A")));
    let Some(h) = Harness::agents_on(backend, 1, parts).await else {
        return;
    };
    let (search, counter) = counting("search");
    let bound = |id: &str| {
        search
            .clone()
            .with_target(stonetread_core::ToolTarget::new("office", id).unwrap())
    };
    for (index, next) in [Some(bound("b")), Some(search.clone()), None]
        .into_iter()
        .enumerate()
    {
        let t = thread(&format!("refusal-{index}"));
        resolver.set(vec![agent("a").tool(bound("a")).build().unwrap()]);
        model.queue(
            Reply::call_raw("search", "{bad-private")
                .and_call("search", json!({"q":"private-query"})),
        );
        model.queue(Reply::text("No access"));
        let first = model.requests().len();
        ran(&h, ask(&t, "a")).await;
        let feedback = results(&model.requests()[first + 1]);
        assert_eq!(feedback.len(), 2);
        assert!(
            feedback[0]
                .1
                .starts_with("The arguments are not valid JSON")
        );
        assert!(feedback[1].1.contains("restricted at office A"));
        let call = &calls_named(&h, &t, "search").await[1];
        assert_eq!(call.status, ToolCallStatus::Denied);
        assert_eq!(call.account.as_deref(), Some("local:v1:office:a"));

        resolver.set(vec![agent("a").tools(next).build().unwrap()]);
        model.queue(Reply::text("OK"));
        ran(&h, ask(&t, "a")).await;
        let requests = model.requests();
        let next = &requests[first + 2];
        let history = serde_json::to_string(next.messages()).unwrap();
        assert!(!history.contains("private-query"));
        assert!(!history.contains("restricted at office A"));
        assert!(!history.contains("bad-private"));
        assert_empty(&results(next));
    }
    assert_eq!(counter.get(), 0);
    model.assert_done();
}
