//! Groups 4.5 and 4.6: questions that wait and that do not, who reads the answer, the two
//! shapes of a question a tool leaves, and their keys.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, ErrorCode, ExecutionScope, Outcome, QuestionId, QuestionKind, QuestionStatus, Role,
    RunStatus, ToolCallStatus, ToolSpec, tools::ask_user,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{counting, held, posting, send_mail};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn mail_call() -> Reply {
    Reply::call(
        "send_mail",
        json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
    )
}

#[tokio::test]
async fn the_agents_next_run_runs_the_approved_call_first_then_reads_new_messages() {
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("보냈습니다");
    let (mail, sent) = send_mail();
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("assistant").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let me = person("1");
    let result = h
        .a()
        .engine
        .run(
            ask(&t, "assistant")
                .message(said("1", "팀에 회의 취소 메일 보내 줘"))
                .requested_by(me.clone()),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let asks = interrupts(&result);
    assert_eq!(sent.get(), 0);
    let waiting = h
        .a()
        .engine
        .run(ask(&t, "assistant").message(said("1", "제목에 [공지]를 붙여 줘")))
        .await
        .unwrap();
    assert_eq!(h.run(&waiting.run_ref()).await.status, RunStatus::Queued);
    let resumed = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &me)
        .await
        .unwrap();
    assert_eq!(resumed.run_ref().run_id, waiting.run_ref().run_id);
    let result = resumed.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "보냈습니다");
    assert_eq!(sent.get(), 1);
    assert_eq!(model.requests().len(), 2);
    assert!(mentions(&model.requests()[1], "[공지]"));
    let again = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &me)
        .await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::QuestionNotPending);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn while_an_approval_is_open_the_agents_runs_wait_and_others_go_on() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .script("a", [mail_call()])
        .script("b", [Reply::text("b 답")]);
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent_own("a").tool(mail).build().unwrap())
            .agent(agent_own("b").build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let a = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let b = h.a().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(b.wait().await.unwrap().text(), "b 답");
    assert_eq!(h.run(&a.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn waiting_ask_user_ends_the_run_and_the_answer_is_its_result() {
    let model = ScriptedProvider::new()
        .then_call(
            "ask_user",
            json!({"question": "언제가 좋아요?", "wait": true}),
        )
        .then_text("화요일로 잡겠습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let asked = interrupts(&result).remove(0);
    assert_eq!(asked.kind, QuestionKind::Input);
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(asked.id.clone(), json!("화요일"))],
            &person("minsu"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert!(
        results(&model.requests()[1]).contains(&(call.tool_call_id.to_string(), "화요일".into()))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn ask_user_without_wait_is_asked_at_once_and_the_run_goes_on() {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "어느 쪽?", "wait": false}))
        .then_text("물어 두었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let id = QuestionId::posted(&call.tool_call_id, 1);
    let content = format!(
        "Asked (question {id}). If the person answers, the answer comes later as a message; go on with what you can do without it."
    );
    assert!(results(&model.requests()[1]).contains(&(call.tool_call_id.to_string(), content)));
    let question = h.question(&t, &id).await;
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(!question.blocking);
    assert_eq!(result.pending_questions.len(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_answer_is_read_by_the_asking_run_at_its_next_step() {
    let building = support::Hold::new();
    let (build, _) = held("build", &building);
    let (deploy, _) = counting("deploy");
    let model = ScriptedProvider::new()
        .then_call(
            "ask_user",
            json!({"question": "스테이징부터 할까요?", "wait": false}),
        )
        .then_call("build", json!({}))
        .then_call("deploy", json!({"env": "staging"}))
        .then_text("스테이징에 배포했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("deployer")
                .tool(build)
                .tool(deploy)
                .tool(ask_user())
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let me = person("1");
    let run = h
        .a()
        .engine
        .run(ask(&t, "deployer").message(said("1", "릴리스 준비해서 배포해 줘")))
        .await
        .unwrap();
    building.entered().await;
    let question = h
        .questions(&t)
        .await
        .into_iter()
        .find(|question| question.status == QuestionStatus::Pending)
        .unwrap();
    let reader = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(question.question_id, json!("스테이징부터"))],
            &me,
        )
        .await
        .unwrap();
    assert_eq!(reader.run_ref().run_id, run.run_ref().run_id);
    building.release();
    let result = run.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    let seen = |i: usize| mentions(&model.requests()[i], "스테이징부터");
    assert!(!seen(1) && seen(2));
    assert_eq!(model.remaining(), 0);
}

/// `a` asks without waiting for minsu, with a client tool, and ends; returns the question.
async fn asked_and_ended(
    model: &ScriptedProvider,
    agents: Vec<stonetread_core::Agent>,
) -> (
    Harness,
    ExecutionScope,
    QuestionId,
    stonetread_engine::RunHandle,
) {
    let mut parts = Parts::new(model);
    for agent in agents {
        parts = parts.agent(agent);
    }
    let h = Harness::agents(1, parts).await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "준비해 줘"))
                .requested_by(person("minsu"))
                .client_tools([ToolSpec::builder("open_page")
                    .description("Opens.")
                    .parameters(json!({"type": "object"}))
                    .build()]),
        )
        .await
        .unwrap();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    (h, t, QuestionId::posted(&call.tool_call_id, 1), run)
}

fn asking_agent() -> stonetread_core::Agent {
    agent_own("a").tool(ask_user()).build().unwrap()
}

#[tokio::test]
async fn an_answer_after_the_asking_run_ended_is_read_by_a_new_run_that_carries_it_on() {
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            Reply::text("왼쪽으로 하겠습니다"),
        ],
    );
    let (h, t, id, asking) = asked_and_ended(&model, vec![asking_agent()]).await;
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    reader.wait().await.unwrap();
    let record = h.run(&reader.run_ref()).await;
    assert_eq!(record.continues, Some(asking.run_ref().run_id));
    assert_eq!(record.requested_by, Some(person("minsu")));
    assert_eq!(record.request.client_tools, None, "the store made it");
    assert!(model.requests()[2].tool_names().contains(&"open_page"));
    assert!(mentions(&model.requests()[2], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_answer_is_read_by_the_same_persons_running_run() {
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            Reply::call("work", json!({})),
            Reply::text("왼쪽으로 했습니다"),
        ],
    );
    let (h, t, id, _) = asked_and_ended(
        &model,
        vec![agent_own("a").tool(ask_user()).tool(work).build().unwrap()],
    )
    .await;
    let later = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    hold.entered().await;
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    assert_eq!(reader.run_ref().run_id, later.run_ref().run_id);
    hold.release();
    later.wait().await.unwrap();
    assert!(!mentions(&model.requests()[2], "왼쪽"));
    assert!(mentions(&model.requests()[3], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_answer_is_read_by_the_same_persons_queued_run() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .script(
            "a",
            [
                Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
                Reply::text("물어 두었습니다"),
                Reply::text("왼쪽으로 했습니다"),
            ],
        )
        .script("b", [mail_call()]);
    let (h, t, id, _) = asked_and_ended(
        &model,
        vec![asking_agent(), agent_own("b").tool(mail).build().unwrap()],
    )
    .await;
    // b's open approval holds the thread's runs of b only; a's queued run waits behind a
    // running b, made to wait by holding its start.
    let start = h.a().store.hold_next("begin_step");
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("minsu")))
        .await
        .unwrap();
    start.entered().await;
    let queued = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("minsu")))
        .await
        .unwrap();
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    assert_eq!(reader.run_ref().run_id, queued.run_ref().run_id);
    start.release();
    b.wait().await.unwrap();
    queued.wait().await.unwrap();
    assert!(mentions(&model.requests_for("a")[2], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_queued_reader_picked_by_an_approval_carries_the_step_on() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            mail_call(),
            Reply::text("보냈고, 왼쪽으로 했습니다"),
        ],
    );
    // Q1 posts a question that does not wait and ends.
    let (h, t, id, q1) = asked_and_ended(
        &model,
        vec![agent_own("a").tool(ask_user()).tool(mail).build().unwrap()],
    )
    .await;
    // Q2, of the same agent and person, ends on `send_mail`'s approval.
    let q2 = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "메일 보내 줘"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    let asks = interrupts(&q2.wait().await.unwrap());
    assert_eq!(asks.len(), 1);
    // The answer to Q1's question queues a reader, which waits behind the open approval (O3).
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    let queued = h.run(&reader.run_ref()).await;
    assert_eq!(queued.status, RunStatus::Queued);
    assert_eq!(queued.continues, Some(q1.run_ref().run_id));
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
    assert_eq!(carrier.run_ref().run_id, reader.run_ref().run_id);
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Succeeded);
    let record = h.run(&carrier.run_ref()).await;
    assert_eq!(record.continues, Some(q2.run_ref().run_id), "core C1");
    assert_eq!(sent.get(), 1, "the reader ran the approved call");
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let request = &model.requests_for("a")[3];
    assert!(mentions(request, "왼쪽"), "the answer to Q1's question");
    assert!(
        results(request)
            .iter()
            .any(|(id, _)| id == call.tool_call_id.as_str()),
        "the carried call's result"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_re_pointed_reader_takes_the_new_asking_runs_client_tools() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            mail_call(),
            Reply::text("보냈고, 왼쪽으로 했습니다"),
        ],
    );
    // Q1 offered `open_page`, posted a question that does not wait and ended.
    let (h, t, id, q1) = asked_and_ended(
        &model,
        vec![agent_own("a").tool(ask_user()).tool(mail).build().unwrap()],
    )
    .await;
    // Q2, of the same agent and person, offers `close_page` and ends on an approval.
    let q2 = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(said("minsu", "메일 보내 줘"))
                .requested_by(person("minsu"))
                .client_tools([ToolSpec::builder("close_page")
                    .description("Closes.")
                    .parameters(json!({"type": "object"}))
                    .build()]),
        )
        .await
        .unwrap();
    let asks = interrupts(&q2.wait().await.unwrap());
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    assert_eq!(
        h.run(&reader.run_ref()).await.continues,
        Some(q1.run_ref().run_id)
    );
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
    assert_eq!(carrier.run_ref().run_id, reader.run_ref().run_id);
    carrier.wait().await.unwrap();
    assert_eq!(
        h.run(&carrier.run_ref()).await.continues,
        Some(q2.run_ref().run_id),
        "re-pointed (core C1)"
    );
    let requests = model.requests_for("a");
    let offered = requests[3].tool_names();
    assert!(offered.contains(&"close_page"), "{offered:?}");
    assert!(!offered.contains(&"open_page"), "{offered:?}");
    assert_eq!(model.remaining(), 0);
}

/// Step 0 of the continuation plan (`pick_carrying`): `answer()` with two answers, the first to
/// a question of agent `a` that does not wait and the second to agent `b`'s approval. The handle
/// is that of the run that reads the first answer.
#[tokio::test]
async fn answer_with_two_answers_returns_the_run_that_carries_the_first() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .script(
            "a",
            [
                Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
                Reply::text("물어 두었습니다"),
                Reply::text("왼쪽으로 하겠습니다"),
            ],
        )
        .script("b", [mail_call(), Reply::text("보냈습니다")]);
    let (h, t, id, asking) = asked_and_ended(
        &model,
        vec![asking_agent(), agent_own("b").tool(mail).build().unwrap()],
    )
    .await;
    let mailing = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .message(said("minsu", "메일 보내 줘"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap();
    let asks = interrupts(&mailing.wait().await.unwrap());
    let handle = h
        .a()
        .engine
        .answer(
            &t,
            vec![
                Answer::reply(id, json!("왼쪽")),
                Answer::approve(asks[0].id.clone()),
            ],
            &person("minsu"),
        )
        .await
        .unwrap();
    let reader = h.run(&handle.run_ref()).await;
    assert_eq!(reader.agent.as_str(), "a");
    assert_eq!(reader.continues, Some(asking.run_ref().run_id));
    handle.wait().await.unwrap();
    wait_until("both runs to end", || async {
        h.runs(&t).await.iter().all(|run| run.status.is_finished())
    })
    .await;
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn another_persons_run_never_reads_the_answer() {
    let hold = support::Hold::new();
    let (work, _) = held("work", &hold);
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            Reply::call("work", json!({})),
            Reply::text("수진 일 끝"),
            Reply::text("왼쪽으로 했습니다"),
        ],
    );
    let (h, t, id, asking) = asked_and_ended(
        &model,
        vec![agent_own("a").tool(ask_user()).tool(work).build().unwrap()],
    )
    .await;
    let sujins = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("sujin")))
        .await
        .unwrap();
    hold.entered().await;
    let reader = h
        .a()
        .engine
        .answer(&t, vec![Answer::reply(id, json!("왼쪽"))], &person("minsu"))
        .await
        .unwrap();
    assert_ne!(reader.run_ref().run_id, sujins.run_ref().run_id);
    hold.release();
    sujins.wait().await.unwrap();
    reader.wait().await.unwrap();
    let record = h.run(&reader.run_ref()).await;
    assert_eq!(record.continues, Some(asking.run_ref().run_id));
    let a = model.requests_for("a");
    assert!(!mentions(&a[2], "왼쪽") && !mentions(&a[3], "왼쪽"));
    assert!(mentions(&a[4], "왼쪽"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_open_question_that_does_not_wait_holds_nothing() {
    let model = ScriptedProvider::new().script(
        "a",
        [
            Reply::call("ask_user", json!({"question": "어느 쪽?", "wait": false})),
            Reply::text("물어 두었습니다"),
            Reply::text("다음 일"),
        ],
    );
    let (h, t, _, _) = asked_and_ended(&model, vec![asking_agent()]).await;
    let next = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_ne!(h.run(&next.run_ref()).await.status, RunStatus::Queued);
    next.wait().await.unwrap();
    assert_eq!(model.remaining(), 0);
}

async fn ask_user_is_blocking(
    tool: stonetread_core::tools::AskUser,
    arguments: serde_json::Value,
    expected: bool,
) -> bool {
    let mut model = ScriptedProvider::new().then_call("ask_user", arguments);
    if !expected {
        // A question that does not wait lets the run take its next reply.
        model = model.then_text("ok");
    }
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(model.remaining(), 0);
    let blocking = matches!(result.outcome, Outcome::Interrupted(_));
    assert_eq!(h.questions(&t).await[0].blocking, blocking);
    blocking
}

#[tokio::test]
async fn ask_user_without_a_wait_argument_waits() {
    assert!(ask_user_is_blocking(ask_user(), json!({"question": "?"}), true).await);
}

#[tokio::test]
async fn ask_user_fixed_to_wait_or_not_ignores_the_argument() {
    assert!(
        ask_user_is_blocking(
            ask_user().always_wait(),
            json!({"question": "?", "wait": false}),
            true
        )
        .await
    );
    assert!(
        !ask_user_is_blocking(
            ask_user().never_wait(),
            json!({"question": "?", "wait": true}),
            false
        )
        .await
    );
}

// ---- 4.6 ----

#[tokio::test]
async fn ask_user_without_wait_writes_question_result_and_card_in_one_write() {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question": "어느 쪽?", "wait": false}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(ask_user()).build().unwrap()),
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
    assert_eq!(h.a().store.count("post_question"), 1);
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    let id = QuestionId::posted(&call.tool_call_id, 1);
    // One write: the question, its card, and the call's result.
    assert_eq!(
        h.a().store.posts(),
        [(true, stonetread_core::MessageId::from(format!("card-{id}")))]
    );
    let messages = h.messages(&t).await;
    let card = messages
        .iter()
        .find(|stored| stored.message.id.as_str() == format!("card-{id}"))
        .unwrap();
    assert_eq!(card.message.role, Role::Activity);
    let result = messages
        .iter()
        .find(|stored| Some(stored.seq) == call.result_seq)
        .unwrap();
    assert_eq!(result.message.role, Role::Tool);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tools_question_is_written_when_posted_and_its_result_when_it_returns() {
    let hold = support::Hold::new();
    let (plan, _) = posting("plan_release", 1, Some(hold.clone()));
    let model = ScriptedProvider::new()
        .then_call("plan_release", json!({}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(plan).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let call = calls_named(&h, &t, "plan_release").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Running);
    let id = QuestionId::posted(&call.tool_call_id, 1);
    assert_eq!(h.question(&t, &id).await.status, QuestionStatus::Pending);
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.id.as_str() == format!("card-{id}"))
    );
    assert!(call.result_seq.is_none());
    hold.release();
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "plan_release").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert!(call.result_seq.is_some());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_nth_question_of_a_call_is_keyed_call_q_n() {
    let (plan, _) = posting("plan_release", 3, None);
    let model = ScriptedProvider::new()
        .then_call("plan_release", json!({}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(plan).build().unwrap()),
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
    let call = calls_named(&h, &t, "plan_release").await.remove(0);
    let mut keys: Vec<String> = h
        .questions(&t)
        .await
        .into_iter()
        .map(|question| question.question_id.to_string())
        .collect();
    keys.sort();
    let expected: Vec<String> = (1..=3)
        .map(|n| QuestionId::posted(&call.tool_call_id, n).to_string())
        .collect();
    assert_eq!(keys, expected);
    assert_eq!(model.remaining(), 0);
}

async fn posted_then_killed(
    idempotent: bool,
) -> (
    Harness,
    ExecutionScope,
    ScriptedProvider,
    stonetread_engine::RunHandle,
) {
    posted_then_killed_on(Backend::Memory, idempotent)
        .await
        .unwrap()
}

async fn posted_then_killed_on(
    backend: Backend,
    idempotent: bool,
) -> Option<(
    Harness,
    ExecutionScope,
    ScriptedProvider,
    stonetread_engine::RunHandle,
)> {
    let hold = support::Hold::new();
    let (plan, _) = posting("plan_release", 1, Some(hold.clone()));
    let plan = if idempotent { plan.idempotent() } else { plan };
    let model = ScriptedProvider::new()
        .then_call("plan_release", json!({}))
        .then_text("ok");
    let h = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").tool(plan).build().unwrap()),
    )
    .await?;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    Some((h, t, model, run))
}

crate::both!(a_call_run_again_asks_the_same_questions_and_makes_no_new_one);
async fn a_call_run_again_asks_the_same_questions_and_makes_no_new_one(backend: Backend) {
    let Some((h, t, model, run)) = posted_then_killed_on(backend, true).await else {
        return;
    };
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "plan_release").await.remove(0);
    assert_eq!(call.retries, 1);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let questions = h.questions(&t).await;
    assert_eq!(questions.len(), 1);
    assert_eq!(
        questions[0].question_id,
        QuestionId::posted(&call.tool_call_id, 1)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_question_posted_before_a_crash_stays_open_and_the_call_is_unknown() {
    let (h, t, model, run) = posted_then_killed(false).await;
    run.wait().await.unwrap();
    let call = calls_named(&h, &t, "plan_release").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    let question = h
        .question(&t, &QuestionId::posted(&call.tool_call_id, 1))
        .await;
    assert_eq!(question.status, QuestionStatus::Pending);
    assert!(
        results(&model.requests()[1])
            .iter()
            .any(|(_, content)| content.starts_with("The result of this call is unknown"))
    );
    assert_eq!(model.remaining(), 0);
}
