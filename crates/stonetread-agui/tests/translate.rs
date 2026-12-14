//! Group I: the translator, one test per row of `run_event`'s and `news`'s tables,
//! each asserting the exact JSON; and `read_back` (f4, group F, needs no engine).
#![allow(
    clippy::unwrap_used,
    clippy::needless_pass_by_value,
    clippy::too_many_lines
)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_agui::Translator;
use stonetread_core::{
    AllowedBy, Author, EventDraft, EventTranslator, ExecutionScope, Message, PendingQuestion,
    QuestionKind, QuestionStatus, ReadBackBase, RememberOffer, RunEvent, RunScope, StoredEvent,
    StoredMessage, ThreadMoment, ThreadNews, WireOutcome,
};
use support::object;
use time::UtcDateTime;

/// The JSON of what `run_event` gives for one event of run `r-1` in thread `t-1`, agent
/// `assistant` named "Assistant".
fn run(event: RunEvent) -> Vec<Value> {
    let thread = ExecutionScope::from("t-1");
    let run = "r-1".into();
    let author = Author::new("assistant").name("Assistant");
    let scope = RunScope {
        scope: &thread,
        run_id: &run,
        author: &author,
    };
    payloads(&Translator::new().run_event(&scope, &event))
}

fn payloads(drafts: &[EventDraft]) -> Vec<Value> {
    for draft in drafts {
        assert_eq!(draft.payload["type"], draft.event_type, "{draft:?}");
    }
    drafts.iter().map(|draft| draft.payload.clone()).collect()
}

fn signed() -> Value {
    json!({ "stonetread": { "author": "assistant" } })
}

/// An approval with everything an approval can carry (output.md "승인 질문이 싣는 것").
fn approval() -> PendingQuestion {
    PendingQuestion {
        id: "call-1".into(),
        kind: QuestionKind::Approval,
        blocking: true,
        gates_call: true,
        agent: "assistant".into(),
        run_id: "r-0".into(),
        requested_by: Some(Author::new("user:1").name("민수")),
        message: "메일을 보낼까요?".into(),
        choices: Vec::new(),
        response_schema: None,
        tool: Some("gmail__send".into()),
        arguments: Some(r#"{"to":"a@b.c"}"#.into()),
        tool_call_id: Some("call-1".into()),
        toolset: Some("gmail".into()),
        account: Some("work".into()),
        account_owner: Some(Author::new("user:2").name("지영")),
        remember: Some(
            RememberOffer::new("gmail.send")
                .upto(stonetread_core::Remember::Always)
                .any_requester()
                .expires_in(Duration::from_hours(1)),
        ),
        expires_at: Some(time::macros::utc_datetime!(2026-11-16 10:00)),
        subagent: None,
    }
}

fn approval_json() -> Value {
    json!({
        "id": "call-1",
        "reason": "approval",
        "message": "메일을 보낼까요?",
        "toolCallId": "call-1",
        "expiresAt": "2026-11-16T10:00:00.000Z",
        "metadata": { "stonetread": {
            "agent": "assistant",
            "runId": "r-0",
            "requestedBy": { "id": "user:1", "name": "민수" },
            "tool": "gmail__send",
            "arguments": r#"{"to":"a@b.c"}"#,
            "toolset": "gmail",
            "account": "work",
            "accountOwner": { "id": "user:2", "name": "지영" },
            "remember": { "key": "gmail.send", "anyRequester": true, "upto": "always", "expiresIn": 3_600_000 },
        } },
    })
}

fn card_question() -> PendingQuestion {
    PendingQuestion {
        id: "call-7:q1".into(),
        kind: QuestionKind::Input,
        blocking: false,
        gates_call: false,
        agent: "planner".into(),
        run_id: "r-3".into(),
        requested_by: Some(Author::new("user:1").name("민수")),
        message: "어느 날로 할까요?".into(),
        choices: vec!["월".into(), "화".into()],
        response_schema: None,
        tool: None,
        arguments: None,
        tool_call_id: None,
        toolset: None,
        account: None,
        account_owner: None,
        remember: None,
        expires_at: None,
        subagent: None,
    }
}

// ---- run_event, one row each ----

#[test]
fn i_continues_is_not_sent_as_parent_run_id() {
    assert_eq!(
        run(RunEvent::RunStarted {
            continues: Some("r-0".into())
        }),
        [
            json!({ "type": "RUN_STARTED", "threadId": "t-1", "runId": "r-1", "protocolVersion": "1.0" })
        ]
    );
}

#[test]
fn i_run_finished_success_has_outcome_success() {
    assert_eq!(
        run(RunEvent::RunFinished {
            outcome: WireOutcome::Success
        }),
        [
            json!({ "type": "RUN_FINISHED", "threadId": "t-1", "runId": "r-1", "outcome": { "type": "success" } })
        ]
    );
}

#[test]
fn i_run_finished_interrupt_carries_every_interrupt() {
    assert_eq!(
        run(RunEvent::RunFinished {
            outcome: WireOutcome::Interrupt {
                interrupts: vec![approval()]
            }
        }),
        [json!({
            "type": "RUN_FINISHED", "threadId": "t-1", "runId": "r-1",
            "outcome": { "type": "interrupt", "interrupts": [approval_json()] },
        })]
    );
}

#[test]
fn i_a_retry_interrupt_offers_no_remember() {
    let mut retry = approval();
    retry.id = "call-1:retry".into();
    retry.kind = QuestionKind::Retry;
    let out = run(RunEvent::RunFinished {
        outcome: WireOutcome::Interrupt {
            interrupts: vec![retry],
        },
    });
    let interrupt = &out[0]["outcome"]["interrupts"][0];
    assert_eq!(interrupt["reason"], "retry");
    let mut expected = approval_json()["metadata"]["stonetread"].clone();
    expected.as_object_mut().unwrap().remove("remember");
    assert_eq!(interrupt["metadata"]["stonetread"], expected);
}

#[test]
fn i_an_input_interrupt_carries_its_schema_and_choices() {
    let mut input = approval();
    input.kind = QuestionKind::Input;
    input.remember = None;
    input.choices = vec!["staging".into(), "production".into()];
    input.response_schema =
        Some(json!({ "type": "object", "properties": { "env": { "type": "string" } } }));
    let out = run(RunEvent::RunFinished {
        outcome: WireOutcome::Interrupt {
            interrupts: vec![input],
        },
    });
    let interrupt = &out[0]["outcome"]["interrupts"][0];
    assert_eq!(interrupt["reason"], "input");
    assert_eq!(
        interrupt["responseSchema"],
        json!({ "type": "object", "properties": { "env": { "type": "string" } } })
    );
    assert_eq!(
        interrupt["metadata"]["stonetread"]["choices"],
        json!(["staging", "production"])
    );
    // A schema that is not an object is not sent.
    let mut loose = approval();
    loose.response_schema = Some(json!("string"));
    let out = run(RunEvent::RunFinished {
        outcome: WireOutcome::Interrupt {
            interrupts: vec![loose],
        },
    });
    assert!(
        out[0]["outcome"]["interrupts"][0]
            .get("responseSchema")
            .is_none()
    );
}

#[test]
fn i_an_empty_interrupt_list_is_success() {
    assert_eq!(
        run(RunEvent::RunFinished {
            outcome: WireOutcome::Interrupt {
                interrupts: Vec::new()
            }
        }),
        [
            json!({ "type": "RUN_FINISHED", "threadId": "t-1", "runId": "r-1", "outcome": { "type": "success" } })
        ]
    );
}

#[test]
fn i_run_finished_cancelled_is_cancelled() {
    assert_eq!(
        run(RunEvent::RunFinished {
            outcome: WireOutcome::Cancelled
        }),
        [
            json!({ "type": "RUN_FINISHED", "threadId": "t-1", "runId": "r-1", "outcome": { "type": "cancelled" } })
        ]
    );
}

#[test]
fn i_run_failed_is_run_error_with_its_code() {
    assert_eq!(
        run(RunEvent::RunFailed {
            code: stonetread_core::ErrorCode::TooManySteps,
            message: "the run took 20 steps".into(),
        }),
        [
            json!({ "type": "RUN_ERROR", "message": "the run took 20 steps", "code": "TOO_MANY_STEPS" })
        ]
    );
}

#[test]
fn i_a_step_starts_and_finishes_by_its_name() {
    assert_eq!(
        run(RunEvent::StepStarted {
            name: "compaction".into()
        }),
        [json!({ "type": "STEP_STARTED", "stepName": "compaction" })]
    );
    assert_eq!(
        run(RunEvent::StepFinished {
            name: "compaction".into()
        }),
        [json!({ "type": "STEP_FINISHED", "stepName": "compaction" })]
    );
}

#[test]
fn i_text_started_is_text_message_start_with_the_author() {
    assert_eq!(
        run(RunEvent::TextStarted {
            message: "m-1".into()
        }),
        [json!({
            "type": "TEXT_MESSAGE_START", "messageId": "m-1", "role": "assistant", "name": "Assistant",
            "metadata": signed(),
        })]
    );
}

#[test]
fn i_text_delta_is_text_message_content() {
    assert_eq!(
        run(RunEvent::TextDelta {
            message: "m-1".into(),
            delta: "첫 줄\n".into()
        }),
        [json!({ "type": "TEXT_MESSAGE_CONTENT", "messageId": "m-1", "delta": "첫 줄\n" })]
    );
}

#[test]
fn i_an_empty_delta_sends_nothing() {
    for event in [
        RunEvent::TextDelta {
            message: "m-1".into(),
            delta: String::new(),
        },
        RunEvent::ReasoningDelta {
            message: "m-0".into(),
            delta: String::new(),
        },
        RunEvent::ToolCallArgs {
            call: "c-1".into(),
            delta: String::new(),
        },
    ] {
        assert!(run(event.clone()).is_empty(), "{event:?}");
    }
}

#[test]
fn i_a_complete_end_carries_no_metadata() {
    assert_eq!(
        run(RunEvent::TextFinished {
            message: "m-1".into(),
            incomplete: false
        }),
        [json!({ "type": "TEXT_MESSAGE_END", "messageId": "m-1" })]
    );
}

#[test]
fn i_an_incomplete_text_finished_carries_author_and_incomplete() {
    assert_eq!(
        run(RunEvent::TextFinished {
            message: "m-1".into(),
            incomplete: true
        }),
        [json!({
            "type": "TEXT_MESSAGE_END", "messageId": "m-1",
            "metadata": { "stonetread": { "author": "assistant", "incomplete": true } },
        })]
    );
}

#[test]
fn i_reasoning_started_opens_the_block_and_the_signed_message() {
    assert_eq!(
        run(RunEvent::ReasoningStarted {
            message: "m-0".into()
        }),
        [
            json!({ "type": "REASONING_START", "messageId": "m-0" }),
            json!({ "type": "REASONING_MESSAGE_START", "messageId": "m-0", "role": "reasoning", "metadata": signed() }),
        ]
    );
}

#[test]
fn i_reasoning_delta_is_reasoning_message_content() {
    assert_eq!(
        run(RunEvent::ReasoningDelta {
            message: "m-0".into(),
            delta: "생각".into()
        }),
        [json!({ "type": "REASONING_MESSAGE_CONTENT", "messageId": "m-0", "delta": "생각" })]
    );
}

#[test]
fn i_reasoning_finished_ends_the_message_then_the_block() {
    assert_eq!(
        run(RunEvent::ReasoningFinished {
            message: "m-0".into(),
            incomplete: false
        }),
        [
            json!({ "type": "REASONING_MESSAGE_END", "messageId": "m-0" }),
            json!({ "type": "REASONING_END", "messageId": "m-0" }),
        ]
    );
}

#[test]
fn i_an_incomplete_reasoning_finished_carries_author_and_incomplete_on_the_message_end() {
    assert_eq!(
        run(RunEvent::ReasoningFinished {
            message: "m-0".into(),
            incomplete: true
        }),
        [
            json!({
                "type": "REASONING_MESSAGE_END", "messageId": "m-0",
                "metadata": { "stonetread": { "author": "assistant", "incomplete": true } },
            }),
            json!({ "type": "REASONING_END", "messageId": "m-0" }),
        ]
    );
}

#[test]
fn i_tool_call_started_carries_its_parent_and_no_metadata() {
    assert_eq!(
        run(RunEvent::ToolCallStarted {
            call: "c-1".into(),
            name: "web_search".into(),
            parent: Some("m-1".into()),
        }),
        [
            json!({ "type": "TOOL_CALL_START", "toolCallId": "c-1", "toolCallName": "web_search", "parentMessageId": "m-1" })
        ]
    );
}

#[test]
fn i_tool_call_args_and_finished_are_args_and_end() {
    assert_eq!(
        run(RunEvent::ToolCallArgs {
            call: "c-1".into(),
            delta: r#"{"q":"#.into()
        }),
        [json!({ "type": "TOOL_CALL_ARGS", "toolCallId": "c-1", "delta": r#"{"q":"# })]
    );
    assert_eq!(
        run(RunEvent::ToolCallFinished { call: "c-1".into() }),
        [json!({ "type": "TOOL_CALL_END", "toolCallId": "c-1" })]
    );
}

#[test]
fn i_tool_result_is_tool_call_result_with_role_tool_and_the_author() {
    assert_eq!(
        run(RunEvent::ToolResult {
            message: "res-1".into(),
            call: "c-1".into(),
            content: "3 results".into(),
            allowed_by: None,
            approved_by: None,
        }),
        [json!({
            "type": "TOOL_CALL_RESULT", "messageId": "res-1", "toolCallId": "c-1", "content": "3 results",
            "role": "tool", "metadata": signed(),
        })]
    );
}

/// The three ways a call comes to run, as the engine says them on its result (decisions.md 12).
fn three_results() -> [RunEvent; 3] {
    let result = |id: &str, by: AllowedBy, approver: Option<Author>| RunEvent::ToolResult {
        message: format!("res-{id}").as_str().into(),
        call: format!("c-{id}").as_str().into(),
        content: r#"{"sent": "김"}"#.into(),
        allowed_by: Some(by),
        approved_by: approver,
    };
    [
        result("gate", AllowedBy::Gate, None),
        result("approval", AllowedBy::Approval, Some(Author::new("user:1"))),
        result(
            "grant",
            AllowedBy::Grant,
            Some(Author::new("user:2").name("Jiyoung")),
        ),
    ]
}

#[test]
fn i_a_tool_result_of_a_call_that_ran_says_allowed_by_and_approved_by() {
    let [gate, approval, grant] = three_results();
    let marks = |event: RunEvent| run(event)[0]["metadata"].clone();
    assert_eq!(
        marks(gate),
        json!({ "stonetread": { "author": "assistant", "allowedBy": "gate" } })
    );
    assert_eq!(
        marks(approval),
        json!({ "stonetread": {
            "author": "assistant", "allowedBy": "approval", "approvedBy": { "id": "user:1" },
        } })
    );
    assert_eq!(
        marks(grant),
        json!({ "stonetread": {
            "author": "assistant", "allowedBy": "grant",
            "approvedBy": { "id": "user:2", "name": "Jiyoung" },
        } })
    );
    // The content is the tool's own output, whoever let the call through.
    for event in three_results() {
        assert_eq!(run(event)[0]["content"], r#"{"sent": "김"}"#);
    }
}

#[test]
fn read_back_gives_a_tool_result_who_allowed_it_again() {
    let stored: Vec<StoredEvent> = three_results()
        .into_iter()
        .zip(1..)
        .map(|(event, seq)| stored_event(seq, run(event).remove(0)))
        .collect();
    let read = Translator::new().read_back(&stored, &ReadBackBase::default());
    assert_eq!(read, three_results());
    // `Author`'s `==` compares ids only: the names, read back too, are compared on their own.
    let names = |events: &[RunEvent]| -> Vec<Option<String>> {
        events
            .iter()
            .map(|event| match event {
                RunEvent::ToolResult { approved_by, .. } => approved_by
                    .as_ref()
                    .and_then(Author::display_name)
                    .map(str::to_owned),
                other => panic!("not a tool result: {other:?}"),
            })
            .collect()
    };
    assert_eq!(names(&read), [None, None, Some("Jiyoung".to_owned())]);
}

#[test]
fn i_state_without_previous_is_a_snapshot() {
    assert_eq!(
        run(RunEvent::State {
            state: json!({ "a": 1 }),
            previous: None
        }),
        [json!({ "type": "STATE_SNAPSHOT", "snapshot": { "a": 1 } })]
    );
}

#[test]
fn i_state_with_a_previous_value_is_a_delta_when_smaller() {
    let long = "가".repeat(200);
    assert_eq!(
        run(RunEvent::State {
            state: json!({ "title": long, "body": "한 줄" }),
            previous: Some(json!({ "title": long, "body": "" })),
        }),
        [
            json!({ "type": "STATE_DELTA", "delta": [{ "op": "replace", "path": "/body", "value": "한 줄" }] })
        ]
    );
    // A change as large as the whole goes out whole.
    assert_eq!(
        run(RunEvent::State {
            state: json!({ "n": 2 }),
            previous: Some(json!({ "m": 1 })),
        }),
        [json!({ "type": "STATE_SNAPSHOT", "snapshot": { "n": 2 } })]
    );
}

#[test]
fn i_an_unchanged_state_sends_nothing() {
    assert_eq!(
        run(RunEvent::State {
            state: json!({ "a": 1 }),
            previous: Some(json!({ "a": 1 })),
        }),
        Vec::<Value>::new()
    );
}

#[test]
fn i_activity_is_an_activity_snapshot_that_replaces() {
    assert_eq!(
        run(RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 2 })),
        }),
        [json!({
            "type": "ACTIVITY_SNAPSHOT", "messageId": "plan-1", "activityType": "plan",
            "content": { "steps": 2 }, "replace": true, "metadata": signed(),
        })]
    );
}

#[test]
fn i_activity_patch_is_an_activity_delta() {
    assert_eq!(
        run(RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 3 })],
        }),
        [json!({
            "type": "ACTIVITY_DELTA", "messageId": "plan-1", "activityType": "plan",
            "patch": [{ "op": "replace", "path": "/steps", "value": 3 }],
        })]
    );
}

#[test]
fn i_an_activity_patch_that_is_not_a_json_patch_sends_nothing() {
    assert_eq!(
        run(RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "replace": "/steps" })],
        }),
        Vec::<Value>::new()
    );
}

#[test]
fn i_question_card_is_an_activity_snapshot_of_stonetread_question() {
    assert_eq!(
        run(RunEvent::QuestionCard {
            question: Box::new(card_question()),
            status: QuestionStatus::Pending,
        }),
        [json!({
            "type": "ACTIVITY_SNAPSHOT", "messageId": "card-call-7:q1", "activityType": "stonetread.question",
            "content": {
                "questionId": "call-7:q1", "message": "어느 날로 할까요?", "choices": ["월", "화"],
                "status": "pending", "agent": "planner", "runId": "r-3",
                "requestedBy": { "id": "user:1", "name": "민수" },
            },
            "replace": true,
            "metadata": { "stonetread": { "author": "planner" } },
        })]
    );
}

#[test]
fn i_custom_keeps_the_applications_name() {
    assert_eq!(
        run(RunEvent::Custom {
            name: "progress".into(),
            value: json!(0.5)
        }),
        [json!({ "type": "CUSTOM", "name": "progress", "value": 0.5 })]
    );
}

// ---- news, one row each ----

fn stored(seq: u64, message: Message) -> StoredMessage {
    StoredMessage {
        seq,
        run_id: None,
        created_at: UtcDateTime::now(),
        message,
    }
}

fn person(seq: u64) -> StoredMessage {
    stored(
        seq,
        Message::user("내일 회의 몇 시지?")
            .id("u9")
            .author(Author::new("user:2").name("지영")),
    )
}

fn person_json(seq: u64) -> Value {
    json!({
        "id": "u9", "role": "user", "content": "내일 회의 몇 시지?", "name": "지영",
        "metadata": { "stonetread": { "author": "user:2", "messageSeq": seq } },
    })
}

fn moment(
    running: Option<&str>,
    open: Vec<PendingQuestion>,
    news: Vec<ThreadNews>,
) -> ThreadMoment {
    ThreadMoment {
        scope: "t-1".into(),
        running_run: running.map(Into::into),
        open_interrupts: open,
        news,
        finished_status: None,
    }
}

fn news(at: &ThreadMoment) -> Vec<Value> {
    payloads(&Translator::new().news(at))
}

fn task_change() -> ThreadNews {
    ThreadNews::TaskChanged {
        id: "task-2".into(),
        root_id: "task-1".into(),
        status: "running".into(),
        agent: "researcher".into(),
    }
}

#[test]
fn task_changes_only_publish_status_and_identity_inside_a_run_or_wrapped_between_runs() {
    let event = json!({
        "type": "CUSTOM", "name": "stonetread.task",
        "value": { "id": "task-2", "rootId": "task-1", "agent": "researcher", "status": "running" }
    });
    let running = moment(Some("r-1"), Vec::new(), vec![task_change()]);
    assert_eq!(news(&running), std::slice::from_ref(&event));
    let idle = moment(None, vec![approval()], vec![task_change()]);
    let wrapped = news(&idle);
    assert_eq!(wrapped.len(), 3);
    assert_eq!(wrapped[0]["type"], "RUN_STARTED");
    assert_eq!(wrapped[0]["input"]["messages"], json!([]));
    assert_eq!(wrapped[1], event);
    assert_eq!(wrapped[2]["type"], "RUN_FINISHED");
    assert_eq!(wrapped[2]["runId"], wrapped[0]["runId"]);
    assert_eq!(wrapped[2]["outcome"]["type"], "interrupt");
}

#[test]
fn i_news_during_a_run_is_custom_stonetread_message() {
    let at = moment(
        Some("r-1"),
        Vec::new(),
        vec![ThreadNews::Messages {
            messages: vec![person(6)],
        }],
    );
    assert_eq!(
        news(&at),
        [json!({ "type": "CUSTOM", "name": "stonetread.message", "value": person_json(6) })]
    );
}

#[test]
fn i_a_card_answered_during_a_run_is_the_answer_and_the_changed_card() {
    let mut answer = person(7);
    answer.message.question_id = Some("call-7:q1".into());
    let at = moment(
        Some("r-1"),
        Vec::new(),
        vec![ThreadNews::Answered {
            question: card_question(),
            answer_message: Some(answer),
        }],
    );
    let out = news(&at);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0]["name"], "stonetread.message");
    assert_eq!(
        out[0]["value"]["metadata"]["stonetread"]["questionId"],
        "call-7:q1"
    );
    assert_eq!(out[1]["type"], "ACTIVITY_SNAPSHOT");
    assert_eq!(out[1]["messageId"], "card-call-7:q1");
    assert_eq!(out[1]["content"]["status"], "answered");
    assert_eq!(
        out[1]["content"]["answeredBy"],
        json!({ "id": "user:2", "name": "지영" })
    );
}

#[test]
fn i_a_blocking_answer_during_a_run_is_custom_stonetread_interrupts_with_what_is_left() {
    let mut other = approval();
    other.id = "call-2".into();
    other.tool_call_id = Some("call-2".into());
    let at = moment(
        Some("r-1"),
        vec![other.clone()],
        vec![ThreadNews::Answered {
            question: approval(),
            answer_message: None,
        }],
    );
    let mut left = approval_json();
    left["id"] = json!("call-2");
    left["toolCallId"] = json!("call-2");
    assert_eq!(
        news(&at),
        [
            json!({ "type": "CUSTOM", "name": "stonetread.interrupts", "value": { "interrupts": [left] } })
        ]
    );
}

#[test]
fn i_news_without_a_run_is_a_wrapping_run_with_the_messages() {
    let at = moment(
        None,
        Vec::new(),
        vec![ThreadNews::Messages {
            messages: vec![person(6)],
        }],
    );
    let out = news(&at);
    assert_eq!(out.len(), 2);
    let run_id = out[0]["runId"].as_str().unwrap().to_owned();
    assert_eq!(
        out[0],
        json!({
            "type": "RUN_STARTED", "threadId": "t-1", "runId": run_id, "protocolVersion": "1.0",
            "input": {
                "threadId": "t-1", "runId": run_id, "protocolVersion": "1.0",
                "messages": [person_json(6)], "tools": [], "context": [],
            },
        })
    );
    assert_eq!(
        out[1],
        json!({ "type": "RUN_FINISHED", "threadId": "t-1", "runId": run_id, "outcome": { "type": "success" } })
    );
}

#[test]
fn i_a_wrapping_runs_id_is_news_and_a_uuid_v7() {
    let at = moment(
        None,
        Vec::new(),
        vec![ThreadNews::Messages {
            messages: vec![person(6)],
        }],
    );
    let run_id = news(&at)[0]["runId"].as_str().unwrap().to_owned();
    let uuid = run_id.strip_prefix("news ").unwrap();
    assert_eq!(uuid::Uuid::parse_str(uuid).unwrap().get_version_num(), 7);
    // No stored run can have it: an id has no spaces.
    assert!(stonetread_core::RunId::parse(run_id).is_err());
}

#[test]
fn i_a_wrapping_run_finishes_with_the_open_interrupts() {
    let at = moment(
        None,
        vec![approval()],
        vec![ThreadNews::Messages {
            messages: vec![person(6)],
        }],
    );
    let out = news(&at);
    assert_eq!(
        out[1]["outcome"],
        json!({ "type": "interrupt", "interrupts": [approval_json()] })
    );
}

#[test]
fn i_a_card_closed_without_a_run_is_the_card_in_a_wrapping_run() {
    let at = moment(
        None,
        Vec::new(),
        vec![ThreadNews::Closed {
            question: card_question(),
            status: QuestionStatus::Expired,
        }],
    );
    let out = news(&at);
    assert_eq!(
        out.iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
    );
    assert_eq!(out[0]["input"]["messages"], json!([]));
    assert_eq!(out[1]["content"]["status"], "expired");
}

#[test]
fn i_news_of_only_a_closed_client_tool_question_writes_nothing() {
    let mut client = approval();
    client.kind = QuestionKind::ClientTool;
    for running in [None, Some("r-1")] {
        let at = moment(
            running,
            Vec::new(),
            vec![ThreadNews::Closed {
                question: client.clone(),
                status: QuestionStatus::Expired,
            }],
        );
        assert!(news(&at).is_empty(), "{running:?}");
    }
}

#[test]
fn i_a_client_tool_result_goes_out_like_a_persons_message() {
    let result = stored(9, Message::tool("c-5", r#"{"date":"Mon"}"#).id("tm-1"));
    let at = moment(
        None,
        Vec::new(),
        vec![ThreadNews::ClientToolResult {
            call: "c-5".into(),
            message: result.clone(),
        }],
    );
    let out = news(&at);
    assert_eq!(
        out[0]["input"]["messages"],
        json!([{
            "id": "tm-1", "role": "tool", "toolCallId": "c-5", "content": r#"{"date":"Mon"}"#,
            "metadata": { "stonetread": { "messageSeq": 9 } },
        }])
    );
    let at = moment(
        Some("r-1"),
        Vec::new(),
        vec![ThreadNews::ClientToolResult {
            call: "c-5".into(),
            message: result,
        }],
    );
    let out = news(&at);
    assert_eq!(out[0]["name"], "stonetread.message");
    assert_eq!(out[0]["value"]["id"], "tm-1");
}

// ---- one round trip ----

#[test]
fn i_every_draft_decodes_to_the_event_that_made_it() {
    let events = vec![
        RunEvent::RunStarted { continues: None },
        RunEvent::StepStarted {
            name: "compaction".into(),
        },
        RunEvent::ReasoningStarted {
            message: "m-0".into(),
        },
        RunEvent::ReasoningDelta {
            message: "m-0".into(),
            delta: "음".into(),
        },
        RunEvent::ReasoningFinished {
            message: "m-0".into(),
            incomplete: true,
        },
        RunEvent::TextStarted {
            message: "m-1".into(),
        },
        RunEvent::TextDelta {
            message: "m-1".into(),
            delta: "안녕".into(),
        },
        RunEvent::TextFinished {
            message: "m-1".into(),
            incomplete: true,
        },
        RunEvent::ToolCallStarted {
            call: "c-1".into(),
            name: "f".into(),
            parent: Some("m-1".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c-1".into(),
            delta: "{}".into(),
        },
        RunEvent::ToolCallFinished { call: "c-1".into() },
        RunEvent::ToolResult {
            message: "res-1".into(),
            call: "c-1".into(),
            content: "ok".into(),
            allowed_by: None,
            approved_by: None,
        },
        RunEvent::State {
            state: json!({ "a": 2, "b": "x".repeat(50) }),
            previous: Some(json!({ "a": 1, "b": "x".repeat(50) })),
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "n": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "add", "path": "/m", "value": 1 })],
        },
        RunEvent::QuestionCard {
            question: Box::new(card_question()),
            status: QuestionStatus::Answered,
        },
        RunEvent::Custom {
            name: "progress".into(),
            value: json!({ "done": 1 }),
        },
        RunEvent::StepFinished {
            name: "compaction".into(),
        },
        RunEvent::RunFinished {
            outcome: WireOutcome::Interrupt {
                interrupts: vec![approval()],
            },
        },
        RunEvent::RunFailed {
            code: stonetread_core::ErrorCode::ModelFailed,
            message: "no".into(),
        },
    ];
    let thread = ExecutionScope::from("t-1");
    let run_id = "r-1".into();
    let author = Author::new("assistant").name("Assistant");
    let scope = RunScope {
        scope: &thread,
        run_id: &run_id,
        author: &author,
    };
    for event in &events {
        for draft in Translator::new().run_event(&scope, event) {
            let decoded: ag_ui::Event = serde_json::from_value(draft.payload.clone()).unwrap();
            assert_eq!(decoded.event_type().as_str(), draft.event_type);
            assert_eq!(
                serde_json::to_value(&decoded).unwrap(),
                draft.payload,
                "{event:?}"
            );
        }
    }
}

// ---- read_back (f4) ----

fn stored_event(seq: u64, payload: Value) -> StoredEvent {
    StoredEvent {
        seq,
        run_id: Some("r-1".into()),
        event_type: payload["type"].as_str().unwrap_or("NOPE").to_owned(),
        payload,
        created_at: UtcDateTime::now(),
    }
}

#[test]
fn f4_read_back_gives_the_takeover_what_went_out() {
    let translator = Translator::new();
    let thread = ExecutionScope::from("t-1");
    let run_id = "r-1".into();
    let author = Author::new("assistant").name("Assistant");
    let scope = RunScope {
        scope: &thread,
        run_id: &run_id,
        author: &author,
    };
    let unchanged = vec![
        RunEvent::RunStarted { continues: None },
        RunEvent::StepStarted {
            name: "compaction".into(),
        },
        RunEvent::StepFinished {
            name: "compaction".into(),
        },
        RunEvent::ReasoningStarted {
            message: "th1".into(),
        },
        RunEvent::ReasoningDelta {
            message: "th1".into(),
            delta: "음".into(),
        },
        RunEvent::ReasoningFinished {
            message: "th1".into(),
            incomplete: true,
        },
        RunEvent::TextStarted {
            message: "m7".into(),
        },
        RunEvent::TextDelta {
            message: "m7".into(),
            delta: "hello wor".into(),
        },
        RunEvent::TextFinished {
            message: "m7".into(),
            incomplete: true,
        },
        RunEvent::ToolCallStarted {
            call: "c1".into(),
            name: "search".into(),
            parent: Some("m7".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c1".into(),
            delta: r#"{"q":"x"}"#.into(),
        },
        RunEvent::ToolCallFinished { call: "c1".into() },
        RunEvent::ToolResult {
            message: "res-1".into(),
            call: "c1".into(),
            content: "3 results".into(),
            allowed_by: None,
            approved_by: None,
        },
        // A delta on the thread's state, as the translator writes one (the change is small).
        RunEvent::State {
            state: json!({ "a": 2, "b": "x".repeat(40) }),
            previous: Some(json!({ "a": 1, "b": "x".repeat(40) })),
        },
        RunEvent::State {
            state: json!({ "a": 3 }),
            previous: Some(json!({ "a": 2, "b": "x".repeat(40) })),
        },
    ];
    let mut written = unchanged.clone();
    written.extend([
        // A delta on an activity an earlier run made, then a new activity and its delta.
        RunEvent::ActivityPatch {
            message: "plan-0".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/done", "value": 3 })],
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 2 })],
        },
        RunEvent::QuestionCard {
            question: Box::new(card_question()),
            status: QuestionStatus::Pending,
        },
        RunEvent::Custom {
            name: "progress".into(),
            value: json!(0.5),
        },
    ]);
    let mut payloads: Vec<Value> = written
        .iter()
        .flat_map(|event| translator.run_event(&scope, event))
        .map(|draft| draft.payload)
        .collect();
    let at = ThreadMoment {
        scope: thread.clone(),
        running_run: Some(run_id.clone()),
        open_interrupts: Vec::new(),
        news: vec![ThreadNews::Messages {
            messages: vec![person(6)],
        }],
        finished_status: None,
    };
    payloads.extend(translator.news(&at).into_iter().map(|draft| draft.payload));
    payloads.push(json!({ "type": "NOPE", "who": "user:1" }));
    payloads.push(json!({ "type": "ACTIVITY_DELTA", "messageId": "nowhere", "activityType": "plan", "patch": [] }));
    let stored: Vec<StoredEvent> = payloads
        .into_iter()
        .enumerate()
        .map(|(index, payload)| stored_event(index as u64 + 1, payload))
        .collect();
    let base = ReadBackBase {
        state: Some(json!({ "a": 1, "b": "x".repeat(40) })),
        activities: vec![("plan-0".into(), object(json!({ "done": 1, "total": 5 })))],
    };

    let back = translator.read_back(&stored, &base);
    let mut expected = unchanged;
    expected.extend([
        RunEvent::Activity {
            message: "plan-0".into(),
            kind: "plan".into(),
            content: object(json!({ "done": 3, "total": 5 })),
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 1 })),
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 2 })),
        },
        RunEvent::Custom {
            name: "progress".into(),
            value: json!(0.5),
        },
    ]);
    assert_eq!(back, expected);
}

#[test]
fn f4_read_back_reads_a_complete_end_as_complete() {
    let stored = vec![
        stored_event(1, json!({ "type": "TEXT_MESSAGE_END", "messageId": "m7" })),
        stored_event(
            2,
            json!({ "type": "REASONING_MESSAGE_END", "messageId": "th1" }),
        ),
    ];
    assert_eq!(
        Translator::new().read_back(&stored, &ReadBackBase::default()),
        [
            RunEvent::TextFinished {
                message: "m7".into(),
                incomplete: false
            },
            RunEvent::ReasoningFinished {
                message: "th1".into(),
                incomplete: false
            },
        ]
    );
}

/// subagents.md "AG-UI": the three sub-agent events, the exact JSON of each, read back as they
/// were written. A failure without a code (one that could not be started) has no `code` either
/// way; a stopped sub-agent's has `CANCELLED`, an expired one's `EXPIRED` (output.md).
#[test]
fn f4_read_back_gives_sub_agent_events_back() {
    let translator = Translator::new();
    let thread = ExecutionScope::from("t-1");
    let run_id = "r-1".into();
    let author = Author::new("lead").name("Lead");
    let scope = RunScope {
        scope: &thread,
        run_id: &run_id,
        author: &author,
    };
    let started = |child: &str| RunEvent::SubagentStarted {
        run: child.into(),
        agent: "researcher".into(),
        name: "researcher".into(),
        description: "finds sources".into(),
        tool_call: format!("c-{child}").into(),
        message: "m1".into(),
    };
    let finished = |child: &str, end| RunEvent::SubagentFinished {
        run: child.into(),
        agent: "researcher".into(),
        end,
    };
    let written = vec![
        started("sub-1"),
        finished("sub-1", stonetread_core::SubagentEnd::Suspended),
        started("sub-1"),
        finished("sub-1", stonetread_core::SubagentEnd::Succeeded),
        started("sub-2"),
        finished(
            "sub-2",
            stonetread_core::SubagentEnd::Failed {
                code: Some(stonetread_core::ErrorCode::ModelFailed),
                message: "the model is down".into(),
            },
        ),
        started("sub-3"),
        finished(
            "sub-3",
            stonetread_core::SubagentEnd::Failed {
                code: None,
                message: "The sub-agent could not be started: refused".into(),
            },
        ),
        started("sub-4"),
        finished(
            "sub-4",
            stonetread_core::SubagentEnd::Cancelled {
                message: "The sub-agent was stopped before it finished.".into(),
            },
        ),
        started("sub-5"),
        finished(
            "sub-5",
            stonetread_core::SubagentEnd::Expired {
                message: "The sub-agent did not finish in time.".into(),
            },
        ),
    ];
    let payloads: Vec<Value> = written
        .iter()
        .flat_map(|event| translator.run_event(&scope, event))
        .map(|draft| draft.payload)
        .collect();
    let marks = |child: &str| json!({ "stonetread": { "subagent": { "agent": "researcher", "runId": child, "state": "running" } } });
    assert_eq!(
        payloads[..4],
        [
            json!({
                "type": "SUBAGENT_STARTED", "subagentRunId": "sub-1", "name": "researcher",
                "description": "finds sources", "parentToolCallId": "c-sub-1",
                "parentMessageId": "m1", "metadata": marks("sub-1"),
            }),
            json!({
                "type": "SUBAGENT_FINISHED", "subagentRunId": "sub-1",
                "outcome": { "type": "suspended" }, "metadata": marks("sub-1"),
            }),
            json!({
                "type": "SUBAGENT_STARTED", "subagentRunId": "sub-1", "name": "researcher",
                "description": "finds sources", "parentToolCallId": "c-sub-1",
                "parentMessageId": "m1", "metadata": marks("sub-1"),
            }),
            json!({
                "type": "SUBAGENT_FINISHED", "subagentRunId": "sub-1",
                "outcome": { "type": "success" },
            }),
        ]
    );
    assert_eq!(
        payloads[5],
        json!({
            "type": "SUBAGENT_ERROR", "subagentRunId": "sub-2",
            "message": "the model is down", "code": "MODEL_FAILED",
        })
    );
    assert_eq!(
        payloads[7],
        json!({
            "type": "SUBAGENT_ERROR", "subagentRunId": "sub-3",
            "message": "The sub-agent could not be started: refused",
        })
    );
    assert_eq!(
        payloads[9],
        json!({
            "type": "SUBAGENT_ERROR", "subagentRunId": "sub-4",
            "message": "The sub-agent was stopped before it finished.", "code": "CANCELLED",
        })
    );
    assert_eq!(
        payloads[11],
        json!({
            "type": "SUBAGENT_ERROR", "subagentRunId": "sub-5",
            "message": "The sub-agent did not finish in time.", "code": "EXPIRED",
        })
    );
    let stored: Vec<StoredEvent> = payloads
        .into_iter()
        .enumerate()
        .map(|(index, payload)| stored_event(index as u64 + 1, payload))
        .collect();
    assert_eq!(
        translator.read_back(&stored, &ReadBackBase::default()),
        written
    );
    // A standalone parent's stream has no sub-agent events (subagents.md "AG-UI").
    let alone = ExecutionScope::standalone(&run_id);
    let standalone = RunScope {
        scope: &alone,
        run_id: &run_id,
        author: &author,
    };
    for event in &written {
        assert_eq!(
            translator.run_event(&standalone, event).len(),
            0,
            "{event:?}"
        );
    }
}

// ---- every event type fits the store (core `limits`; review of `MysqlStore` M-3) ----

/// One internal event for every row of `run_event`'s table, and for every branch of a row that
/// writes another type: each outcome, a state change as a snapshot and as a delta. The match
/// below fails to compile when core gains a kind of event, so that it is listed here too.
fn one_of_every_run_event() -> Vec<RunEvent> {
    let events = vec![
        RunEvent::RunStarted { continues: None },
        RunEvent::RunFinished {
            outcome: WireOutcome::Success,
        },
        RunEvent::RunFinished {
            outcome: WireOutcome::Interrupt {
                interrupts: vec![approval()],
            },
        },
        RunEvent::RunFinished {
            outcome: WireOutcome::Cancelled,
        },
        RunEvent::RunFailed {
            code: stonetread_core::ErrorCode::TooManySteps,
            message: "too many steps".into(),
        },
        RunEvent::StepStarted {
            name: "model".into(),
        },
        RunEvent::StepFinished {
            name: "model".into(),
        },
        RunEvent::TextStarted {
            message: "m1".into(),
        },
        RunEvent::TextDelta {
            message: "m1".into(),
            delta: "hi".into(),
        },
        RunEvent::TextFinished {
            message: "m1".into(),
            incomplete: true,
        },
        RunEvent::ReasoningStarted {
            message: "th1".into(),
        },
        RunEvent::ReasoningDelta {
            message: "th1".into(),
            delta: "think".into(),
        },
        RunEvent::ReasoningFinished {
            message: "th1".into(),
            incomplete: false,
        },
        RunEvent::ToolCallStarted {
            call: "c1".into(),
            name: "search".into(),
            parent: Some("m1".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c1".into(),
            delta: "{}".into(),
        },
        RunEvent::ToolCallFinished { call: "c1".into() },
        RunEvent::ToolResult {
            message: "tr1".into(),
            call: "c1".into(),
            content: "ok".into(),
            allowed_by: None,
            approved_by: None,
        },
        RunEvent::State {
            state: json!({ "n": 1 }),
            previous: None,
        },
        RunEvent::State {
            state: json!({ "n": 2, "rest": "the same, long enough that a patch is smaller" }),
            previous: Some(
                json!({ "n": 1, "rest": "the same, long enough that a patch is smaller" }),
            ),
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "items": [] })),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "add", "path": "/items/-", "value": 1 })],
        },
        RunEvent::QuestionCard {
            question: Box::new(card_question()),
            status: QuestionStatus::Pending,
        },
        RunEvent::Custom {
            name: "my_app.progress".into(),
            value: json!({ "done": 1 }),
        },
        RunEvent::SubagentStarted {
            run: "sub-1".into(),
            agent: "researcher".into(),
            name: "researcher".into(),
            description: "finds sources".into(),
            tool_call: "c2".into(),
            message: "m1".into(),
        },
        RunEvent::SubagentFinished {
            run: "sub-1".into(),
            agent: "researcher".into(),
            end: stonetread_core::SubagentEnd::Suspended,
        },
        RunEvent::SubagentFinished {
            run: "sub-1".into(),
            agent: "researcher".into(),
            end: stonetread_core::SubagentEnd::Succeeded,
        },
        RunEvent::SubagentFinished {
            run: "sub-1".into(),
            agent: "researcher".into(),
            end: stonetread_core::SubagentEnd::Failed {
                code: Some(stonetread_core::ErrorCode::TooManySteps),
                message: "too many steps".into(),
            },
        },
    ];
    let mut kinds = std::collections::BTreeSet::new();
    for event in &events {
        kinds.insert(match event {
            RunEvent::RunStarted { .. } => "run_started",
            RunEvent::RunFinished { .. } => "run_finished",
            RunEvent::RunFailed { .. } => "run_failed",
            RunEvent::StepStarted { .. } => "step_started",
            RunEvent::StepFinished { .. } => "step_finished",
            RunEvent::TextStarted { .. } => "text_started",
            RunEvent::TextDelta { .. } => "text_delta",
            RunEvent::TextFinished { .. } => "text_finished",
            RunEvent::ReasoningStarted { .. } => "reasoning_started",
            RunEvent::ReasoningDelta { .. } => "reasoning_delta",
            RunEvent::ReasoningFinished { .. } => "reasoning_finished",
            RunEvent::ToolCallStarted { .. } => "tool_call_started",
            RunEvent::ToolCallArgs { .. } => "tool_call_args",
            RunEvent::ToolCallFinished { .. } => "tool_call_finished",
            RunEvent::ToolResult { .. } => "tool_result",
            RunEvent::State { .. } => "state",
            RunEvent::Activity { .. } => "activity",
            RunEvent::ActivityPatch { .. } => "activity_patch",
            RunEvent::QuestionCard { .. } => "question_card",
            RunEvent::Custom { .. } => "custom",
            RunEvent::SubagentStarted { .. } => "subagent_started",
            RunEvent::SubagentFinished { .. } => "subagent_finished",
        });
    }
    assert_eq!(kinds.len(), 22, "one event of every kind: {kinds:?}");
    events
}

/// One moment for every row of `news`'s table, with no run in progress (a wrapping run) and
/// with one (inside it). The match fails to compile when core gains a kind of news.
fn one_of_every_news() -> Vec<ThreadMoment> {
    let mut answer = person(7);
    answer.message.question_id = Some("call-7:q1".into());
    let news = vec![
        task_change(),
        ThreadNews::Messages {
            messages: vec![person(6)],
        },
        ThreadNews::Answered {
            question: card_question(),
            answer_message: Some(answer),
        },
        ThreadNews::Answered {
            question: approval(),
            answer_message: None,
        },
        ThreadNews::ClientToolResult {
            call: "c-5".into(),
            message: stored(9, Message::tool("c-5", "ok").id("tm-1")),
        },
        ThreadNews::Closed {
            question: card_question(),
            status: QuestionStatus::Expired,
        },
    ];
    for one in &news {
        match one {
            ThreadNews::TaskChanged { .. }
            | ThreadNews::Messages { .. }
            | ThreadNews::Answered { .. }
            | ThreadNews::ClientToolResult { .. }
            | ThreadNews::Closed { .. } => {}
        }
    }
    let mut moments = Vec::new();
    for running in [None, Some("r-1")] {
        for one in &news {
            moments.push(moment(running, vec![approval()], vec![one.clone()]));
        }
    }
    moments
}

#[test]
fn i_every_event_type_the_translator_writes_fits_the_store() {
    let translator = Translator::new();
    let thread = ExecutionScope::from("t-1");
    let run = "r-1".into();
    let author = Author::new("assistant").name("Assistant");
    let scope = RunScope {
        scope: &thread,
        run_id: &run,
        author: &author,
    };
    let mut drafts: Vec<EventDraft> = one_of_every_run_event()
        .iter()
        .flat_map(|event| translator.run_event(&scope, event))
        .collect();
    drafts.extend(
        one_of_every_news()
            .iter()
            .flat_map(|at| translator.news(at)),
    );
    let written: std::collections::BTreeSet<&str> = drafts
        .iter()
        .map(|draft| draft.event_type.as_str())
        .collect();
    // The translator's tables, each type once; catch-up events are never drafts.
    let listed: std::collections::BTreeSet<&str> = [
        "RUN_STARTED",
        "RUN_FINISHED",
        "RUN_ERROR",
        "STEP_STARTED",
        "STEP_FINISHED",
        "TEXT_MESSAGE_START",
        "TEXT_MESSAGE_CONTENT",
        "TEXT_MESSAGE_END",
        "REASONING_START",
        "REASONING_MESSAGE_START",
        "REASONING_MESSAGE_CONTENT",
        "REASONING_MESSAGE_END",
        "REASONING_END",
        "TOOL_CALL_START",
        "TOOL_CALL_ARGS",
        "TOOL_CALL_END",
        "TOOL_CALL_RESULT",
        "STATE_SNAPSHOT",
        "STATE_DELTA",
        "ACTIVITY_SNAPSHOT",
        "ACTIVITY_DELTA",
        "CUSTOM",
        "SUBAGENT_STARTED",
        "SUBAGENT_FINISHED",
        "SUBAGENT_ERROR",
    ]
    .into_iter()
    .collect();
    assert_eq!(written, listed);
    for event_type in listed {
        stonetread_core::limits::check_event_type(event_type)
            .unwrap_or_else(|error| panic!("{event_type}: {error}"));
    }
}
