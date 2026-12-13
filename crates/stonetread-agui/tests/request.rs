//! Group E: decoding and reading a request.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

mod support;

use axum::body::Body;
use axum::extract::FromRequest;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use stonetread_agui::{Input, ReadRequest, RunAgentInput, decode, read_request, read_submission};
use stonetread_core::{
    Answer, ClientToolResult, ErrorCode, Message, NewQuestion, QuestionBody, QuestionKind,
    Remember, RunStatus, RunsOn, ToolSpec,
};
use support::{Backend, Log, approval, calling};

/// R1's body: the whole message list as the TS `HttpAgent` sends it, a resume
/// with `remember`, `forwardedProps: null`, unknown fields.
fn r1_body() -> Value {
    json!({
        "threadId": "t-1", "runId": "r-9", "protocolVersion": "1.0",
        "state": {}, "tools": [{ "name": "pick_date", "description": "Pick a date", "parameters": { "type": "object" } }],
        "context": [], "forwardedProps": null,
        "messages": [
            { "id": "u1", "role": "user", "content": "plan my week", "metadata": { "stonetread": { "author": "user:1", "messageSeq": 1 } } },
            { "id": "m1", "role": "assistant", "toolCalls": [{ "id": "c5", "type": "function", "function": { "name": "pick_date", "arguments": "{}" } }] },
            { "id": "res-5", "role": "tool", "toolCallId": "c5", "content": "{\"date\":\"Mon\"}" },
            { "id": "u2", "role": "user", "content": "Tuesday", "metadata": { "stonetread": { "questionId": "q-2" } }, "extra": 1 },
        ],
        "resume": [{ "interruptId": "q-1", "status": "resolved", "payload": { "approved": true, "remember": "thread" } }],
        "somethingNewer": true,
    })
}

fn request(value: &Value) -> RunAgentInput {
    decode(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn with(messages: Value) -> RunAgentInput {
    request(&json!({ "threadId": "t-1", "runId": "r-9", "messages": messages }))
}

/// A thread where run r-1 asked: a client call (c-client) and three server calls, an approval
/// of c-approve, a retry of c-retry and a gate's input for c-input.
async fn asked(backend: Backend) -> Log {
    let log = backend.log().await;
    let mut run = log.start("r-1", "assistant").await;
    let (mut message, client) = calling("m1", "", "c-client", "pick_date", "{}", RunsOn::Client);
    let mut calls = vec![client];
    for (call, name) in [
        ("c-server", "search"),
        ("c-approve", "send"),
        ("c-retry", "pay"),
        ("c-input", "deploy"),
    ] {
        let (other, new) = calling("m1", "", call, name, "{}", RunsOn::Server);
        message.tool_calls.extend(other.tool_calls);
        calls.push(new);
    }
    log.step(&mut run, vec![message], calls, &[]).await;
    let retry = NewQuestion {
        question_id: "c-retry:retry".into(),
        kind: QuestionKind::Retry,
        ..approval("c-retry", "pay")
    };
    let input = NewQuestion {
        question_id: "c-input".into(),
        kind: QuestionKind::Input,
        body: QuestionBody {
            message: "which environment?".into(),
            ..QuestionBody::default()
        },
        ..approval("c-input", "deploy")
    };
    let client = NewQuestion {
        question_id: "c-client".into(),
        kind: QuestionKind::ClientTool,
        gates_call: false,
        ..approval("c-client", "pick_date")
    };
    log.finish(
        run,
        RunStatus::Interrupted,
        vec![approval("c-approve", "send"), retry, input, client],
    )
    .await;
    log
}

async fn read(log: &Log, input: &RunAgentInput) -> stonetread_core::Result<ReadRequest> {
    read_request(log.store.as_ref(), &log.thread, input).await
}

fn resume(entries: Value) -> RunAgentInput {
    request(&json!({ "threadId": "t-1", "runId": "r-9", "messages": [], "resume": entries }))
}

#[test]
fn e1_decode_reads_what_plain_serde_refuses() {
    let body = serde_json::to_vec(&r1_body()).unwrap();
    assert!(serde_json::from_slice::<RunAgentInput>(&body).is_err());
    let input = decode(&body).unwrap();
    assert_eq!(input.messages.len(), 4);
    assert_eq!(
        input.resume.as_ref().unwrap()[0].payload,
        Some(json!({ "approved": true, "remember": "thread" }))
    );
    let ag_ui::Message::User(answer) = &input.messages[3] else {
        panic!("{:?}", input.messages[3]);
    };
    assert_eq!(
        answer.metadata.as_ref().unwrap()["stonetread"]["questionId"],
        "q-2"
    );
}

#[test]
fn e2_decode_refuses_an_empty_or_malformed_body() {
    for body in ["", "  ", "{"] {
        let error = decode(body.as_bytes()).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{body:?}");
    }
}

#[tokio::test]
async fn e3_the_input_extractor_needs_no_content_type() {
    let body = serde_json::to_vec(&r1_body()).unwrap();
    let plain = Request::builder()
        .method("POST")
        .uri("/")
        .body(Body::from(body))
        .unwrap();
    let Input(input) = Input::from_request(plain, &()).await.unwrap();
    assert_eq!(input.thread_id.as_str(), "t-1");

    let malformed = Request::builder()
        .method("POST")
        .uri("/")
        .body(Body::from("{"))
        .unwrap();
    let response = Input::from_request(malformed, &()).await.unwrap_err();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

async fn e4_user_messages_are_read_with_their_ids(backend: Backend) {
    let log = asked(backend).await;
    let input = with(json!([
        { "id": "u1", "role": "user", "content": "첫째" },
        { "id": "m1", "role": "assistant", "content": "답" },
        { "id": "res-1", "role": "tool", "toolCallId": "c-server", "content": "3 results" },
        { "id": "s1", "role": "system", "content": "지침" },
        { "id": "th1", "role": "reasoning", "content": "생각" },
        { "id": "card-q", "role": "activity", "activityType": "plan", "content": { "n": 1 } },
        { "id": "u2", "role": "user", "content": "둘째" },
    ]));
    let read = read(&log, &input).await.unwrap();
    let people: Vec<(&str, &str)> = read
        .messages
        .iter()
        .map(|message| (message.id.as_str(), message.text()))
        .collect();
    assert_eq!(people, [("u1", "첫째"), ("u2", "둘째")]);
    assert!(
        read.messages
            .iter()
            .all(|message| message.role == stonetread_core::Role::User)
    );
    assert_eq!(read.tool_results, []);
}

async fn e5_content_parts_keep_their_text(backend: Backend) {
    let log = backend.log().await;
    let image = json!({ "type": "image", "source": { "type": "url", "value": "https://example.com/cat.png" } });
    let input = with(json!([
        { "id": "u1", "role": "user", "content": [{ "type": "text", "text": "이게 뭐지?" }, image, { "type": "text", "text": "짧게" }] },
        { "id": "u2", "role": "user", "content": [image] },
    ]));
    let read = read(&log, &input).await.unwrap();
    assert_eq!(read.messages.len(), 1);
    assert_eq!(read.messages[0].text(), "이게 뭐지?\n짧게");
}

async fn e6_question_id_is_read_from_metadata_stonetread(backend: Backend) {
    let log = backend.log().await;
    let input = with(json!([{
        "id": "u1", "role": "user", "content": "화요일",
        "metadata": { "stonetread": { "questionId": "q1", "author": "user:9" }, "x": 1 },
    }]));
    let read = read(&log, &input).await.unwrap();
    let message: &Message = &read.messages[0];
    assert_eq!(
        message
            .question_id
            .as_ref()
            .map(stonetread_core::QuestionId::as_str),
        Some("q1")
    );
    assert_eq!(Value::Object(message.metadata.clone()), json!({ "x": 1 }));
    // What comes back as the author is not trusted: the engine signs with `by`.
    assert_eq!(message.author, None);
}

async fn e7_a_tool_message_answers_only_a_client_call_of_the_thread(backend: Backend) {
    let log = asked(backend).await;
    let input = with(json!([
        { "id": "tm-1", "role": "tool", "toolCallId": "c-client", "content": "{\"date\":\"Mon\"}" },
        { "id": "tm-2", "role": "tool", "toolCallId": "c-server", "content": "3 results" },
        { "id": "tm-3", "role": "tool", "toolCallId": "c-unknown", "content": "?" },
    ]));
    let read = read(&log, &input).await.unwrap();
    let mut expected = ClientToolResult::new("c-client", "{\"date\":\"Mon\"}");
    expected.message_id = Some("tm-1".into());
    assert_eq!(read.tool_results, [expected]);
}

async fn tracked_input_distinguishes_pending_results_from_retry_history(backend: Backend) {
    let log = asked(backend).await;
    let parts = json!([{ "type": "text", "text": "Monday", "id": "p1" }]);
    let mut input = with(json!([
        { "id": "echo", "role": "tool", "toolCallId": "c-server", "content": "old" },
        { "id": "date", "role": "tool", "toolCallId": "c-client", "content": parts },
        { "id": "reply", "role": "user", "content": "yes", "metadata": { "stonetread": { "questionId": "q1" } } }
    ]));
    let (pending, submission) = read_submission(log.store.as_ref(), &log.thread, &input)
        .await
        .unwrap();
    assert_eq!(pending, read(&log, &input).await.unwrap());
    assert_eq!(
        pending.tool_results,
        [ClientToolResult::new("c-client", "Monday").message_id("date")]
    );
    assert_eq!(submission.user_ids, ["reply"]);
    assert_eq!(
        submission.question_replies,
        [("reply".into(), "q1".into(), "yes".into())]
    );
    assert_eq!(
        submission.tools,
        [
            ("c-server".into(), json!(["echo", "old"])),
            ("c-client".into(), json!(["date", parts])),
        ]
    );
    assert_eq!(submission.last_tool, None);
    input.messages.truncate(2);
    let (_, submission) = read_submission(log.store.as_ref(), &log.thread, &input)
        .await
        .unwrap();
    assert_eq!(submission.last_tool, Some("c-client".into()));
}

async fn tracked_input_checks_the_last_call_id_after_resume(backend: Backend) {
    let log = asked(backend).await;
    let mut input = request(&json!({
        "threadId":"t-1", "runId":"r-9",
        "resume":[{"interruptId":"c-approve","status":"resolved","payload":{"approved":true,"remember":"forever"}}],
        "messages":[{"id":"echo","role":"tool","toolCallId":"x".repeat(200),"content":"old"}]
    }));
    assert_eq!(
        read_submission(log.store.as_ref(), &log.thread, &input)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    input.resume = None;
    assert_eq!(
        read(&log, &input).await.unwrap().tool_results,
        Vec::<ClientToolResult>::new()
    );
    assert_eq!(
        read_submission(log.store.as_ref(), &log.thread, &input)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidId
    );
}

async fn e8_resume_approves_with_remember(backend: Backend) {
    let log = asked(backend).await;
    let input = resume(
        json!([{ "interruptId": "c-approve", "status": "resolved", "payload": { "approved": true, "remember": "thread" } }]),
    );
    let read = read(&log, &input).await.unwrap();
    assert_eq!(
        read.answers,
        [Answer::approve("c-approve").remember(Remember::Thread)]
    );
}

async fn e9_resume_refuses_with_approved_false_and_skips_cancelled(backend: Backend) {
    let log = asked(backend).await;
    let input = resume(json!([
        { "interruptId": "c-approve", "status": "resolved", "payload": { "approved": false, "reason": "no" } },
        { "interruptId": "c-retry:retry", "status": "cancelled" },
    ]));
    let read = read(&log, &input).await.unwrap();
    // `cancelled` answers nothing: the question stays open.
    assert_eq!(read.answers, [Answer::reject("c-approve").reason("no")]);
}

async fn e10_resume_replies_to_an_input(backend: Backend) {
    let log = asked(backend).await;
    let input = resume(json!([
        { "interruptId": "c-input", "status": "resolved", "payload": "staging" },
        { "interruptId": "c-input", "status": "resolved", "payload": { "approved": true } },
    ]));
    let read = read(&log, &input).await.unwrap();
    assert_eq!(
        read.answers,
        [
            Answer::reply("c-input", json!("staging")),
            Answer::reply("c-input", json!({ "approved": true })),
        ]
    );
}

async fn e11_an_unknown_remember_value_is_invalid_argument(backend: Backend) {
    let log = asked(backend).await;
    for question in ["c-approve", "c-retry:retry"] {
        let input = resume(
            json!([{ "interruptId": question, "status": "resolved", "payload": { "approved": true, "remember": "forever" } }]),
        );
        let error = read(&log, &input).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{question}");
    }
}

async fn e12_a_resume_for_an_unknown_question_reaches_the_engine(backend: Backend) {
    let log = asked(backend).await;
    let input = resume(
        json!([{ "interruptId": "nobody-asked", "status": "resolved", "payload": { "approved": true } }]),
    );
    let read = read(&log, &input).await.unwrap();
    assert_eq!(read.answers, [Answer::reject("nobody-asked")]);
}

async fn e13_client_tools_are_read_as_tool_specs(backend: Backend) {
    let log = backend.log().await;
    let input = request(&r1_body());
    let read = read(&log, &input).await.unwrap();
    assert_eq!(
        read.client_tools,
        [ToolSpec::builder("pick_date")
            .description("Pick a date")
            .parameters(json!({ "type": "object" }))
            .build()]
    );
}

async fn e14_a_bad_message_id_is_invalid_id(backend: Backend) {
    let log = asked(backend).await;
    let too_long = "x".repeat(200);
    let input = with(json!([{ "id": too_long, "role": "user", "content": "hi" }]));
    assert_eq!(
        read(&log, &input).await.unwrap_err().code(),
        ErrorCode::InvalidId
    );
    let input =
        with(json!([{ "id": too_long, "role": "tool", "toolCallId": "c-client", "content": "x" }]));
    assert_eq!(
        read(&log, &input).await.unwrap_err().code(),
        ErrorCode::InvalidId
    );
}

async fn e15_the_request_thread_and_run_ids_are_ignored(backend: Backend) {
    let log = asked(backend).await;
    let input = request(&json!({
        "threadId": "some-other-thread", "runId": "r-x",
        "messages": [{ "id": "tm-1", "role": "tool", "toolCallId": "c-client", "content": "ok" }],
    }));
    let read = read(&log, &input).await.unwrap();
    assert_eq!(
        read.tool_results.len(),
        1,
        "read against the given thread t-1"
    );
}

on_both_stores!(
    e4_user_messages_are_read_with_their_ids,
    e5_content_parts_keep_their_text,
    e6_question_id_is_read_from_metadata_stonetread,
    e7_a_tool_message_answers_only_a_client_call_of_the_thread,
    tracked_input_distinguishes_pending_results_from_retry_history,
    tracked_input_checks_the_last_call_id_after_resume,
    e8_resume_approves_with_remember,
    e9_resume_refuses_with_approved_false_and_skips_cancelled,
    e10_resume_replies_to_an_input,
    e11_an_unknown_remember_value_is_invalid_argument,
    e12_a_resume_for_an_unknown_question_reaches_the_engine,
    e13_client_tools_are_read_as_tool_specs,
    e14_a_bad_message_id_is_invalid_id,
    e15_the_request_thread_and_run_ids_are_ignored,
);
