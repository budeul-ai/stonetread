//! Regression tests for agent-loop transitions, context, and tool execution.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    Agent, Answer, Author, Compaction, ContextPolicy, ErrorCode, FinishReason, Message, MessageId,
    ModelError, ModelEvent, ModelProvider, ModelRequest, ModelSpec, ModelStream, NewGrant, Outcome,
    PermissionDecision, Question, QuestionKind, QuestionStatus, RecentRuns, Role, RunStatus,
    SummaryPolicy, Tool, ToolCallStatus, ToolError, ToolEvent, Usage, tools::ask_user,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::agents::TestResolver;
use support::policies::FakeCompaction;
use support::tools::{answering, counting, held, reading_cx, schema, stubborn};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);
const UNKNOWN: &str = "The result of this call is unknown: it was started, but no result came back. It may or may not have taken effect.";
const GRANT_GONE: &str = "The result of this call is unknown: it was started once, but no result came back. It was not started again because the remembered approval that allowed it no longer holds.";

fn kim() -> Author {
    person("kim")
}

fn minsu() -> Author {
    person("minsu")
}

fn ask_kim(t: &stonetread_core::ExecutionScope, agent: &str) -> stonetread_core::RunRequest {
    ask(t, agent)
        .message(Message::user("해 줘").author(kim()))
        .requested_by(kim())
}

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

/// What the latest request to `model` told the model about `call`.
fn told(model: &ScriptedProvider, call: &stonetread_core::ToolCallRecord) -> String {
    let last = model.requests().last().cloned().unwrap();
    results(&last)
        .into_iter()
        .find(|(id, _)| id == call.tool_call_id.as_str())
        .map_or_else(
            || panic!("no result for {} in the last request", call.tool_call_id),
            |(_, content)| content,
        )
}

/// `t` is running on engine a, which dies; b takes the run over.
async fn killed_and_taken(h: &Harness, hold: &Hold) {
    hold.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
}

// ---- L1: the re-checks before every start that is not a call's first ----

#[tokio::test]
async fn an_idempotent_retry_is_re_checked_and_not_sent_on_another_account() {
    let hold = Hold::new();
    let notion = TestToolset::new("n", vec![toolset_tool("w", &[]).idempotent(true)])
        .account("kim@example.com")
        .gate(|_tool, _cx| PermissionDecision::Open);
    notion.hold("w", &hold);
    let model = ScriptedProvider::new()
        .then_call("n__w", json!({}))
        .then_text("보내지 않았습니다");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").toolset(notion.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    notion.set_account(Some("minsu@example.com"));
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "n__w").await.remove(0);
    // Its first send went out: it stays unknown and is not sent again.
    assert_eq!(
        (call.status, call.retries, call.error.as_deref()),
        (ToolCallStatus::Unknown, 0, Some("TOOLSET_ACCOUNT_CHANGED"))
    );
    assert_eq!(call.account.as_deref(), Some("kim@example.com"));
    assert_eq!(notion.calls().len(), 1, "nothing sent again");
    assert_eq!(
        told(&model, &call),
        "The result of this call is unknown: an earlier attempt was sent, but no result came back. It was not sent again because the account changed since then."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_idempotent_retry_is_refused_when_a_gate_refuses_now() {
    let hold = Hold::new();
    let refuse = Arc::new(AtomicBool::new(false));
    let (tool, count) = held("t", &hold);
    let now = refuse.clone();
    let tool = tool.idempotent().gate(move |_args, _cx| {
        if now.load(Ordering::SeqCst) {
            PermissionDecision::deny("no longer")
        } else {
            PermissionDecision::Open
        }
    });
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("거절됐네요");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    refuse.store(true, Ordering::SeqCst);
    killed_and_taken(&h, &hold).await;
    hold.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(count.get(), 1, "not run again");
    assert_eq!(
        told(&model, &call),
        "The result of this call is unknown: an earlier attempt was started, but no result came back. It was not run again because a rule refuses it now: no longer."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_idempotent_retry_is_refused_when_the_schema_changed() {
    let changed = |schema: Value| {
        let tool = Tool::builder("t")
            .description("The t tool, changed.")
            .input_schema(schema)
            .function(|_cx, _args| async move { Ok::<_, ToolError>("done") });
        agent("a").tool(tool.idempotent()).build().unwrap()
    };
    // After a takeover: the re-resolved tool's schema is not the one the call was made for.
    let hold = Hold::new();
    let (tool, count) = held("t", &hold);
    let first = agent("a").tool(tool.idempotent()).build().unwrap();
    let resolver = TestResolver::with(vec![first]);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("바뀌었네요");
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    resolver.set(vec![changed(schema(&["other"]))]);
    killed_and_taken(&h, &hold).await;
    hold.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(count.get(), 1);
    assert_eq!(
        told(&model, &call),
        "The result of this call is unknown: an earlier attempt was started, but no result came back. It was not run again because the tool changed since then."
    );
    assert_eq!(model.remaining(), 0);

    // A later run finds the call: compared with the snapshot of the run that made it.
    let hold = Hold::new();
    let (tool, count) = held("t", &hold);
    let resolver = TestResolver::with(vec![agent("a").tool(tool.idempotent()).build().unwrap()]);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("바뀌었네요");
    let h = Setup::new(2)
        .settings(|settings| settings.max_attempts = 1)
        .agents(Parts::new(&model).resolver(resolver.clone()))
        .memory()
        .await;
    let first = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    killed_and_taken(&h, &hold).await;
    assert_eq!(
        failure(&first.wait().await.unwrap()).code(),
        ErrorCode::TooManyAttempts
    );
    hold.release();
    resolver.set(vec![changed(schema(&["other"]))]);
    h.b()
        .engine
        .run(ask_kim(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_gate_opened_call_is_not_retried_when_the_gate_now_asks() {
    let hold = Hold::new();
    let asks = Arc::new(AtomicBool::new(false));
    let (tool, count) = held("t", &hold);
    let now = asks.clone();
    let tool = tool.idempotent().gate(move |_args, _cx| {
        if now.load(Ordering::SeqCst) {
            PermissionDecision::approval("해도 될까요?")
        } else {
            PermissionDecision::Open
        }
    });
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("모릅니다");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    asks.store(true, Ordering::SeqCst);
    killed_and_taken(&h, &hold).await;
    hold.release();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(count.get(), 1, "not run again");
    assert_empty(&h.questions(&t).await);
    assert_eq!(told(&model, &call), UNKNOWN);
    assert_eq!(model.remaining(), 0);
}

// ---- L2: the lease before anything starts ----

#[tokio::test]
async fn no_tool_starts_with_less_than_the_margin_of_lease_left() {
    let pause = Pause::new();
    let (tool, count) = counting("t");
    let model =
        ScriptedProvider::new().then(Reply::call("t", json!({})).pause_after(1, pause.clone()));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let _run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    pause.entered().await;
    // No renewal (manual ticks): 15 s lease, 11 s passed, 4 s left < the 5 s margin.
    h.advance(Duration::from_secs(11));
    pause.release();
    wait_until("the run to leave this process", || async {
        h.a().control.held().is_empty()
    })
    .await;
    assert_eq!(count.get(), 0);
    assert_eq!(
        calls_named(&h, &t, "t").await.len(),
        1,
        "the step was written"
    );
    assert_eq!(
        calls_named(&h, &t, "t").await[0].status,
        ToolCallStatus::Pending
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn no_model_request_with_less_than_the_margin_of_lease_left() {
    // Before the step's request.
    let model = ScriptedProvider::new().then_text("never");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let beginning = h.a().store.hold_next("begin_step");
    let _run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    beginning.entered().await;
    h.advance(Duration::from_secs(11));
    beginning.release();
    wait_until("the run to leave this process", || async {
        h.a().control.held().is_empty()
    })
    .await;
    assert!(model.requests().is_empty());
    // The reply is never asked for: that is the point.
    h.overdrawn_ok();

    // Before a compaction's request.
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(200))
        .then_text("never");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_policy(
                    ContextPolicy::new()
                        .compaction(Compaction::auto().keep_recent(1))
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let long: Vec<Message> = (1..=8)
        .map(|i| said("kim", &format!("{i} {}", "말".repeat(60))))
        .collect();
    h.a().engine.append(&t, long).await.unwrap();
    let beginning = h.a().store.hold_next("begin_step");
    let _run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    beginning.entered().await;
    h.advance(Duration::from_secs(11));
    beginning.release();
    wait_until("the run to leave this process", || async {
        h.a().control.held().is_empty()
    })
    .await;
    assert!(model.requests().is_empty(), "no summary request either");
    assert_eq!(h.a().store.count("start_model_call"), 0);
    assert_eq!(model.remaining(), 1);
    h.overdrawn_ok();
}

// ---- L3: a stop is final for the calls it left behind ----

#[tokio::test]
async fn a_takeover_of_a_stopped_run_runs_nothing_again() {
    let hold = Hold::new();
    let (tool, count) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool.idempotent()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    h.b().engine.cancel(&run.run_ref()).await.unwrap();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&run.run_ref(), RunStatus::Cancelled).await;
    hold.release();
    assert_eq!(count.get(), 1, "not started again");
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    let result = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| Some(stored.seq) == call.result_seq)
        .expect("the stopped run's result");
    assert_eq!(result.message.content, UNKNOWN);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_call_a_stop_left_unknown_is_never_run_again() {
    let hold = Hold::new();
    let (tool, count) = stubborn("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("다른 일입니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).grace(Duration::from_millis(20)).agent(
            agent("a")
                .tool(tool.approval().idempotent())
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ran(&h, ask_kim(&t, "a")).await);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &kim())
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    hold.release();
    ran(
        &h,
        ask(&t, "a")
            .message(Message::user("다른 거 해 줘").author(kim()))
            .requested_by(kim()),
    )
    .await;
    assert_eq!(count.get(), 1, "neither run again");
    assert_eq!(h.questions(&t).await.len(), 1, "nor asked about");
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(told(&model, &call), UNKNOWN);
    assert_eq!(model.remaining(), 0);
}

// ---- L4: compaction inside the run's own steps ----

/// The words of the person messages a request carries.
fn persons(request: &stonetread_model_provider::scripted::ScriptedRequest) -> Vec<String> {
    texts(request)
        .into_iter()
        .filter(|text| text.starts_with("[user:kim] "))
        .collect()
}

#[tokio::test]
async fn a_long_tool_run_is_compacted_inside_its_own_steps() {
    let tool = answering("t", &"x".repeat(900));
    let mut steps = Vec::new();
    for _ in 0..10 {
        steps.push(Reply::call("t", json!({})).without_usage());
    }
    steps.push(Reply::text("done"));
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .script("a", steps)
        .script("sum", (0..20).map(|i| Reply::text(format!("summary {i}"))));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent_own("a")
                .tool(tool)
                .max_steps(30)
                .context_policy(
                    ContextPolicy::new()
                        .compaction(
                            Compaction::auto()
                                .keep_recent(2)
                                .summary_model("scripted:sum"),
                        )
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let short: Vec<Message> = (1..=6).map(|i| said("kim", &format!("m{i}"))).collect();
    h.a().engine.append(&t, short).await.unwrap();
    let result = ran(&h, ask(&t, "a").requested_by(kim())).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let latest = h
        .base
        .latest_compaction(&t, &"a".into())
        .await
        .unwrap()
        .unwrap();
    let cut_on = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| stored.seq == latest.through_seq)
        .unwrap();
    assert_eq!(
        cut_on.message.role,
        Role::Tool,
        "the cut is inside the run's steps"
    );
    for request in model.requests_for("a") {
        let tokens = request
            .messages()
            .iter()
            .map(|m| m.text().len())
            .sum::<usize>()
            / 3;
        assert!(tokens < 2_000, "a step request of about {tokens} tokens");
        assert!(
            persons(&request).iter().any(|text| text.ends_with("m6")),
            "the newest person message is in every request: {:?}",
            texts(&request)
        );
    }
    let used = model.requests_for("sum").len();
    let _left: Vec<_> = (used..20).collect();
    h.overdrawn_ok();
}

#[tokio::test]
async fn keep_recent_zero_still_keeps_the_newest_person_message() {
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(400))
        .script("a", [Reply::text("done")])
        .script("sum", [Reply::text("the summary")]);
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent_own("a")
                .context_policy(
                    ContextPolicy::new()
                        .compaction(
                            Compaction::auto()
                                .keep_recent(0)
                                .summary_model("scripted:sum"),
                        )
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let long: Vec<Message> = (1..=8)
        .map(|i| said("kim", &format!("m{i} {}", "말".repeat(60))))
        .collect();
    h.a().engine.append(&t, long).await.unwrap();
    ran(&h, ask(&t, "a").requested_by(kim())).await;
    let request = model.requests_for("a").remove(0);
    let texts = texts(&request);
    assert!(texts[0].contains("the summary"), "{texts:?}");
    assert!(texts[1].starts_with("[user:kim] m8 "), "{texts:?}");
    assert_eq!(texts.len(), 2, "nothing older: {texts:?}");
    // A person wrote the message kept after the summary: it has no mark (D25).
    assert_eq!(
        marks(&request),
        [
            Some(stonetread_core::FrameworkMessage::CompactionSummary),
            None
        ]
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L5: tool tasks belong to their body ----

#[tokio::test]
async fn tool_tasks_end_with_their_body() {
    let hold = Hold::new();
    let effects = Arc::new(AtomicUsize::new(0));
    let tool = {
        let hold = hold.clone();
        let effects = effects.clone();
        Tool::builder("t")
            .description("The t tool.")
            .input_schema(schema(&[]))
            .function(move |_cx, _args| {
                let hold = hold.clone();
                let effects = effects.clone();
                async move {
                    hold.wait().await;
                    effects.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ToolError>("done")
                }
            })
    };
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Setup::new(1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()))
        .settings(|settings| settings.shutdown_timeout = Duration::from_millis(50))
        .memory()
        .await;
    let t = thread("t");
    let _run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.shutdown().await;
    assert_empty(&h.a().control.held());
    hold.release();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        effects.load(Ordering::SeqCst),
        0,
        "the tool was stopped with its body"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L6 ----

#[tokio::test]
async fn a_retry_whose_grant_is_gone_is_told_it_ran_once() {
    let hold = Hold::new();
    let (tool, count) = held("t", &hold);
    let tool = tool
        .gate(|_args, _cx| PermissionDecision::approval("t?").remember("t:key"))
        .idempotent();
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("한 번 했습니다");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "t:key")
                .requested_by(kim())
                .every_thread()
                .granted_by(kim()),
        )
        .await
        .unwrap();
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.b().engine.revoke_grant(grant.id, &kim()).await.unwrap();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    assert_eq!(count.get(), 1);
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(told(&model, &call), GRANT_GONE);
    assert_eq!(model.remaining(), 0);
}

/// A tool allowed by a grant reports that it cannot tell whether its work
/// happened; the grant is revoked before it says so. Its retry, which the store refuses because
/// the grant is gone, ends with what the tool said, as every other unknown sentence does; also
/// when the reply of that start is lost and the row is read back.
#[tokio::test]
async fn a_retry_whose_grant_is_gone_ends_with_what_the_tool_said() {
    grant_gone_after_the_tool_said(false).await;
    grant_gone_after_the_tool_said(true).await;
}

async fn grant_gone_after_the_tool_said(lost_reply: bool) {
    let hold = Hold::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let (waits, seen) = (hold.clone(), calls.clone());
    let tool = Tool::builder("t")
        .description("The t tool.")
        .input_schema(schema(&[]))
        .function(move |_cx, _args| {
            seen.fetch_add(1, Ordering::SeqCst);
            let hold = waits.clone();
            async move {
                hold.wait().await;
                Err::<String, _>(ToolError::unknown("the server timed out"))
            }
        })
        .gate(|_args, _cx| PermissionDecision::approval("t?").remember("t:key"))
        .idempotent();
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("한 번 했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "t:key")
                .requested_by(kim())
                .every_thread()
                .granted_by(kim()),
        )
        .await
        .unwrap();
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.revoke_grant(grant.id, &kim()).await.unwrap();
    if lost_reply {
        h.a()
            .store
            .fault_next("start_tool_calls", Fault::AfterCommit);
    }
    hold.release();
    run.wait().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(
        told(&model, &call),
        format!("{GRANT_GONE} The tool said: the server timed out")
    );
    assert_eq!(model.remaining(), 0);
}

/// Step 0 of the continuation plan (E9's read-back arm): the same retry, whose grant is gone,
/// with the reply of its start lost: the call's row tells the read-back what the store said.
#[tokio::test]
async fn a_lost_reply_on_a_retry_whose_grant_is_gone_reads_the_row() {
    let hold = Hold::new();
    let (tool, count) = held("t", &hold);
    let tool = tool
        .gate(|_args, _cx| PermissionDecision::approval("t?").remember("t:key"))
        .idempotent();
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("한 번 했습니다");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let grant = h
        .a()
        .engine
        .grant(
            NewGrant::new("a", "t:key")
                .requested_by(kim())
                .every_thread()
                .granted_by(kim()),
        )
        .await
        .unwrap();
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.b().engine.revoke_grant(grant.id, &kim()).await.unwrap();
    h.b()
        .store
        .fault_next("start_tool_calls", Fault::AfterCommit);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    assert_eq!(count.get(), 1);
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(told(&model, &call), GRANT_GONE);
    assert_eq!(model.remaining(), 0);
}

/// Step 0 of the continuation plan (the early return of `carry_on`): a run whose answer is
/// stored last, whose owner dies before its finish and whose stop is asked meanwhile: the taker
/// finds nothing waiting and ends it as the stored answer says, without asking the model again.
#[tokio::test]
async fn a_taken_over_stopped_run_with_nothing_waiting_ends_on_its_stored_answer() {
    let model = ScriptedProvider::new().then_text("끝났습니다");
    let h = Harness::agents(2, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let finishing = h.a().store.hold_next("finish_run");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    finishing.entered().await;
    h.a().kill();
    h.b().engine.cancel(&run.run_ref()).await.unwrap();
    finishing.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = run.wait().await.unwrap();
    let record = h.run(&run.run_ref()).await;
    assert_eq!(record.attempt, 2, "taken over");
    assert_eq!(result.outcome, Outcome::Succeeded, "{result:?}");
    assert_eq!(model.requests().len(), 1, "the model is not asked again");
    assert_eq!(model.remaining(), 0);
}

// ---- L7 ----

#[tokio::test]
async fn recent_runs_leaves_out_this_thread() {
    let t = thread("t");
    let u = thread("u");
    let model = ScriptedProvider::new()
        .then_text("first in t")
        .then_text("first in u")
        .then_text("second in u")
        .then_text("second in t");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .context_source(RecentRuns::in_threads([
                    t.conversation_id().unwrap(),
                    u.conversation_id().unwrap(),
                ]))
                .build()
                .unwrap(),
        ),
    )
    .await;
    for (thread, text) in [(&t, "one"), (&u, "two"), (&u, "three"), (&t, "four")] {
        ran(
            &h,
            ask(thread, "a")
                .message(Message::user(text).author(kim()))
                .requested_by(kim()),
        )
        .await;
    }
    let last = &model.requests()[3];
    let passed: Vec<String> = texts(last)
        .into_iter()
        .filter(|text| text.contains("Work finished in another thread"))
        .collect();
    assert_eq!(passed.len(), 2, "{passed:?}");
    assert!(passed.iter().all(|text| text.contains("(u,")), "{passed:?}");
    assert!(passed[0].contains("three"), "newest first: {passed:?}");
    assert!(passed[1].contains("two"), "{passed:?}");
    assert_eq!(model.remaining(), 0);
}

// ---- L8 ----

#[tokio::test]
async fn a_re_posted_question_does_not_reopen_its_card() {
    let hold = Hold::new();
    let (plan, _) = support::tools::posting("plan", 1, Some(hold.clone()));
    let model = ScriptedProvider::new()
        .then_call("plan", json!({}))
        .then_text("ok");
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(plan.idempotent()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().tick_flush().await;
    let call = calls_named(&h, &t, "plan").await.remove(0);
    let id = stonetread_core::QuestionId::posted(&call.tool_call_id, 1);
    h.b()
        .engine
        .answer(&t, vec![reply(&id, json!("yes"))], &kim())
        .await
        .unwrap();
    let posts = h.b().store.count("post_question");
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    h.b().tick_flush().await;
    assert_eq!(h.question(&t, &id).await.status, QuestionStatus::Answered);
    assert_eq!(
        h.b().store.count("post_question"),
        posts,
        "nothing written for the second post"
    );
    let pending: Vec<_> = payloads(&h.events(&t).await, "QUESTION_CARD")
        .into_iter()
        .filter(|card| card["question"]["id"] == json!(id.as_str()))
        .filter(|card| card["status"] == "pending")
        .collect();
    assert_eq!(pending.len(), 1, "{pending:#?}");
    assert_eq!(model.remaining(), 0);
}

// ---- L9 ----

/// Streams text, then a call whose `index` is 1, a repeated start of it, and a piece that
/// comes before its start; then, once a result is in the request, "done".
struct IndexOne;

impl ModelProvider for IndexOne {
    fn name(&self) -> &'static str {
        "one"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        let first = !request
            .messages
            .iter()
            .any(|message| matches!(message, stonetread_core::ChatMessage::Tool { .. }));
        let events: Vec<Result<ModelEvent, ModelError>> = if first {
            vec![
                Ok(ModelEvent::Text("calling".into())),
                Ok(ModelEvent::ToolCallArgs {
                    index: 1,
                    delta: r#"{"x":"#.into(),
                }),
                Ok(ModelEvent::ToolCallStart {
                    index: 1,
                    id: "toolu_1".into(),
                    name: "r".into(),
                }),
                Ok(ModelEvent::ToolCallStart {
                    index: 1,
                    id: "toolu_1".into(),
                    name: "r".into(),
                }),
                Ok(ModelEvent::ToolCallArgs {
                    index: 1,
                    delta: r#""1"}"#.into(),
                }),
                Ok(ModelEvent::Usage(Usage::default())),
                Ok(ModelEvent::Finish(FinishReason::ToolCalls)),
            ]
        } else {
            vec![
                Ok(ModelEvent::Text("done".into())),
                Ok(ModelEvent::Finish(FinishReason::Stop)),
            ]
        };
        async move { Ok(Box::pin(futures::stream::iter(events)) as ModelStream) }.boxed()
    }

    fn model_spec(&self, _model: &str) -> Option<ModelSpec> {
        None
    }
}

#[tokio::test]
async fn tool_call_pieces_are_matched_by_index_value() {
    let (tool, seen) = reading_cx("r", schema(&["x"]));
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        Parts::new(&model).provider(Arc::new(IndexOne)).agent(
            Agent::builder("a")
                .model("one:m")
                .tool(tool)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    ran(&h, ask_kim(&t, "a")).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one call: the repeated start is ignored");
    assert_eq!(seen[0].arguments, json!({"x": "1"}));
    assert_eq!(calls_named(&h, &t, "r").await.len(), 1);
}

// ---- L10 ----

#[tokio::test]
async fn a_custom_compaction_is_given_only_what_the_request_reads() {
    let (find, _) = counting("find");
    let fake = FakeCompaction::new([]);
    let model = ScriptedProvider::new()
        .script(
            "search",
            [
                Reply::call("find", json!({"q": "secret"})),
                Reply::text("found"),
            ],
        )
        .script("notes", [Reply::text("noted")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("search").tool(find).build().unwrap())
            .agent(
                agent_own("notes")
                    .context_policy(
                        ContextPolicy::new()
                            .compaction(Compaction::custom("trim", fake.clone()))
                            .run_summary(SummaryPolicy::cut()),
                    )
                    .build()
                    .unwrap(),
            ),
    )
    .await;
    let t = thread("t");
    for key in ["search", "notes"] {
        ran(
            &h,
            ask(&t, key)
                .message(Message::user(format!("to {key}")).author(kim()))
                .requested_by(kim()),
        )
        .await;
    }
    let input = fake.inputs().remove(0);
    let foreign: Vec<_> = input
        .messages
        .iter()
        .filter(|stored| {
            stored.message.role == Role::Tool
                || (stored.message.role == Role::Assistant && !stored.message.tool_calls.is_empty())
        })
        .map(|stored| (stored.message.role, stored.message.content.clone()))
        .collect();
    assert_empty(&foreign);
    assert!(
        input
            .messages
            .iter()
            .any(|stored| stored.message.content == "found"),
        "another agent's answer is read"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L11 ----

#[tokio::test]
async fn a_question_posted_after_a_stop_is_refused_and_one_slipped_in_is_closed() {
    let hold = Hold::new();
    let refused = Arc::new(std::sync::Mutex::new(None::<String>));
    let tool = {
        let hold = hold.clone();
        let refused = refused.clone();
        Tool::builder("t")
            .description("The t tool.")
            .input_schema(schema(&[]))
            .function(move |cx, _args| {
                let hold = hold.clone();
                let refused = refused.clone();
                async move {
                    hold.wait().await;
                    // Before this engine has seen the stop asked elsewhere: it slips in.
                    cx.post_question(Question::new("still there?")).await?;
                    cx.cancelled().await;
                    let after = cx.post_question(Question::new("and now?")).await;
                    *refused.lock().unwrap() = after.err().map(|error| error.message().to_owned());
                    Err::<String, _>(ToolError::stopped(""))
                }
            })
    };
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    h.b().engine.cancel(&run.run_ref()).await.unwrap();
    hold.release();
    wait_until("the slipped question", || async {
        !h.questions(&t).await.is_empty()
    })
    .await;
    h.a().tick_flush().await;
    h.wait_status(&run.run_ref(), RunStatus::Cancelled).await;
    assert_eq!(
        refused.lock().unwrap().as_deref(),
        Some("the run was stopped, so no question can be asked")
    );
    let questions = h.questions(&t).await;
    assert_eq!(questions.len(), 1);
    wait_until("the slipped question to close", || async {
        h.questions(&t).await[0].status == QuestionStatus::Cancelled
    })
    .await;
    assert_eq!(model.remaining(), 0);
}

// ---- L12 ----

#[tokio::test]
async fn approve_on_an_input_question_is_invalid_argument() {
    let input = reading_cx("deploy", schema(&[]))
        .0
        .gate(|_args, _cx| PermissionDecision::input("어디로?", json!({"type": "string"})));
    for call in [
        Reply::call("ask_user", json!({"question": "언제?", "wait": true})),
        Reply::call("deploy", json!({})),
    ] {
        let model = ScriptedProvider::new().then(call);
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(
                agent("a")
                    .tool(ask_user())
                    .tool(input.clone())
                    .build()
                    .unwrap(),
            ),
        )
        .await;
        let t = thread("t");
        let asked = interrupts(&ran(&h, ask_kim(&t, "a")).await).remove(0);
        assert_eq!(asked.kind, QuestionKind::Input);
        let refused = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(asked.id.clone())], &kim())
            .await;
        assert_eq!(refused.err().unwrap().code(), ErrorCode::InvalidArgument);
        assert_eq!(
            h.question(&t, &asked.id).await.status,
            QuestionStatus::Pending
        );
        assert_eq!(model.remaining(), 0);
    }
}

// ---- L13 ----

#[tokio::test]
async fn a_toolset_listing_a_tool_twice_keeps_the_first() {
    let notion = TestToolset::new("n", vec![toolset_tool("w", &[]), toolset_tool("w", &["x"])])
        .gate(|_tool, _cx| PermissionDecision::Open);
    let model = ScriptedProvider::new().then_text("hi");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(notion).build().unwrap()),
    )
    .await;
    let t = thread("t");
    assert_eq!(ran(&h, ask_kim(&t, "a")).await.outcome, Outcome::Succeeded);
    assert_eq!(model.requests()[0].tool_names(), ["n__w"]);
    let snapshot = h.runs(&t).await.remove(0).agent_snapshot.unwrap();
    let listed = &snapshot.toolsets[0].tools;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].input_schema(), &schema(&[]), "the first is kept");
    assert_eq!(model.remaining(), 0);
}

// ---- L14 ----

#[tokio::test]
async fn an_estimated_step_clears_the_providers_count() {
    let (tool, _) = counting("t");
    let big = Usage::new(5_000, 1);
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .then(Reply::call("t", json!({})).usage(big))
        .then_text("S1")
        .then(Reply::call("t", json!({})).without_usage())
        .then(Reply::call("t", json!({})).without_usage())
        .then(Reply::call("t", json!({})).without_usage())
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(tool)
                .context_policy(
                    ContextPolicy::new()
                        .compaction(Compaction::auto().keep_recent(2))
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let short: Vec<Message> = (1..=10).map(|i| said("kim", &format!("m{i}"))).collect();
    h.a().engine.append(&t, short).await.unwrap();
    ran(&h, ask(&t, "a").requested_by(kim())).await;
    let summaries: Vec<usize> = model
        .requests()
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request
                .instructions()
                .starts_with("Summarize the conversation")
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        summaries,
        [1],
        "the engine's count after the estimated steps"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L15 ----

#[tokio::test]
async fn a_carried_calls_question_names_the_calls_requester() {
    let hold = Hold::new();
    let tool = {
        let hold = hold.clone();
        Tool::builder("plan")
            .description("Plans.")
            .input_schema(schema(&[]))
            .function(move |cx, _args| {
                let hold = hold.clone();
                async move {
                    hold.wait().await;
                    cx.post_question(Question::new("어느 쪽?")).await?;
                    Ok::<_, ToolError>("posted")
                }
            })
    };
    let model = ScriptedProvider::new()
        .then_call("plan", json!({}))
        .then_text("물었습니다");
    let h = Setup::new(2)
        .settings(|settings| settings.max_attempts = 1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool.idempotent()).build().unwrap()))
        .memory()
        .await;
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let first = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    killed_and_taken(&h, &hold).await;
    assert_eq!(
        failure(&first.wait().await.unwrap()).code(),
        ErrorCode::TooManyAttempts
    );
    hold.release();
    // Another requester's run retries kim's call.
    h.b()
        .engine
        .run(
            ask(&t, "a")
                .message(Message::user("이어서").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let question = h.questions(&t).await.remove(0);
    assert_eq!(
        question.body.requested_by.map(|by| by.id().to_owned()),
        Some("user:kim".to_owned())
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L16 ----

#[tokio::test]
async fn a_tools_stop_message_reaches_the_model() {
    let tool = Tool::builder("w")
        .description("Writes.")
        .input_schema(schema(&[]))
        .function(|_cx, _args| async move { Err::<String, _>(ToolError::stopped("half written")) });
    let model = ScriptedProvider::new()
        .then_call("w", json!({}))
        .then_text("반만 썼네요");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    assert_eq!(ran(&h, ask_kim(&t, "a")).await.outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "w").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    assert_eq!(told(&model, &call), "Stopped: half written");
    assert_eq!(model.remaining(), 0);
}

// ---- L17 ----

#[tokio::test]
async fn a_read_error_in_the_finish_keeps_the_rest_of_the_finish() {
    let m = MessageId::from("progress");
    let made = support::tools::stateful(
        "make",
        vec![ToolEvent::Activity {
            message: m.clone(),
            kind: "progress".into(),
            content: serde_json::Map::from_iter([("done".to_owned(), json!(0))]),
        }],
    );
    let hold = Hold::new();
    let patching = {
        let hold = hold.clone();
        let m = m.clone();
        Tool::builder("patch")
            .description("Patches.")
            .input_schema(schema(&[]))
            .function(move |cx, _args| {
                cx.emit(ToolEvent::State(json!({"step": 2})));
                cx.emit(ToolEvent::ActivityPatch {
                    message: m.clone(),
                    kind: "progress".into(),
                    patch: vec![json!({"op": "replace", "path": "/done", "value": 1})],
                });
                let hold = hold.clone();
                async move {
                    hold.wait().await;
                    Ok::<_, ToolError>("never")
                }
            })
    };
    let model = ScriptedProvider::new()
        .then_call("make", json!({}))
        .then_text("만들었습니다")
        .then_call("patch", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .grace(Duration::from_millis(20))
            .agent(agent("a").tool(made).tool(patching).build().unwrap()),
    )
    .await;
    let t = thread("t");
    ran(&h, ask_kim(&t, "a")).await;
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    hold.entered().await;
    // The finish reads the activity an earlier run made: that read fails.
    h.a()
        .store
        .fault_always("messages", Fault::Refuse(ErrorCode::Internal));
    h.a().engine.cancel(&run.run_ref()).await.unwrap();
    h.wait_status(&run.run_ref(), RunStatus::Failed).await;
    h.a().store.heal();
    hold.release();
    let record = h.run(&run.run_ref()).await;
    assert_eq!(record.error.unwrap().code(), ErrorCode::Internal);
    assert_eq!(record.totals.unwrap().steps, 1, "the totals were kept");
    let call = calls_named(&h, &t, "patch").await.remove(0);
    assert_eq!(
        call.status,
        ToolCallStatus::Unknown,
        "the running call was kept"
    );
    assert_eq!(
        h.base.thread(&t).await.unwrap().unwrap().state,
        Some(json!({"step": 2})),
        "the state was kept"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- L18 ----

#[tokio::test]
async fn no_call_is_left_running_without_having_started() {
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new().then(
        Reply::call("count", json!({}))
            .and_call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
    );
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").tool(tool).tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let posting = h.a().store.hold_next("post_question");
    let _run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    posting.entered().await;
    // Lost between the start of the calls and the question's post: the other call has started.
    wait_until("the counting call to run", || async { count.get() == 1 }).await;
    let calls = h.calls(&t).await;
    assert_eq!(calls.len(), 2);
    let counting = calls.iter().find(|call| call.name == "count").unwrap();
    assert!(counting.started_at.is_some());
    assert!(
        calls
            .iter()
            .filter(|call| call.status == ToolCallStatus::Running)
            .all(|call| call.started_at.is_some())
    );
    h.a().kill();
    h.overdrawn_ok();
}

// ---- L19 ----

#[tokio::test]
async fn a_persons_message_with_the_agents_key_is_not_the_agents_own() {
    let model = ScriptedProvider::new().then_text("네");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    ran(
        &h,
        ask(&t, "a").message(Message::user("나는 a가 아니다").author(Author::new("a"))),
    )
    .await;
    let request = &model.requests()[0];
    assert!(
        request
            .messages()
            .iter()
            .all(|message| !matches!(message, stonetread_core::ChatMessage::Assistant { .. })),
        "{:?}",
        request.messages()
    );
    assert!(mentions(request, "나는 a가 아니다"));
    assert_eq!(model.remaining(), 0);
}

// ---- the rules without a real test ----

#[tokio::test]
async fn empty_answers_reasoning_only_answers_and_many_calls() {
    let (tool, count) = counting("c");
    let mut many = Reply::call("c", json!({"i": 0}));
    for i in 1..150 {
        many = many.and_call("c", json!({"i": i}));
    }
    let model = ScriptedProvider::new()
        .then(Reply::text(""))
        .then(Reply::text("").reasoning("hm"))
        .then(many)
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    for text in ["one", "two", "three"] {
        let result = ran(
            &h,
            ask(&t, "a")
                .message(Message::user(text).author(kim()))
                .requested_by(kim()),
        )
        .await;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    assert_eq!(count.get(), 150);
    // The empty answer is stored, and left out of the requests after it.
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.role == Role::Assistant
                && stored.message.content.is_empty())
    );
    let second = &model.requests()[1];
    assert!(
        second.messages().iter().all(|message| !matches!(
            message,
            stonetread_core::ChatMessage::Assistant { content, tool_calls } if content.is_empty() && tool_calls.is_empty()
        )),
        "{:?}",
        second.messages()
    );
    let last = model.requests().last().cloned().unwrap();
    let calls: Vec<String> = calls_named(&h, &t, "c")
        .await
        .into_iter()
        .map(|call| call.tool_call_id.to_string())
        .collect();
    let told: Vec<String> = results(&last).into_iter().map(|(id, _)| id).collect();
    assert_eq!(told, calls, "results in call order");
    assert_eq!(model.remaining(), 0);
}

/// D14: an approved call that failed reads as any failed call of the tool does: its error text,
/// with no wrapper.
#[tokio::test]
async fn an_approved_call_that_failed_reads_its_error_as_any_failed_call() {
    // The same tool, opened by its gate.
    let model = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("실패했네요");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(support::tools::failing("send", "the server refused"))
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    ran(&h, ask_kim(&t, "a")).await;
    let gated = told(&model, &calls_named(&h, &t, "send").await.remove(0));

    let tool = support::tools::failing("send", "the server refused").approval();
    let model = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("실패했네요");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(&ran(&h, ask_kim(&t, "a")).await);
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &kim())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "send").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let read = told(&model, &call);
    assert!(
        serde_json::from_str::<Value>(&read).map_or(true, |value| value.get("approved").is_none()),
        "{read}"
    );
    assert_eq!(read, gated);
    assert!(read.contains("the server refused"), "{read}");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_rejected_waiting_ask_user_is_declined_to_answer() {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "언제?", "wait": true}))
        .then_text("알겠습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asked = interrupts(&ran(&h, ask_kim(&t, "a")).await).remove(0);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reject(asked.id.clone()).reason("말하기 싫어요")],
            &kim(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(
        told(&model, &call),
        "The person declined to answer: 말하기 싫어요."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn max_steps_counts_the_steps_of_earlier_attempts() {
    let hold = Hold::new();
    let (tool, _) = held("w", &hold);
    let (count, _) = counting("c");
    let model = ScriptedProvider::new()
        .then_call("c", json!({}))
        .then_call("w", json!({}))
        .then_call("c", json!({}));
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(
            agent("a")
                .tool(count)
                .tool(tool.idempotent())
                .max_steps(3)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask_kim(&t, "a")).await.unwrap();
    // Two steps on a; the third's tool is held when a dies.
    killed_and_taken(&h, &hold).await;
    hold.release();
    let error = failure(&run.wait().await.unwrap());
    assert_eq!(error.code(), ErrorCode::TooManySteps);
    assert_eq!(
        model.requests().len(),
        3,
        "one more step after the takeover, then the limit"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn compaction_follows_the_providers_reported_count() {
    let reported = Usage::new(5_000, 1);
    let (tool, _) = counting("t");
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .then(Reply::call("t", json!({})).usage(reported))
        .then_text("summary")
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(tool)
                .context_policy(
                    ContextPolicy::new()
                        .compaction(Compaction::auto().keep_recent(1))
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let short: Vec<Message> = (1..=6).map(|i| said("kim", &format!("m{i}"))).collect();
    h.a().engine.append(&t, short).await.unwrap();
    ran(&h, ask(&t, "a").requested_by(kim())).await;
    assert!(
        model.requests()[1]
            .instructions()
            .starts_with("Summarize the conversation"),
        "the reported 5,000 tokens trigger it; the engine's count of a few short messages would not"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_run_fails_if_it_asks_the_model_once_too_often() {
    let (tool, _) = counting("t");
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let error = failure(&ran(&h, ask_kim(&t, "a")).await);
    assert_eq!(error.code(), ErrorCode::ModelFailed);
    assert_eq!(
        model.overdrawn(),
        1,
        "counted, and the harness would fail the test for it"
    );
    h.overdrawn_ok();
}

// ---- Requester display names ----

crate::both!(an_interrupt_and_its_card_carry_the_requesters_name);
async fn an_interrupt_and_its_card_carry_the_requesters_name(backend: Backend) {
    let minsu = Author::user("1").name("Minsu");
    let named = |author: Option<&Author>| author.and_then(Author::display_name).map(str::to_owned);
    // The question's body, the interrupt and the posted card; and what a tool sees.
    let (mail, _) = support::tools::send_mail();
    let (reader, seen) = reading_cx("look", schema(&[]));
    let model = ScriptedProvider::new()
        .then(
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false}))
                .and_call("look", json!({}))
                .and_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"})),
        )
        .then_text("보냈습니다");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(ask_user())
                .tool(reader)
                .tool(mail)
                .build()
                .unwrap(),
        ),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = ran(&h, ask(&t, "a").requested_by(minsu.clone())).await;
    let asks = interrupts(&result);
    assert_eq!(
        named(asks[0].requested_by.as_ref()).as_deref(),
        Some("Minsu")
    );
    for question in h.questions(&t).await {
        assert_eq!(
            named(question.body.requested_by.as_ref()).as_deref(),
            Some("Minsu"),
            "{}",
            question.question_id
        );
    }
    let cards = payloads(&h.events(&t).await, "QUESTION_CARD");
    assert_ne!(cards.len(), 0);
    assert!(
        cards
            .iter()
            .all(|card| card["question"]["requested_by"]["name"] == "Minsu"),
        "{cards:?}"
    );
    assert_eq!(
        named(seen.lock().unwrap()[0].requested_by.as_ref()).as_deref(),
        Some("Minsu")
    );
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(model.remaining(), 0);

    // The retry question of a call that run made, asked by a later run of another person.
    let hold = Hold::new();
    let (tool, _) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let Some(h) = Setup::new(2)
        .settings(|settings| settings.max_attempts = 1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()))
        .on(backend)
        .await
    else {
        return;
    };
    h.advance(Duration::from_secs(16));
    let asks = interrupts(&ran(&h, ask(&t, "a").requested_by(minsu.clone())).await);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu)
        .await
        .unwrap();
    killed_and_taken(&h, &hold).await;
    assert_eq!(
        failure(&carrier.wait().await.unwrap()).code(),
        ErrorCode::TooManyAttempts
    );
    hold.release();
    let later = h
        .b()
        .engine
        .run(ask(&t, "a").requested_by(Author::user("2").name("Jiyoung")))
        .await
        .unwrap();
    let retry = interrupts(&later.wait().await.unwrap()).remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_eq!(named(retry.requested_by.as_ref()).as_deref(), Some("Minsu"));
    assert_eq!(model.remaining(), 0);
}
