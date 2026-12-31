//! Checks atomic handling of answers and client tool results through the engine lifecycle.

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use serde_json::json;
use stonetread_core::{
    ClientToolResult, ErrorCode, ExecutionScope, QuestionId, QuestionStatus, RunStatus, ToolCallId,
    ToolCallStatus, ToolSpec,
};
use stonetread_engine::{Incoming, RunHandle};
use support::*;

/// `agent` for `requester` ends on these questions of its call `id`.
async fn ends_on_questions(
    h: &Harness,
    t: &ExecutionScope,
    agent: &str,
    requester: &str,
    ids: &[&str],
    questions: Vec<stonetread_core::NewQuestion>,
    status: RunStatus,
) -> RunHandle {
    let mut script: Vec<Act> = ids.iter().map(|id| call(id, "send", false)).collect();
    script.push(ends_on(status, questions));
    h.body.script(agent, script);
    let handle = h
        .a()
        .engine
        .run(ask(t, agent).requested_by(person(requester)))
        .await
        .unwrap();
    h.wait_status(&handle.run_ref(), status).await;
    h.wait_ended(&handle.run_ref(), 1).await;
    handle
}

async fn interrupted(
    h: &Harness,
    t: &ExecutionScope,
    agent: &str,
    requester: &str,
    id: &str,
) -> RunHandle {
    let call_id = ToolCallId::from(id);
    ends_on_questions(
        h,
        t,
        agent,
        requester,
        &[id],
        vec![approval(&call_id, Some(&person(requester)))],
        RunStatus::Interrupted,
    )
    .await
}

async fn with_client_call(h: &Harness, t: &ExecutionScope, agent: &str, id: &str) -> RunHandle {
    let call_id = ToolCallId::from(id);
    ends_on_questions(
        h,
        t,
        agent,
        "1",
        &[id],
        vec![client_tool(&call_id)],
        RunStatus::Succeeded,
    )
    .await
}

async fn held(h: &Harness, t: &ExecutionScope, agent: &str) -> (RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(agent, vec![Act::Hold(hold.clone())]);
    let handle = h.a().engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    (handle, hold)
}

// The harness wrapper implements ordinary answers but no atomic receipts.
#[tokio::test]
async fn unsupported_keyed_answers_never_fall_back_to_record_input() {
    let h = Harness::memory(1).await;
    let t = thread("room");
    interrupted(&h, &t, "a", "1", "c1").await;
    let worker = h.a();
    worker.store.forget();
    let error = worker
        .engine
        .answer_once(&t, "answer", vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(worker.store.count("record_input"), 0);
    assert_eq!(
        h.question(&t, &"c1".into()).await.status,
        QuestionStatus::Pending
    );
    assert_eq!(h.runs(&t).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_lets_the_queued_run_of_the_same_person_carry_on() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = interrupted(&h, &t, "a", "1", "c1").await;
    let queued = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrying.run_id, queued.run_id);
    assert_eq!(
        h.run(&queued.run_ref()).await.continues,
        Some(a.run_id.clone())
    );
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_makes_a_carrying_run_when_none_is_queued() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = interrupted(&h, &t, "a", "1", "c1").await;
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    assert_ne!(carrying.run_id, a.run_id);
    let record = h.run(&carrying.run_ref()).await;
    assert_eq!(record.continues, Some(a.run_id.clone()));
    assert_eq!(record.requested_by, Some(person("1")));
    assert_eq!(record.request, h.run(&a.run_ref()).await.request);
    h.wait_status(&carrying.run_ref(), RunStatus::Succeeded)
        .await;
}

/// `receive` gives the screen's client tools to the run it carries on, an empty list included;
/// `answer()` gives none, and its run inherits at its start (D1b).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_receive_gives_its_client_tools_to_the_run_it_carries_on() {
    for by_receive in [true, false] {
        let h = Harness::memory(1).await;
        let t = thread("t");
        let c1 = ToolCallId::from("c1");
        h.body.script(
            "a",
            vec![
                call("c1", "send", false),
                ends_on(
                    RunStatus::Interrupted,
                    vec![approval(&c1, Some(&person("1")))],
                ),
            ],
        );
        let asking = h
            .a()
            .engine
            .run(
                ask(&t, "a")
                    .requested_by(person("1"))
                    .client_tools([ToolSpec::builder("open_page")
                        .description("Opens.")
                        .parameters(json!({"type": "object"}))
                        .build()]),
            )
            .await
            .unwrap();
        h.wait_status(&asking.run_ref(), RunStatus::Interrupted)
            .await;
        h.wait_ended(&asking.run_ref(), 1).await;
        let carrier = if by_receive {
            let incoming = Incoming {
                answers: vec![approve(&c1)],
                ..Incoming::default()
            };
            let mut received = h
                .a()
                .engine
                .receive(&t, incoming, &person("1"))
                .await
                .unwrap();
            assert_empty(&received.client_tools);
            received.continued.remove(0)
        } else {
            h.a()
                .engine
                .answer(&t, vec![approve(&c1)], &person("1"))
                .await
                .unwrap()
        };
        let given = h.run(&carrier.run_ref()).await.request.client_tools;
        if by_receive {
            assert_eq!(given, Some(Vec::new()), "the screen offers none now");
        } else {
            assert_eq!(given, None, "it inherits at its start");
        }
        h.wait_status(&carrier.run_ref(), RunStatus::Succeeded)
            .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_carrying_run_starts_only_when_every_blocking_question_of_the_agent_is_answered() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (c1, c2) = (ToolCallId::from("c1"), ToolCallId::from("c2"));
    ends_on_questions(
        &h,
        &t,
        "a",
        "1",
        &["c1", "c2"],
        vec![
            approval(&c1, Some(&person("1"))),
            approval(&c2, Some(&person("1"))),
        ],
        RunStatus::Interrupted,
    )
    .await;
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrying.status, Some(RunStatus::Queued));
    let again = h
        .a()
        .engine
        .answer(&t, vec![approve(&c2)], &person("1"))
        .await
        .unwrap();
    assert_eq!(again.run_id, carrying.run_id);
    h.wait_status(&carrying.run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_tool_result_lets_the_run_carry_on() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = with_client_call(&h, &t, "a", "c1").await;
    let handles = h
        .a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new("c1", "opened")])
        .await
        .unwrap();
    assert_eq!(handles.len(), 1);
    let call = h.call(&t, &"c1".into()).await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let result = h
        .messages(&t)
        .await
        .into_iter()
        .find(|m| Some(m.seq) == call.result_seq)
        .unwrap();
    assert_eq!(result.message.content, "opened");
    assert_eq!(
        h.run(&handles[0].run_ref()).await.continues,
        Some(a.run_id.clone())
    );
    h.wait_status(&handles[0].run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_and_a_client_tool_result_in_one_request_carry_on_in_one_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (c1, c2) = (ToolCallId::from("c1"), ToolCallId::from("c2"));
    ends_on_questions(
        &h,
        &t,
        "a",
        "1",
        &["c1", "c2"],
        vec![approval(&c1, Some(&person("1"))), client_tool(&c2)],
        RunStatus::Interrupted,
    )
    .await;
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![approve(&c1)],
                tool_results: vec![ClientToolResult::new(&c2, "done")],
                ..Incoming::default()
            },
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(received.continued.len(), 1);
    h.wait_status(&received.continued[0].run_ref(), RunStatus::Succeeded)
        .await;
    assert_eq!(h.runs(&t).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_client_tool_result_is_ignored() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    with_client_call(&h, &t, "a", "c1").await;
    let first = h
        .a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new("c1", "one")])
        .await
        .unwrap();
    h.wait_status(&first[0].run_ref(), RunStatus::Succeeded)
        .await;
    let messages = h.messages(&t).await.len();
    let second = h
        .a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new("c1", "two")])
        .await
        .unwrap();
    assert_empty(&second);
    assert_eq!(h.messages(&t).await.len(), messages);
    let inputs = h.a().store.inputs();
    let ignored = &inputs.last().unwrap().ignored_tool_results;
    assert_eq!(ignored, &[ToolCallId::from("c1")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_for_an_unknown_call_is_tool_call_not_found() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    with_client_call(&h, &t, "a", "c1").await;
    let messages = h.messages(&t).await.len();
    let error = h
        .a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new("nope", "x")])
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ToolCallNotFound);
    assert_eq!(h.messages(&t).await.len(), messages);
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::AwaitingClient
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_receive_stores_nothing_not_even_its_messages() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    let messages = h.messages(&t).await.len();
    let error = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![approve(&"c1".into())],
                messages: vec![stonetread_core::Message::user("I approve")],
                ..Incoming::default()
            },
            &person("2"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(h.messages(&t).await.len(), messages);
    assert_eq!(
        h.question(&t, &"c1".into()).await.status,
        QuestionStatus::Pending
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receive_skips_an_answer_to_a_closed_question_and_keeps_the_rest() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    h.a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![approve(&"c1".into())],
                messages: vec![stonetread_core::Message::user("and one more thing").id("m-more")],
                ..Incoming::default()
            },
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(received.skipped_answers, [QuestionId::from("c1")]);
    assert_eq!(received.messages.len(), 1);
    assert_eq!(received.messages[0].author, Some(person("1")));
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|m| m.message.id == "m-more")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answer_to_a_closed_question_is_question_not_pending() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    h.a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    let runs = h.runs(&t).await.len();
    let error = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    assert_eq!(h.runs(&t).await.len(), runs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d1_all_of_a_receive_or_none() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "2", "c1").await;
    interrupted(&h, &t, "b", "1", "c2").await;
    with_client_call(&h, &t, "k", "k1").await;
    let messages = h.messages(&t).await.len();
    let error = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![approve(&"c1".into()), approve(&"c2".into())],
                tool_results: vec![ClientToolResult::new("k1", "done")],
                messages: vec![stonetread_core::Message::user("hi")],
                ..Incoming::default()
            },
            &person("2"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(h.messages(&t).await.len(), messages);
    for id in ["c1", "c2", "k1"] {
        assert_eq!(
            h.question(&t, &id.into()).await.status,
            QuestionStatus::Pending,
            "{id}"
        );
    }
    assert_eq!(
        h.call(&t, &"k1".into()).await.status,
        ToolCallStatus::AwaitingClient
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d2_a_question_closed_between_the_check_and_the_write_is_skipped() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    let store_hold = h.b().store.hold_next("record_input");
    let engine = h.b().engine.clone();
    let scope = t.clone();
    let late = tokio::spawn(async move {
        engine
            .receive(
                &scope,
                Incoming {
                    answers: vec![approve(&"c1".into())],
                    messages: vec![stonetread_core::Message::user("me too").id("m-late")],
                    ..Incoming::default()
                },
                &person("1"),
            )
            .await
    });
    store_hold.entered().await;
    h.a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    store_hold.release();
    let received = late.await.unwrap().unwrap();
    assert_eq!(received.skipped_answers, [QuestionId::from("c1")]);
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|m| m.message.id == "m-late")
    );
    let question = h.question(&t, &"c1".into()).await;
    assert_eq!(question.status, QuestionStatus::Answered);
}

crate::both!(
    d3_the_same_race_with_answer_is_question_not_pending,
    threads
);
async fn d3_the_same_race_with_answer_is_question_not_pending(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    let store_hold = h.b().store.hold_next("record_input");
    let engine = h.b().engine.clone();
    let scope = t.clone();
    let late = tokio::spawn(async move {
        engine
            .answer(&scope, vec![approve(&"c1".into())], &person("1"))
            .await
    });
    store_hold.entered().await;
    h.a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    let runs = h.runs(&t).await.len();
    store_hold.release();
    let error = late.await.unwrap().unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    assert_eq!(h.runs(&t).await.len(), runs, "nothing stored by the second");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d4_the_carrying_run_is_started_by_the_engine_that_took_the_answer() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "c1").await;
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let carrying = h
        .b()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    hold.entered().await;
    let record = h.run(&carrying.run_ref()).await;
    assert_eq!(record.lease_owner.as_deref(), Some("pod-b"));
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn d5_two_answers_for_two_agents_make_two_carrying_runs() {
    let h = Harness::memory(1).await;
    // With receive: one handle for each agent.
    let t = thread("t");
    interrupted(&h, &t, "x", "1", "cx").await;
    interrupted(&h, &t, "y", "1", "cy").await;
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![approve(&"cx".into()), approve(&"cy".into())],
                ..Incoming::default()
            },
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(received.continued.len(), 2);
    // Both carry on with the default script before the next part queues scripts for x and y.
    for handle in &received.continued {
        h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    }
    // With answer: the handle of the run that carries the first answer on.
    let u = thread("u");
    interrupted(&h, &u, "x", "1", "dx").await;
    interrupted(&h, &u, "y", "1", "dy").await;
    let (_busy, hold) = held(&h, &u, "z").await;
    let handle = h
        .a()
        .engine
        .answer(
            &u,
            vec![approve(&"dy".into()), approve(&"dx".into())],
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(h.run(&handle.run_ref()).await.agent, "y");
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receive_reads_only_persons_messages() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let error = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                messages: vec![stonetread_core::Message::assistant("not a person's")],
                ..Incoming::default()
            },
            &person("1"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_empty(&h.messages(&t).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_appended_answer_must_have_an_author() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let mut answer = stonetread_core::Message::user("yes");
    answer.question_id = Some("c1:q1".into());
    let error = h.a().engine.append(&t, vec![answer]).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_to_a_client_tool_question_is_invalid() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    with_client_call(&h, &t, "a", "c1").await;
    let error = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        h.question(&t, &"c1".into()).await.status,
        QuestionStatus::Pending
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_to_a_question_that_does_not_wait_becomes_the_persons_message() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let asked = QuestionId::posted(&c1, 1);
    h.body.script(
        "a",
        vec![
            call("c1", "work", true),
            Act::Post(posted(&c1, Some(&person("1")))),
        ],
    );
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&a.run_ref(), RunStatus::Succeeded).await;
    // Approving it is not an answer it takes.
    let refused = h
        .a()
        .engine
        .answer(
            &t,
            vec![stonetread_core::Answer::approve(asked.clone())],
            &person("1"),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let reader = h
        .a()
        .engine
        .answer(
            &t,
            vec![reply(&asked, serde_json::json!({ "pick": 2 }))],
            &person("1"),
        )
        .await
        .unwrap();
    let message = h
        .messages(&t)
        .await
        .into_iter()
        .find(|m| m.message.question_id.as_ref() == Some(&asked))
        .expect("the reply is the person's message");
    assert_eq!(message.message.content, r#"{"pick":2}"#);
    assert_eq!(message.message.author, Some(person("1")));
    assert_eq!(
        h.question(&t, &asked).await.status,
        QuestionStatus::Answered
    );
    h.wait_status(&reader.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test]
async fn a_nonblocking_reply_that_loses_a_race_obeys_the_callers_closed_question_rule() {
    for receive in [false, true] {
        let h = Harness::memory(2).await;
        let t = thread("t");
        let first = ToolCallId::from("first");
        let next = ToolCallId::from("next");
        let asked = QuestionId::posted(&first, 1);
        let other = QuestionId::posted(&next, 1);
        h.body.script(
            "a",
            vec![
                call("first", "work", true),
                Act::Post(posted(&first, Some(&person("1")))),
                call("next", "work", true),
                Act::Post(posted(&next, Some(&person("1")))),
            ],
        );
        let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
        h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;

        let pending_write = h.a().store.hold_next("record_input");
        let engine = h.a().engine.clone();
        let answers = vec![reply(&asked, json!("late")), reply(&other, json!("second"))];
        let scope = t.clone();
        let delayed = tokio::spawn(async move {
            if receive {
                engine
                    .receive(
                        &scope,
                        Incoming {
                            answers,
                            ..Incoming::default()
                        },
                        &person("1"),
                    )
                    .await
                    .map(|outcome| outcome.skipped_answers)
            } else {
                engine
                    .answer(&scope, answers, &person("1"))
                    .await
                    .map(|_| Vec::new())
            }
        });
        pending_write.entered().await;
        h.b()
            .engine
            .answer(&t, vec![reply(&asked, json!("first"))], &person("1"))
            .await
            .unwrap();
        pending_write.release();
        let result = delayed.await.unwrap();
        if receive {
            assert_eq!(result.unwrap(), [asked]);
            assert_eq!(
                h.question(&t, &other).await.status,
                QuestionStatus::Answered
            );
        } else {
            assert_eq!(result.unwrap_err().code(), ErrorCode::QuestionNotPending);
            assert_eq!(h.question(&t, &other).await.status, QuestionStatus::Pending);
        }
        assert!(
            h.messages(&t)
                .await
                .iter()
                .all(|m| m.message.content != "late")
        );
    }
}

#[tokio::test]
async fn a_message_classified_as_ordinary_keeps_its_link_when_the_question_opens() {
    let h = Setup::new(2)
        .may_answer(std::sync::Arc::new(|_, _, _| Box::pin(async { Ok(false) })))
        .memory()
        .await;
    let t = thread("t");
    let call_id = ToolCallId::from("c");
    let asked = QuestionId::posted(&call_id, 1);
    let mut message = said("1", "linked");
    message.question_id = Some(asked.clone());

    let pending_write = h.a().store.hold_next("record_input");
    let engine = h.a().engine.clone();
    let scope = t.clone();
    let delayed = tokio::spawn(async move { engine.append(&scope, vec![message]).await });
    pending_write.entered().await;
    h.body.script(
        "a",
        vec![call("c", "work", true), Act::Post(posted(&call_id, None))],
    );
    let run = h.b().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    pending_write.release();
    delayed.await.unwrap().unwrap();

    assert_eq!(h.question(&t, &asked).await.status, QuestionStatus::Pending);
    let messages = h.messages(&t).await;
    let linked = messages
        .iter()
        .find(|m| m.message.content == "linked")
        .unwrap();
    assert_eq!(linked.message.question_id.as_ref(), Some(&asked));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_an_unknown_grant_is_ok() {
    let h = Harness::memory(1).await;
    h.a()
        .engine
        .revoke_grant(stonetread_core::GrantId(42), &person("1"))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_tool_result_keeps_the_screens_message_id() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    with_client_call(&h, &t, "a", "c1").await;
    let mut result = ClientToolResult::new("c1", "opened");
    result.message_id = Some("m-screen".into());
    h.a()
        .engine
        .receive(
            &t,
            Incoming {
                tool_results: vec![result],
                ..Incoming::default()
            },
            &person("1"),
        )
        .await
        .unwrap();
    let message = h
        .messages(&t)
        .await
        .into_iter()
        .find(|m| m.message.id == "m-screen")
        .expect("the tool message is stored under the screen's id");
    assert_eq!(message.message.author, None);
    assert_eq!(message.run_id, None);
    assert_eq!(message.message.content, "opened");
    let question = h.question(&t, &"c1".into()).await;
    assert_eq!(question.status, QuestionStatus::Answered);
    let null = stonetread_core::Answer::reply("c1", serde_json::Value::Null).to_stored();
    assert_eq!(question.answer, Some(null));
    let call = h.call(&t, &"c1".into()).await;
    assert_eq!(
        (call.status, call.result_seq),
        (ToolCallStatus::Succeeded, Some(message.seq))
    );
    let news: Vec<_> = h
        .events(&t)
        .await
        .into_iter()
        .flat_map(|event| {
            let mut kinds = vec![event.payload["kind"].clone()];
            kinds.extend(
                event.payload["news"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|item| item["kind"].clone()),
            );
            kinds
        })
        .filter(|kind| kind == "client_tool_result")
        .collect();
    assert_eq!(news.len(), 1, "told once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answer_with_no_answers_is_invalid_argument() {
    let h = Harness::memory(1).await;
    let error = h
        .a()
        .engine
        .answer(&thread("t"), Vec::new(), &person("1"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn hook_timeout_refuses_stalled_answer_checks_without_recording_input() {
    use std::time::Duration;

    let hold = Hold::new();
    let policy = hold.clone();
    let h = Setup::new(1)
        .settings(|s| s.limits.hook_timeout = Some(Duration::from_millis(20)))
        .may_answer(std::sync::Arc::new(move |_, _, _| {
            let policy = policy.clone();
            Box::pin(async move {
                policy.wait().await;
                Ok(true)
            })
        }))
        .memory()
        .await;
    let t = thread("t");
    interrupted(&h, &t, "a", "1", "approval").await;
    with_client_call(&h, &t, "b", "client").await;
    let before = h.messages(&t).await;
    let by = person("1");
    let engine = &h.a().engine;
    let deadline = Duration::from_secs(2);
    let answer = engine.answer(&t, vec![approve(&"approval".into())], &by);
    let refused = tokio::time::timeout(deadline, answer)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::AnswerNotAllowed);
    let input = Incoming {
        tool_results: vec![ClientToolResult::new("client", "opened")],
        messages: vec![said("1", "with the result")],
        ..Incoming::default()
    };
    let refused = tokio::time::timeout(deadline, engine.receive(&t, input, &by))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(h.messages(&t).await, before);
    assert_eq!(h.runs(&t).await.len(), 2);
    let questions = h.questions(&t).await;
    assert_eq!(questions.len(), 2);
    for question in questions {
        assert_eq!(question.status, QuestionStatus::Pending);
    }
    hold.release();
    let resumed = engine
        .answer(&t, vec![approve(&"approval".into())], &by)
        .await
        .unwrap();
    h.wait_status(&resumed.run_ref(), RunStatus::Succeeded)
        .await;
}

/// A `may_answer` that allows only user 1, recording what it is given.
fn only_one(
    seen: std::sync::Arc<
        std::sync::Mutex<
            Vec<(
                stonetread_core::PendingQuestion,
                stonetread_core::Answer,
                stonetread_core::Author,
            )>,
        >,
    >,
) -> std::sync::Arc<stonetread_core::MayAnswerFn> {
    use futures::FutureExt;
    std::sync::Arc::new(move |question, answer, by| {
        seen.lock()
            .unwrap()
            .push((question.clone(), answer.clone(), by.clone()));
        futures::future::ready(Ok(by == &person("1"))).boxed()
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn may_answer_also_checks_a_client_tool_result() {
    let seen = std::sync::Arc::default();
    let h = Setup::new(1)
        .may_answer(only_one(std::sync::Arc::clone(&seen)))
        .memory()
        .await;
    let t = thread("t");
    with_client_call(&h, &t, "a", "c1").await;
    let incoming = |content: &str| Incoming {
        tool_results: vec![ClientToolResult::new("c1", content)],
        messages: vec![said("2", "with the result")],
        ..Incoming::default()
    };
    // By user 2: refused, nothing stored.
    let refused = h
        .a()
        .engine
        .receive(&t, incoming("opened"), &person("2"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::AwaitingClient
    );
    assert!(
        h.messages(&t)
            .await
            .iter()
            .all(|m| m.message.content != "with the result")
    );
    {
        let seen = seen.lock().unwrap();
        let (question, answer, by) = seen.last().unwrap();
        assert_eq!(question.kind, stonetread_core::QuestionKind::ClientTool);
        assert_eq!(
            answer,
            &stonetread_core::Answer::reply(
                QuestionId::for_call(&"c1".into()),
                serde_json::json!("opened")
            )
        );
        assert_eq!(by, &person("2"));
    }
    // By user 1: stored.
    h.a()
        .engine
        .receive(&t, incoming("opened"), &person("1"))
        .await
        .unwrap();
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Succeeded
    );
    // A second result for the same call is ignored, and may_answer is not asked.
    let asked = seen.lock().unwrap().len();
    h.a()
        .engine
        .receive(&t, incoming("again"), &person("2"))
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), asked);

    // With may_answer, a result with no person (submit_tool_results) is accepted unasked.
    let t2 = thread("t2");
    with_client_call(&h, &t2, "b", "c2").await;
    let asked = seen.lock().unwrap().len();
    h.a()
        .engine
        .submit_tool_results(&t2, vec![ClientToolResult::new("c2", "opened")])
        .await
        .unwrap();
    assert_eq!(
        h.call(&t2, &"c2".into()).await.status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(seen.lock().unwrap().len(), asked);

    // Without may_answer, user 2's result is stored.
    let plain = Harness::memory(1).await;
    with_client_call(&plain, &t, "a", "c1").await;
    plain
        .a()
        .engine
        .receive(&t, incoming("opened"), &person("2"))
        .await
        .unwrap();
    assert_eq!(
        plain.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Succeeded
    );
}

// ---- the review of 2026-11-17, item 3: who let a call through is the engine's to write ----

/// All entry points reject engine-only fields and unsupported file replies
/// before writing anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_from_outside_may_not_say_who_let_a_call_through() {
    use stonetread_core::{AllowedBy, FileRef, Message};
    let file = FileRef::new("sample", 3, "sample.csv", "text/csv", 21).unwrap();
    let mut forged_result = Message::user("d");
    forged_result.deliverables.push(file.clone());
    let forged = [
        (forged_result, "`deliverables`"),
        (
            Message::user("").question_id("q").attachment(file),
            "`question_id`",
        ),
        (
            Message::user("a").allowed_by(AllowedBy::Approval),
            "`allowed_by`",
        ),
        (
            Message::user("b").approved_by(person("boss")),
            "`approved_by`",
        ),
        (
            Message::user("c")
                .allowed_by(AllowedBy::Grant)
                .approved_by(person("boss")),
            "`allowed_by` and `approved_by`",
        ),
    ];
    let h = Harness::memory(1).await;
    for (message, field) in forged {
        let message = message.author(person("1"));
        let refused = |error: stonetread_core::Error, via: &str| {
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{via}: {error}");
            assert!(error.message().contains(field), "{via}: {error}");
        };
        let t = thread("t");
        refused(
            h.a()
                .engine
                .append(&t, vec![message.clone()])
                .await
                .unwrap_err(),
            "append",
        );
        refused(
            h.a()
                .engine
                .run(ask(&t, "a").message(message.clone()))
                .await
                .unwrap_err(),
            "run",
        );
        refused(
            h.a()
                .engine
                .receive(
                    &t,
                    Incoming {
                        messages: vec![message],
                        ..Incoming::default()
                    },
                    &person("1"),
                )
                .await
                .unwrap_err(),
            "receive",
        );
        assert_empty(&h.messages(&t).await);
    }
}

#[tokio::test]
async fn a_thread_offer_refuses_always_before_recording_any_input() {
    use stonetread_core::{GrantQuery, Remember, RememberOffer};

    let h = Harness::memory(1).await;
    let t = thread("limited");
    let by = person("1");
    let mut question = approval(&"c".into(), Some(&by));
    question.body.remember = Some(RememberOffer::new("send"));
    ends_on_questions(
        &h,
        &t,
        "a",
        "1",
        &["c"],
        vec![question],
        RunStatus::Interrupted,
    )
    .await;
    let answer = approve(&"c".into()).remember(Remember::Always);
    let before = h.messages(&t).await.len();
    let engine = &h.a().engine;
    assert_eq!(
        engine
            .answer(&t, vec![answer.clone()], &by)
            .await
            .err()
            .unwrap()
            .code(),
        ErrorCode::RememberNotOffered
    );
    let incoming = Incoming {
        answers: vec![answer],
        messages: vec![stonetread_core::Message::user("extra")],
        ..Incoming::default()
    };
    assert_eq!(
        engine.receive(&t, incoming, &by).await.unwrap_err().code(),
        ErrorCode::RememberNotOffered
    );
    assert_eq!(
        h.question(&t, &"c".into()).await.status,
        QuestionStatus::Pending
    );
    assert_eq!(h.messages(&t).await.len(), before);
    assert_eq!(engine.grants(&GrantQuery::new()).await.unwrap().len(), 0);
}
