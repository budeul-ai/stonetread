//! The lost-reply read-backs of phase 3 (its 2.5 rule 4) with their phase 4 callers: each
//! fenced write the agent loop makes commits and loses its reply once; the run goes on as if
//! the reply had come, and nothing is written twice.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use serde_json::json;
use stonetread_core::{
    Compaction, ContextPolicy, Message, ModelCallPurpose, ModelSpec, Outcome, Role, SummaryPolicy,
    ThreadId, ToolCallStatus, tools::ask_user,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::counting;
use support::*;

async fn lost_once(
    method: &'static str,
    model: &ScriptedProvider,
    agent: stonetread_core::Agent,
) -> (Harness, ThreadId, stonetread_core::RunResult) {
    let h = Harness::agents(1, Parts::new(model).agent(agent)).await;
    let t = thread("t");
    h.a().store.fault_next(method, Fault::AfterCommit);
    let result = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "해 줘")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (h, t, result)
}

#[tokio::test]
async fn a_lost_reply_on_prepare_reads_the_first_boundary_back() {
    let model = ScriptedProvider::new().then_text("ok");
    let (h, t, result) = lost_once("prepare_run", &model, agent("a").build().unwrap()).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(mentions(&model.requests()[0], "해 줘"));
    assert_eq!(
        h.run(&h.runs(&t).await[0].run_ref())
            .await
            .agent_snapshot
            .unwrap()
            .key
            .as_str(),
        "a"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_lost_reply_on_a_result_writes_it_once() {
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let (h, t, result) = lost_once(
        "update_tool_calls",
        &model,
        agent("a").tool(tool).build().unwrap(),
    )
    .await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(count.get(), 1);
    let call = calls_named(&h, &t, "count").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let tool_messages = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == Role::Tool)
        .count();
    assert_eq!(tool_messages, 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_lost_reply_on_a_posted_question_posts_it_once() {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "어느 쪽?", "wait": false}))
        .then_text("물어 두었습니다");
    let (h, t, result) = lost_once(
        "post_question",
        &model,
        agent("a").tool(ask_user()).build().unwrap(),
    )
    .await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(h.questions(&t).await.len(), 1);
    let cards = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.role == Role::Activity)
        .count();
    assert_eq!(cards, 1);
    assert_eq!(model.remaining(), 0);
}

fn compacting() -> ContextPolicy {
    ContextPolicy::new()
        .compaction(Compaction::auto())
        .run_summary(SummaryPolicy::cut())
}

async fn long_thread(
    method: &'static str,
    model: &ScriptedProvider,
) -> (Harness, ThreadId, stonetread_core::RunResult) {
    let h = Harness::agents(
        1,
        Parts::new(model).agent(agent("a").context_policy(compacting()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let messages: Vec<Message> = (1..=30).map(|i| said("minsu", &format!("m{i}"))).collect();
    h.a().engine.append(&t, messages).await.unwrap();
    h.a().store.fault_next(method, Fault::AfterCommit);
    let result = h
        .a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (h, t, result)
}

#[tokio::test]
async fn a_lost_reply_on_a_compactions_row_and_summary_writes_each_once() {
    for method in ["start_model_call", "save_compaction"] {
        let model = ScriptedProvider::new()
            .spec(ModelSpec::new().context_window(50))
            .then_text("S")
            .then_text("done");
        let (h, t, result) = long_thread(method, &model).await;
        assert_eq!(result.outcome, Outcome::Succeeded, "{method}");
        let run = h.runs(&t).await.remove(0).run_ref();
        let rows: Vec<_> = h
            .base
            .model_calls(&run)
            .await
            .unwrap()
            .into_iter()
            .filter(|call| call.purpose == ModelCallPurpose::Compaction)
            .collect();
        assert_eq!(rows.len(), 1, "{method}");
        assert!(rows[0].finished_at.is_some());
        assert_eq!(
            h.base
                .latest_compaction(&t, &"a".into())
                .await
                .unwrap()
                .unwrap()
                .summary,
            "S"
        );
        assert_eq!(model.remaining(), 0);
    }
}

#[tokio::test]
async fn a_lost_reply_on_a_failed_compactions_finish_finishes_it_once() {
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(50))
        .then(Reply::text("S").fails_after(1, model_down()))
        .then_text("done");
    let (h, t, result) = long_thread("finish_model_call", &model).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let run = h.runs(&t).await.remove(0).run_ref();
    let rows: Vec<_> = h
        .base
        .model_calls(&run)
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.purpose == ModelCallPurpose::Compaction)
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].finished_at.is_some() && rows[0].usage_estimated);
    assert_eq!(model.remaining(), 0);
}
