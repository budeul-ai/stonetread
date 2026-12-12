//! Group 4.2: steps and what each step reads.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::collections::HashSet;

use serde_json::json;
use stonetread_core::{
    Answer, ChatMessage, ErrorCode, ModelCallPurpose, Outcome, QuestionId, Role, RunStatus,
    ToolCallStatus, Usage, tools::ask_user,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::tools::{counting, held};
use support::*;

const PAST_THE_LEASE: std::time::Duration = std::time::Duration::from_secs(17);

#[tokio::test]
async fn a_text_reply_ends_the_run_succeeded() {
    let model = ScriptedProvider::new().then_text("hello");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "hi")))
        .await
        .unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "hello");
    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].messages(),
        &[ChatMessage::user("[user:minsu] hi")][..]
    );
    let stored = h.messages(&t).await;
    let answer = stored.last().unwrap();
    assert_eq!(answer.message.role, Role::Assistant);
    assert_eq!(answer.message.author.as_ref().unwrap().id(), "a");
    assert_eq!(model.remaining(), 0);
}

crate::both!(refused_writes_keep_model_usage_without_replaying_output);
/// A refused write keeps its fence. The failure finish must still account for the call.
async fn refused_writes_keep_model_usage_without_replaying_output(backend: Backend) {
    for method in ["write_step", "finish_run"] {
        let usage = Usage::new(17, 3);
        let model = ScriptedProvider::new().then(Reply::text("discarded").usage(usage));
        let parts = Parts::new(&model).agent(agent("a").build().unwrap());
        let Some(h) = Harness::agents_on(backend, 1, parts).await else {
            return;
        };
        h.a()
            .store
            .fault_next(method, Fault::Refuse(ErrorCode::InvalidArgument));
        let t = thread("t");
        let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
        let result = handle.wait().await.unwrap();
        assert_eq!(failure(&result).code(), ErrorCode::Internal);
        let calls = h.base.model_calls(&handle.run_ref()).await.unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].finished_at.is_some());
        assert_eq!(calls[0].usage, usage);
        assert!(!calls[0].usage_estimated);
        assert_eq!(result.usage, usage);
        assert_eq!(h.run(&handle.run_ref()).await.totals.unwrap().steps, 1);
        let messages = h.messages(&t).await;
        if method == "write_step" {
            assert_empty(&messages);
        } else {
            assert_eq!(
                messages.len(),
                1,
                "the already committed step is not repeated"
            );
        }
        assert_eq!(h.a().store.count("write_step"), 1);
        model.assert_done();
    }
}

crate::both!(a_refused_event_batch_keeps_usage_without_replaying_the_stream);
async fn a_refused_event_batch_keeps_usage_without_replaying_the_stream(backend: Backend) {
    let usage = Usage::new(17, 3);
    for reported in [true, false] {
        let pause = Pause::new();
        // Usage is event 64, where the stream waits for room in the writer.
        let reply = Reply::text("x".repeat(63)).in_pieces(1);
        let reply = if reported {
            reply.usage(usage).pause_after(64, pause.clone())
        } else {
            reply.without_usage().pause_after(63, pause.clone())
        };
        let model = ScriptedProvider::new().then(reply);
        let parts = Parts::new(&model).agent(agent("a").build().unwrap());
        let Some(h) = Harness::agents_on(backend, 1, parts).await else {
            return;
        };
        let t = thread("t");
        let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
        pause.entered().await;
        // Refuse both the batch and the single-run retry.
        for _ in 0..2 {
            h.a()
                .store
                .fault_next("flush_events", Fault::Refuse(ErrorCode::InvalidArgument));
        }
        h.a().tick_flush().await;
        let result = tokio::time::timeout(PATIENCE, handle.wait())
            .await
            .unwrap()
            .unwrap();
        pause.release();
        assert_eq!(failure(&result).code(), ErrorCode::Internal);
        let calls = h.base.model_calls(&handle.run_ref()).await.unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].finished_at.is_some());
        assert!(calls[0].detail.is_none());
        assert_eq!(calls[0].usage, result.usage);
        assert_eq!(calls[0].usage_estimated, !reported);
        if reported {
            assert_eq!(result.usage, usage);
        } else {
            assert!(result.usage.input_tokens > 0 && result.usage.output_tokens > 0);
        }
        assert_empty(&h.messages(&t).await);
        assert_empty(&payloads(&h.events(&t).await, "TEXT_DELTA"));
    }
}

#[tokio::test]
async fn a_tool_call_runs_and_the_next_step_reads_its_result() {
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_text("done");
    let (tool, count) = counting("count");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "count")))
        .await
        .unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(count.get(), 1);
    let calls = h.calls(&t).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Succeeded);
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let second = requests[1].messages();
    assert!(
        matches!(&second[1], ChatMessage::Assistant { tool_calls, .. } if tool_calls.len() == 1)
    );
    assert_eq!(
        second[2],
        ChatMessage::tool(calls[0].tool_call_id.to_string(), "ok")
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_reads_the_thread_as_it_was_when_it_started() {
    let pause = Pause::new();
    let (tool, _) = counting("count");
    let model = ScriptedProvider::new()
        .then(Reply::call("count", json!({})).pause_after(0, pause.clone()))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    pause.entered().await;
    h.a()
        .engine
        .append(&t, vec![said("sujin", "m2")])
        .await
        .unwrap();
    pause.release();
    handle.wait().await.unwrap();
    let requests = model.requests();
    assert!(mentions(&requests[0], "m1"));
    assert!(!mentions(&requests[0], "m2"));
    assert!(!mentions(&requests[1], "m2"), "no input for this run");
    assert_eq!(model.remaining(), 0);
}

/// A run of `a` for minsu with m1, waiting at the first held tool.
async fn held_run(
    h: &Harness,
    t: &stonetread_core::ExecutionScope,
    hold: &support::Hold,
) -> stonetread_engine::RunHandle {
    let handle = h
        .a()
        .engine
        .run(
            ask(t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.entered().await;
    handle
}

#[tokio::test]
async fn the_same_persons_message_is_read_at_the_next_step() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let first = held_run(&h, &t, &hold).await;
    let second = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    first.wait().await.unwrap();
    let requests = model.requests();
    assert!(!mentions(&requests[0], "m2"));
    assert!(mentions(&requests[1], "m2"));
    assert_eq!(h.run(&second.run_ref()).await.status, RunStatus::Merged);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_raised_boundary_also_shows_what_others_wrote_meanwhile() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let first = held_run(&h, &t, &hold).await;
    h.a()
        .engine
        .append(&t, vec![said("sujin", "m3")])
        .await
        .unwrap();
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    first.wait().await.unwrap();
    let requests = model.requests();
    assert!(mentions(&requests[1], "m3"));
    assert!(mentions(&requests[1], "m2"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn with_read_messages_while_running_off_the_same_persons_message_waits_for_the_next_run() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then_text("done")
        .then_text("read m2");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(tool)
                .read_messages_while_running(false)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let first = held_run(&h, &t, &hold).await;
    let second = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    first.wait().await.unwrap();
    let result = second.wait().await.unwrap();
    assert_eq!(result.text(), "read m2");
    let requests = model.requests();
    assert!(!mentions(&requests[1], "m2"));
    assert!(mentions(&requests[2], "m2"));
    assert_ne!(
        h.run(&second.run_ref()).await.status,
        RunStatus::Merged,
        "the queued run is not merged"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn with_it_off_an_answer_is_still_read_at_the_next_step() {
    let hold = support::Hold::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then(
            Reply::call(
                "ask_user",
                json!({"question": "스테이징부터 할까요?", "wait": false}),
            )
            .and_call("work", json!({})),
        )
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(tool)
                .tool(ask_user())
                .read_messages_while_running(false)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let first = held_run(&h, &t, &hold).await;
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(
                QuestionId::posted(&call.tool_call_id, 1),
                json!("스테이징부터"),
            )],
            &person("minsu"),
        )
        .await
        .unwrap();
    hold.release();
    first.wait().await.unwrap();
    assert!(mentions(&model.requests()[1], "스테이징부터"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn max_steps_ends_the_run_with_too_many_steps() {
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_call("count", json!({}));
    let (tool, _) = counting("count");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).max_steps(2).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(failure(&result).code(), ErrorCode::TooManySteps);
    assert_eq!(model.requests().len(), 2);
    assert_eq!(h.run(&handle.run_ref()).await.status, RunStatus::Failed);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_message_that_arrives_during_the_last_answer_is_not_lost() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("final").pause_after(1, pause.clone()))
        .then_text("read m2");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    pause.entered().await;
    let second = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    pause.release();
    assert_eq!(first.wait().await.unwrap().text(), "final");
    assert_eq!(second.wait().await.unwrap().text(), "read m2");
    assert!(mentions(&model.requests()[1], "m2"));
    assert_eq!(model.remaining(), 0);
}

/// `a` asks without waiting, then pauses in its last answer; minsu answers meanwhile.
async fn answered_during_the_last_answer(
    last: Reply,
    then: &str,
) -> (Harness, ScriptedProvider, stonetread_engine::RunHandle) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "어느 쪽?", "wait": false}))
        .then(last.pause_after(1, pause.clone()))
        .then_text(then);
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m1"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    pause.entered().await;
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(
                QuestionId::posted(&call.tool_call_id, 1),
                json!("왼쪽"),
            )],
            &person("minsu"),
        )
        .await
        .unwrap();
    pause.release();
    (h, model, first)
}

#[tokio::test]
async fn an_answer_that_arrives_during_the_last_answer_gets_a_reader() {
    let (h, model, first) = answered_during_the_last_answer(Reply::text("final"), "read").await;
    assert_eq!(first.wait().await.unwrap().text(), "final");
    let t = thread("t");
    support::wait_until("the reader to finish", || {
        let h = &h;
        let t = t.clone();
        async move {
            let runs = h.runs(&t).await;
            runs.len() == 2 && runs.iter().all(|run| run.status == RunStatus::Succeeded)
        }
    })
    .await;
    let reader = h
        .runs(&t)
        .await
        .into_iter()
        .find(|run| run.run_id != first.run_ref().run_id)
        .unwrap();
    assert_eq!(reader.continues, Some(first.run_ref().run_id));
    assert!(mentions(&model.requests()[2], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_run_that_fails_after_an_answer_arrived_queues_no_reader() {
    let (h, model, first) = answered_during_the_last_answer(
        Reply::text("final").fails_after(1, model_down()),
        "read it",
    )
    .await;
    let result = first.wait().await.unwrap();
    assert_eq!(failure(&result).code(), ErrorCode::ModelFailed);
    let t = thread("t");
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), 1, "no reader is queued");
    let next = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "next"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    next.wait().await.unwrap();
    assert!(mentions(&model.requests()[2], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn every_step_records_its_boundary() {
    let (one, two) = (support::Hold::new(), support::Hold::new());
    let (first_tool, _) = held("one", &one);
    let (second_tool, _) = held("two", &two);
    let model = ScriptedProvider::new()
        .then_call("one", json!({}))
        .then_call("two", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(first_tool)
                .tool(second_tool)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let run = held_run(&h, &t, &one).await;
    let more = |text: &'static str| {
        h.a().engine.run(
            ask(&t, "a")
                .message(said("minsu", text))
                .requested_by(person("minsu")),
        )
    };
    more("m2").await.unwrap();
    one.release();
    two.entered().await;
    more("m3").await.unwrap();
    two.release();
    run.wait().await.unwrap();
    let calls = h.base.model_calls(&run.run_ref()).await.unwrap();
    let steps: Vec<u64> = calls
        .iter()
        .filter(|call| call.purpose == ModelCallPurpose::Step)
        .map(|call| call.input_through_seq.unwrap())
        .collect();
    assert_eq!(steps.len(), 3);
    assert!(steps[0] < steps[1] && steps[1] < steps[2], "{steps:?}");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_mid_run_input_example_orders_the_results_before_the_answer() {
    let hold = support::Hold::new();
    let (build, _) = held("build", &hold);
    let (deploy, _) = counting("deploy");
    let model = ScriptedProvider::new()
        .then(
            Reply::call(
                "ask_user",
                json!({"question": "스테이징부터 할까요?", "wait": false}),
            )
            .and_call("build", json!({})),
        )
        .then_call("deploy", json!({"target": "staging"}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("x")
                .tool(build)
                .tool(deploy)
                .tool(ask_user())
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(
            ask(&t, "x")
                .message(said("kim", "릴리스 준비해서 배포해 줘"))
                .requested_by(person("kim")),
        )
        .await
        .unwrap();
    hold.entered().await;
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(
                QuestionId::posted(&call.tool_call_id, 1),
                json!("스테이징부터"),
            )],
            &person("kim"),
        )
        .await
        .unwrap();
    hold.release();
    run.wait().await.unwrap();
    let step2 = &model.requests()[1];
    let shape: Vec<&str> = step2
        .messages()
        .iter()
        .map(|message| match message {
            ChatMessage::User { .. } => "user",
            ChatMessage::Assistant { .. } => "assistant",
            ChatMessage::Tool { .. } => "tool",
            ChatMessage::System { .. } => "system",
        })
        .collect();
    assert_eq!(shape, ["user", "assistant", "tool", "tool", "user"]);
    assert!(step2.messages()[4].text().contains("스테이징부터"));
    assert!(step2.messages()[4].text().contains("(answering"));
    assert_eq!(model.remaining(), 0);
}

crate::both!(context_reads_only_new_rows_and_rebuilds_once_on_takeover);
async fn context_reads_only_new_rows_and_rebuilds_once_on_takeover(backend: Backend) {
    let pause = Pause::new();
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_call("count", json!({}))
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    h.a()
        .engine
        .append(
            &t,
            vec![said("other", "private").for_agent("b").visible(false)],
        )
        .await
        .unwrap();
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "start")))
        .await
        .unwrap();
    pause.entered().await;
    let rows = h.messages(&t).await;
    assert_eq!(rows.len(), 6);
    assert_eq!(
        h.a().store.context_reads(),
        [(0, 1), (rows[1].seq, 2), (rows[3].seq, 2)]
    );
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    assert_eq!(h.b().store.context_reads(), [(0, 5)]);
    assert_eq!(count.get(), 2);
    let requests = model.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2].request, requests[3].request);
    assert!(!mentions(&requests[3], "private"));
    model.assert_done();
}

crate::both!(a_taken_over_run_builds_the_same_request);
async fn a_taken_over_run_builds_the_same_request(backend: Backend) {
    let hold = support::Hold::new();
    let pause = Pause::new();
    let (tool, _) = held("work", &hold);
    let model = ScriptedProvider::new()
        .then_call("work", json!({}))
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let run = held_run(&h, &t, &hold).await;
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "m2"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    hold.release();
    pause.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].request, requests[1].request);
    assert!(mentions(&requests[2], "m2"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_framework_makes_its_own_tool_call_keys() {
    let (tool, count) = counting("count");
    let model = ScriptedProvider::new()
        .then_call("count", json!({}))
        .then_call("count", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let keys: HashSet<_> = h
        .calls(&t)
        .await
        .into_iter()
        .map(|call| call.tool_call_id)
        .collect();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|key| key.as_str() != "call_0"));
    assert_eq!(count.get(), 2);
    assert_eq!(model.remaining(), 0);
}

/// F6: a model's pieces of one step are stored as one event per message (or tool call).
#[tokio::test]
async fn a_models_pieces_of_one_step_are_one_event_each() {
    let (count, _) = counting("count");
    let said_text = "안녕하세요, 세어 볼게요 👍";
    let model = ScriptedProvider::new()
        .then(
            Reply::text(said_text)
                .reasoning("먼저 생각한다")
                .and_call("count", json!({"n": 1}))
                .in_pieces(1),
        )
        .then_text("끝");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(count).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("minsu", "세어 줘")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    let answer = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| {
            stored.message.role == Role::Assistant && !stored.message.tool_calls.is_empty()
        })
        .unwrap();
    let call = answer.message.tool_calls[0].id.to_string();
    let events = h.events(&t).await;
    let of = |kind: &str, key: &str, id: &str| -> Vec<String> {
        payloads(&events, kind)
            .into_iter()
            .filter(|payload| payload[key] == id)
            .map(|payload| payload["delta"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        of("TEXT_DELTA", "message", answer.message.id.as_str()),
        [said_text]
    );
    assert_eq!(answer.message.content, said_text);
    assert_eq!(payloads(&events, "REASONING_DELTA").len(), 1);
    assert_eq!(of("TOOL_CALL_ARGS", "call", &call), [r#"{"n":1}"#]);
    assert_eq!(model.remaining(), 0);
}
