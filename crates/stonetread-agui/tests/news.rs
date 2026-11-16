//! Group C (brief 3.4): news outside a run, each row of output.md "run이 아닌 소식" with and
//! without a run, written by hand through the store with the translator's plans. (c2 runs two
//! pods on MySQL: part 2.)
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_agui::read_request;
use stonetread_core::{
    Answer, ClientToolResult, Message, NewQuestion, QuestionId, QuestionKind, RunStatus, RunsOn,
    Subscribe, ThreadInput,
};
use support::{
    Backend, Log, approval, call, calling, check, client, digest, subscriptions, text, until,
};

/// The events written after `seq`, as JSON.
async fn written_after(log: &Log, seq: u64) -> Vec<Value> {
    log.store
        .events(&log.thread, seq, None, 1_000)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.payload)
        .collect()
}

fn types(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect()
}

/// Run `run_id` of `agent` asks for an approval of `call_id` and ends interrupted.
async fn waits(log: &Log, run_id: &str, agent: &str, call_id: &str, question: NewQuestion) {
    let mut run = log.start(run_id, agent).await;
    let message_id = format!("m-{call_id}");
    let (message, new) = calling(
        &message_id,
        "",
        call_id,
        "delete_file",
        "{}",
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call(call_id, "delete_file", &message_id, &["{}"]),
    )
    .await;
    log.finish(run, RunStatus::Interrupted, vec![question])
        .await;
}

async fn c1_a_persons_message_without_a_run_is_a_wrapping_run(backend: Backend) {
    let log = backend.log().await;
    log.person("u9", "내일 회의 몇 시지?", "user:2").await;
    let events = written_after(&log, 0).await;
    assert_eq!(types(&events), ["RUN_STARTED", "RUN_FINISHED"]);
    assert!(events[0]["runId"].as_str().unwrap().starts_with("news "));
    assert_eq!(
        events[0]["input"]["messages"],
        json!([{
            "id": "u9", "role": "user", "content": "내일 회의 몇 시지?",
            "metadata": { "stonetread": { "author": "user:2", "messageSeq": 1 } },
        }])
    );
    assert_eq!(events[1]["outcome"], json!({ "type": "success" }));
}

async fn c3_a_blocking_answer_without_a_run_finishes_with_the_interrupts_left(backend: Backend) {
    let log = backend.log().await;
    waits(&log, "r1", "x", "c1", approval("c1", "delete_file")).await;
    waits(&log, "r2", "y", "c2", approval("c2", "delete_file")).await;
    let before = log.head().await;
    log.answer(vec![Answer::approve("c1")], "user:1").await;
    let middle = log.head().await;
    log.answer(vec![Answer::approve("c2")], "user:1").await;
    let first = written_after(&log, before).await;
    assert_eq!(types(&first[..2]), ["RUN_STARTED", "RUN_FINISHED"]);
    assert_eq!(first[1]["outcome"]["interrupts"][0]["id"], "c2");
    let second = written_after(&log, middle).await;
    assert_eq!(second[1]["outcome"], json!({ "type": "success" }));
}

async fn c4_a_blocking_answer_during_a_run_is_custom_stonetread_interrupts(backend: Backend) {
    let log = backend.log().await;
    waits(&log, "r1", "x", "c1", approval("c1", "delete_file")).await;
    waits(&log, "r2", "x2", "c2", approval("c2", "delete_file")).await;
    let mut y = log.start("r3", "y").await;
    log.emit(&mut y, &text("m3", &["y here"])).await;
    let before = log.head().await;
    log.answer(vec![Answer::approve("c1")], "user:1").await;
    let events = written_after(&log, before).await;
    assert_eq!(types(&events), ["CUSTOM"]);
    assert_eq!(events[0]["name"], "stonetread.interrupts");
    let left: Vec<&str> = events[0]["value"]["interrupts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["c2"]);
    let stored = log
        .store
        .events(&log.thread, before, None, 10)
        .await
        .unwrap();
    assert_eq!(
        stored[0]
            .run_id
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r3"),
        "written with the running run's id"
    );
}

/// Run r1 of `planner` posts card q2; `finish` says whether r1 ends.
async fn card(log: &Log, finish: bool) -> Option<support::Running> {
    log.person("u1", "plan my week", "user:1").await;
    let mut run = log.start("r1", "planner").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    if finish {
        log.finish(run, RunStatus::Succeeded, vec![]).await;
        None
    } else {
        Some(run)
    }
}

fn card_answer() -> Message {
    let mut answer = Message::user("Tue").id("u2");
    answer.question_id = Some(QuestionId::from("q2"));
    answer
}

async fn c5_an_answer_to_a_card_without_a_run_carries_the_message_and_the_card(backend: Backend) {
    let log = backend.log().await;
    card(&log, true).await;
    let before = log.head().await;
    log.person_message(card_answer(), "user:1").await;
    let events = written_after(&log, before).await;
    assert_eq!(
        types(&events),
        ["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
    );
    assert_eq!(
        events[0]["input"]["messages"][0]["metadata"]["stonetread"]["questionId"],
        "q2"
    );
    assert_eq!(events[1]["messageId"], "card-q2");
    assert_eq!(events[1]["content"]["status"], "answered");
    assert_eq!(
        events[1]["content"]["answeredBy"],
        json!({ "id": "user:1" })
    );
}

async fn c6_an_answer_to_a_card_during_a_run_is_custom_and_the_card(backend: Backend) {
    let log = backend.log().await;
    let _run = card(&log, false).await;
    let before = log.head().await;
    log.person_message(card_answer(), "user:1").await;
    let events = written_after(&log, before).await;
    assert_eq!(types(&events), ["CUSTOM", "ACTIVITY_SNAPSHOT"]);
    assert_eq!(events[0]["name"], "stonetread.message");
    assert_eq!(events[1]["content"]["status"], "answered");
}

async fn c7_an_expired_card_is_replaced(backend: Backend) {
    for running in [false, true] {
        let log = backend.log().await;
        let _run = card(&log, !running).await;
        let before = log.head().await;
        log.expire("q2").await;
        let events = written_after(&log, before).await;
        let expected: &[&str] = if running {
            &["ACTIVITY_SNAPSHOT"]
        } else {
            &["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
        };
        assert_eq!(types(&events), expected, "running: {running}");
        let card = events
            .iter()
            .find(|event| event["type"] == "ACTIVITY_SNAPSHOT")
            .unwrap();
        assert_eq!(card["content"]["status"], "expired");
    }
}

async fn c8_an_expired_approval_closes_the_interrupt(backend: Backend) {
    for running in [false, true] {
        let log = backend.log().await;
        let expiring = NewQuestion {
            expires_in: Some(Duration::from_secs(600)),
            ..approval("c1", "delete_file")
        };
        waits(&log, "r1", "x", "c1", expiring).await;
        let _y = if running {
            let mut y = log.start("r2", "y").await;
            log.emit(&mut y, &text("m2", &["y here"])).await;
            Some(y)
        } else {
            None
        };
        let before = log.head().await;
        log.expire("c1").await;
        let events = written_after(&log, before).await;
        if running {
            assert_eq!(types(&events), ["CUSTOM"]);
            assert_eq!(events[0]["value"], json!({ "interrupts": [] }));
        } else {
            assert_eq!(types(&events), ["RUN_STARTED", "RUN_FINISHED"]);
            assert_eq!(events[1]["outcome"], json!({ "type": "success" }));
        }
    }
}

async fn c9_a_stop_closes_questions_on_the_wire(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut x = log.start("r1", "x").await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "delete_file", "m1", &["{}"]),
    )
    .await;
    log.post_card(&mut x, "q2", "Which day?", &["Mon"]).await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    let before = log.head().await;
    log.cancel_thread().await;
    let events = written_after(&log, before).await;
    assert_eq!(
        types(&events),
        ["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
    );
    assert_eq!(events[1]["content"]["status"], "cancelled");
    assert_eq!(
        events[2]["outcome"],
        json!({ "type": "success" }),
        "no interrupt is left"
    );
}

/// Run r1 calls the client tool c5 and ends; the call waits for the client.
async fn client_call(log: &Log) -> Option<support::Running> {
    log.person("u1", "pick a date", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let (message, new) = calling("m1", "", "c5", "pick_date", "{}", RunsOn::Client);
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call("c5", "pick_date", "m1", &["{}"]),
    )
    .await;
    let question = NewQuestion {
        question_id: "c5".into(),
        kind: QuestionKind::ClientTool,
        gates_call: false,
        ..approval("c5", "pick_date")
    };
    log.finish(run, RunStatus::Succeeded, vec![question]).await;
    None
}

fn result(message_id: &str) -> ThreadInput {
    let mut input = ThreadInput::new("t-1");
    let mut result = ClientToolResult::new("c5", r#"{"date":"Mon"}"#);
    result.message_id = Some(message_id.into());
    input.tool_results = vec![result];
    input
}

async fn c10_a_client_tool_result_reaches_other_screens(backend: Backend) {
    for running in [false, true] {
        let log = backend.log().await;
        client_call(&log).await;
        let _y = if running {
            Some(log.start("r2", "y").await)
        } else {
            None
        };
        let before = log.head().await;
        log.input(result("tm-1")).await;
        let events = written_after(&log, before).await;
        if running {
            assert_eq!(types(&events), ["CUSTOM"]);
            assert_eq!(events[0]["value"]["id"], "tm-1");
            assert_eq!(events[0]["value"]["role"], "tool");
        } else {
            assert_eq!(types(&events), ["RUN_STARTED", "RUN_FINISHED"]);
            assert_eq!(events[0]["input"]["messages"][0]["id"], "tm-1");
            assert_eq!(events[0]["input"]["messages"][0]["toolCallId"], "c5");
        }
    }
}

async fn c11_an_expired_client_tool_call_writes_no_event(backend: Backend) {
    let log = backend.log().await;
    client_call(&log).await;
    let before = log.head().await;
    log.expire("c5").await;
    assert_eq!(log.head().await, before);
}

async fn c12_one_receive_with_messages_and_answers_is_one_wrapping_run(backend: Backend) {
    let log = backend.log().await;
    card(&log, true).await;
    waits(&log, "r2", "x", "c1", approval("c1", "delete_file")).await;
    waits(&log, "r3", "y", "c2", approval("c2", "delete_file")).await;
    let before = log.head().await;
    let mut input = ThreadInput::new("t-1");
    input.by = Some("user:1".into());
    input.answers = vec![Answer::approve("c1")];
    input.messages = vec![
        card_answer().author("user:1"),
        Message::user("thanks").id("u3").author("user:1"),
    ];
    log.input(input).await;
    let events = written_after(&log, before).await;
    assert_eq!(
        types(&events),
        ["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
    );
    let ids: Vec<&str> = events[0]["input"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"u2") && ids.contains(&"u3"));
    assert_eq!(
        events[2]["outcome"]["interrupts"][0]["id"], "c2",
        "what is left open"
    );
}

async fn c13_a_client_tool_result_keeps_the_screens_message_id(backend: Backend) {
    let log = backend.log().await;
    client_call(&log).await;
    let request = stonetread_agui::decode(
        serde_json::to_vec(&json!({
            "threadId": "t-1", "runId": "r-9",
            "messages": [
                { "id": "u1", "role": "user", "content": "pick a date" },
                { "id": "tm-1", "role": "tool", "toolCallId": "c5", "content": "{\"date\":\"Mon\"}" },
            ],
        }))
        .unwrap()
        .as_slice(),
    )
    .unwrap();
    for attempt in 0..2 {
        let read = read_request(log.store.as_ref(), &log.thread, &request)
            .await
            .unwrap();
        if attempt == 1 {
            // The call no longer waits for the client: the echoed tool message is left out
            // (review F17), and the request stores nothing.
            assert_eq!(read.tool_results, []);
            let before = log.head().await;
            let mut input = ThreadInput::new("t-1");
            input.by = Some("user:1".into());
            input.messages = read.messages;
            // As `receive` does: the request's tools, given even when empty (ruling D1b).
            input.client_tools = Some(read.client_tools);
            log.input(input).await;
            assert_eq!(written_after(&log, before).await, Vec::<Value>::new());
            continue;
        }
        assert_eq!(
            read.tool_results[0]
                .message_id
                .as_ref()
                .map(stonetread_core::MessageId::as_str),
            Some("tm-1")
        );
        let before = log.head().await;
        let mut input = ThreadInput::new("t-1");
        input.by = Some("user:1".into());
        input.tool_results = read.tool_results;
        input.messages = read.messages;
        input.client_tools = Some(read.client_tools);
        log.input(input).await;
        let events = written_after(&log, before).await;
        assert_eq!(
            events[0]["input"]["messages"][0]["id"], "tm-1",
            "the news carries tm-1"
        );
    }
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    let held = client(&[], &support::events(&frames));
    let ids: Vec<&str> = held.messages().iter().map(|m| m.id().as_str()).collect();
    assert_eq!(ids, ["u1", "m1", "tm-1"], "tm-1 once, after its call");
    assert_eq!(digest(held.messages())["tm-1"], r#"tool:{"date":"Mon"}"#);
    check(&[], &support::events(&frames), false);
}

on_both_stores!(
    c1_a_persons_message_without_a_run_is_a_wrapping_run,
    c3_a_blocking_answer_without_a_run_finishes_with_the_interrupts_left,
    c4_a_blocking_answer_during_a_run_is_custom_stonetread_interrupts,
    c5_an_answer_to_a_card_without_a_run_carries_the_message_and_the_card,
    c6_an_answer_to_a_card_during_a_run_is_custom_and_the_card,
    c7_an_expired_card_is_replaced,
    c8_an_expired_approval_closes_the_interrupt,
    c9_a_stop_closes_questions_on_the_wire,
    c10_a_client_tool_result_reaches_other_screens,
    c11_an_expired_client_tool_call_writes_no_event,
    c12_one_receive_with_messages_and_answers_is_one_wrapping_run,
    c13_a_client_tool_result_keeps_the_screens_message_id,
);
