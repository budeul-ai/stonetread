//! Checks how answers to agent questions reach the same transaction through `answer()`,
//! `receive()`, or `append()`.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, AnswerKind, Author, ErrorCode, ExecutionScope, GrantQuery, MayAnswerFn,
    Message, PendingQuestion, PermissionDecision, QuestionKind, QuestionStatus, Remember, ToolSpec,
    tools::ask_user,
};
use stonetread_engine::Incoming;
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{push, reading_cx, schema, send_mail};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

fn minsu() -> Author {
    person("minsu")
}
fn sujin() -> Author {
    person("sujin")
}
fn jiyoung() -> Author {
    person("jiyoung")
}

#[derive(Clone, Copy, PartialEq)]
enum Path {
    P1,
    P2,
}

/// Answers with one path; `Ok` when the answer was taken.
async fn answer_by(
    h: &Harness,
    t: &ExecutionScope,
    path: Path,
    answer: Answer,
    by: &Author,
) -> Result<(), ErrorCode> {
    match path {
        Path::P1 => h
            .a()
            .engine
            .answer(t, vec![answer], by)
            .await
            .map(|_| ())
            .map_err(|e| e.code()),
        Path::P2 => h
            .a()
            .engine
            .receive(
                t,
                Incoming {
                    answers: vec![answer],
                    ..Incoming::default()
                },
                by,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.code()),
    }
}

/// What a test question comes from.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    /// A toolset call on jiyoung's account, asked by minsu.
    Own,
    /// A server tool's approval, asked by minsu.
    Req,
    /// An approval in a run nobody asked for, no owner.
    NoOne,
    /// A gate's input, asked by minsu.
    In,
    /// A waiting `ask_user`, asked by minsu.
    AskUser,
    /// A question that does not wait, asked by minsu.
    Post,
}

/// A harness whose single run of `a` left the question; returns it.
async fn asked(
    kind: Asked,
    may_answer: Option<Arc<MayAnswerFn>>,
) -> (Harness, ExecutionScope, PendingQuestion, ScriptedProvider) {
    let notion = TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(jiyoung());
    let (mail, _) = send_mail();
    let input = reading_cx("deploy", schema(&[]))
        .0
        .gate(|_args, _cx| PermissionDecision::input("어디로?", json!({"type": "string"})));
    let reply = match kind {
        Asked::Own => Reply::call("notion__create_page", json!({"title": "x"})),
        Asked::Req | Asked::NoOne => {
            Reply::call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        }
        Asked::In => Reply::call("deploy", json!({})),
        Asked::AskUser => Reply::call("ask_user", json!({"question": "언제?", "wait": true})),
        Asked::Post => Reply::call("ask_user", json!({"question": "언제?", "wait": false})),
    };
    let mut model = ScriptedProvider::new().then(reply);
    if kind == Asked::Post {
        model = model.then_text("물어 두었습니다");
    }
    let agent = agent("a")
        .toolset(notion)
        .tool(mail)
        .tool(input)
        .tool(ask_user())
        .build()
        .unwrap();
    let mut setup = Setup::new(1).agents(Parts::new(&model).agent(agent));
    if let Some(rule) = may_answer {
        setup = setup.may_answer(rule);
    }
    let h = setup.memory().await;
    let t = thread("t");
    let mut request = ask(&t, "a");
    if kind != Asked::NoOne {
        request = request
            .message(Message::user("해 줘").author(minsu()))
            .requested_by(minsu());
    }
    let result = h
        .a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let question = if kind == Asked::Post {
        result.pending_questions[0].clone()
    } else {
        interrupts(&result).remove(0)
    };
    assert_eq!(model.remaining(), 0);
    (h, t, question, model)
}

fn yes(question: &PendingQuestion) -> Answer {
    match question.kind {
        QuestionKind::Input => Answer::reply(question.id.clone(), json!("x")),
        _ => Answer::approve(question.id.clone()),
    }
}

/// Who of minsu, sujin and jiyoung may answer `kind`'s question on `path` (each tried on a fresh
/// thread, refusals first so a taken answer does not close the question for the others).
async fn takers(
    kind: Asked,
    path: Path,
    may_answer: Option<Arc<MayAnswerFn>>,
) -> Vec<&'static str> {
    let mut taken = Vec::new();
    for (name, by) in [
        ("minsu", minsu()),
        ("sujin", sujin()),
        ("jiyoung", jiyoung()),
    ] {
        let (h, t, question, model) = Box::pin(asked(kind, may_answer.clone())).await;
        // The carrying run of a taken answer takes this reply.
        model.queue(Reply::text("ok"));
        match Box::pin(answer_by(&h, &t, path, yes(&question), &by)).await {
            Ok(()) => {
                taken.push(name);
                wait_until("the carrier to take its reply", || async {
                    model.remaining() == 0
                })
                .await;
            }
            Err(code) => {
                assert_eq!(code, ErrorCode::AnswerNotAllowed, "{name}");
                // Refused: no carrier, so its reply is left (4.1's rule, said here).
                assert_eq!(model.remaining(), 1, "{name}");
                h.overdrawn_ok();
            }
        }
    }
    taken
}

#[tokio::test]
async fn d1_the_owner_answers_an_owned_approval_and_nobody_else() {
    for path in [Path::P1, Path::P2] {
        assert_eq!(takers(Asked::Own, path, None).await, ["jiyoung"]);
    }
}

#[tokio::test]
async fn d2_without_an_owner_the_requester_answers() {
    for path in [Path::P1, Path::P2] {
        assert_eq!(takers(Asked::Req, path, None).await, ["minsu"]);
    }
}

#[tokio::test]
async fn d3_with_neither_nobody_answers_by_default() {
    for path in [Path::P1, Path::P2] {
        assert_empty(&takers(Asked::NoOne, path, None).await);
    }
}

#[tokio::test]
async fn d4_a_gates_input_and_a_retry_are_answered_like_an_approval() {
    assert_eq!(takers(Asked::In, Path::P1, None).await, ["minsu"]);
}

#[tokio::test]
async fn d5_questions_that_do_not_gate_a_call_are_answered_by_anyone() {
    for path in [Path::P1, Path::P2] {
        assert!(takers(Asked::AskUser, path, None).await.contains(&"sujin"));
    }
    assert!(takers(Asked::Post, Path::P1, None).await.contains(&"sujin"));
    for append in [false, true] {
        let (h, t, question, _) = asked(Asked::Post, None).await;
        let mut message = Message::user("오늘").author(sujin());
        message.question_id = Some(question.id.clone());
        if append {
            h.a().engine.append(&t, vec![message]).await.unwrap();
        } else {
            h.a()
                .engine
                .receive(
                    &t,
                    Incoming {
                        messages: vec![message],
                        ..Incoming::default()
                    },
                    &sujin(),
                )
                .await
                .unwrap();
        }
        assert_eq!(
            h.question(&t, &question.id).await.status,
            QuestionStatus::Answered
        );
    }
}

fn only_sujin() -> Arc<MayAnswerFn> {
    Arc::new(|_question, _answer, by| {
        let allowed = by.id() == "user:sujin";
        futures::future::ready(Ok(allowed)).boxed()
    })
}

#[tokio::test]
async fn d6_may_answer_replaces_the_default_on_every_path() {
    for path in [Path::P1, Path::P2] {
        assert_eq!(
            takers(Asked::Req, path, Some(only_sujin())).await,
            ["sujin"]
        );
    }
    for append in [false, true] {
        for by in [minsu(), sujin()] {
            let (h, t, question, _) = asked(Asked::Post, Some(only_sujin())).await;
            let mut message = Message::user("오늘").author(by.clone());
            message.question_id = Some(question.id.clone());
            let outcome = if append {
                h.a().engine.append(&t, vec![message]).await.map(|_| ())
            } else {
                h.a()
                    .engine
                    .receive(
                        &t,
                        Incoming {
                            messages: vec![message],
                            ..Incoming::default()
                        },
                        &by,
                    )
                    .await
                    .map(|_| ())
            };
            let answered = h.question(&t, &question.id).await.status == QuestionStatus::Answered;
            assert_eq!(answered, by == sujin(), "{by} append={append}: {outcome:?}");
        }
    }
}

#[tokio::test]
async fn d7_may_answer_is_given_the_question_the_answer_and_who() {
    let seen: Arc<Mutex<Vec<(PendingQuestion, Answer, Author)>>> = Arc::default();
    let log = seen.clone();
    let rule: Arc<MayAnswerFn> = Arc::new(move |question, answer, by| {
        log.lock()
            .unwrap()
            .push((question.clone(), answer.clone(), by.clone()));
        futures::future::ready(Ok(true)).boxed()
    });
    let (h, t, question, _) = asked(Asked::Own, Some(rule)).await;
    let _ = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()),
        &sujin(),
    )
    .await;
    let (pending, answer, by) = seen.lock().unwrap().remove(0);
    assert_eq!(pending.kind, QuestionKind::Approval);
    assert!(pending.gates_call);
    assert_eq!(pending.agent.as_str(), "a");
    assert_eq!(pending.requested_by, Some(minsu()));
    assert_eq!(pending.tool.as_deref(), Some("notion__create_page"));
    assert_eq!(pending.toolset.as_deref(), Some("notion"));
    assert_eq!(pending.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(pending.account_owner, Some(jiyoung()));
    assert_eq!(answer.kind, AnswerKind::Approve);
    assert_eq!(by, sujin());
}

#[tokio::test]
async fn d8_a_failing_may_answer_refuses() {
    let rule: Arc<MayAnswerFn> = Arc::new(|_q, _a, _by| {
        futures::future::ready(Err(stonetread_core::GateError::new("down"))).boxed()
    });
    assert_empty(&takers(Asked::Req, Path::P1, Some(rule)).await);
}

/// A push asked by minsu, offering to remember.
async fn offered(
    may_answer: Option<Arc<MayAnswerFn>>,
) -> (Harness, ExecutionScope, PendingQuestion, ScriptedProvider) {
    let (tool, _) = push();
    let model =
        ScriptedProvider::new().then_call("push", json!({"repo": "acme/site", "branch": "f"}));
    let mut setup =
        Setup::new(1).agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()));
    if let Some(rule) = may_answer {
        setup = setup.may_answer(rule);
    }
    let h = setup.memory().await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(Message::user("push").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let question = interrupts(&result).remove(0);
    (h, t, question, model.then_text("push했습니다"))
}

#[tokio::test]
async fn d9_the_permission_example_only_the_owner_may_say_always() {
    let rule: Arc<MayAnswerFn> = Arc::new(|question, answer, by| {
        let allowed = match (&question.account_owner, answer.remember) {
            (_, Some(Remember::Always)) => question.account_owner.as_ref() == Some(by),
            (None, _) => question.requested_by.as_ref() == Some(by),
            (Some(owner), _) => owner == by,
        };
        futures::future::ready(Ok(allowed)).boxed()
    });
    let (h, t, question, model) = offered(Some(rule)).await;
    let always = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Always),
        &minsu(),
    )
    .await;
    assert_eq!(always, Err(ErrorCode::AnswerNotAllowed));
    answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Thread),
        &minsu(),
    )
    .await
    .unwrap();
    // The carrying run of the allowed answer takes the reply `offered` left for it.
    wait_until("the carrier to take its reply", || async {
        model.remaining() == 0
    })
    .await;
}

#[tokio::test]
async fn d10_a_closed_question_is_checked_before_who_answers() {
    let (h, t, question, model) = asked(Asked::Req, None).await;
    model.queue(Reply::text("ok"));
    answer_by(&h, &t, Path::P1, yes(&question), &minsu())
        .await
        .unwrap();
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![yes(&question)],
                ..Incoming::default()
            },
            &sujin(),
        )
        .await
        .unwrap();
    assert_eq!(received.skipped_answers, std::slice::from_ref(&question.id));
    let again = answer_by(&h, &t, Path::P1, yes(&question), &sujin()).await;
    assert_eq!(again, Err(ErrorCode::QuestionNotPending));
    wait_until("the carrier to take its reply", || async {
        model.remaining() == 0
    })
    .await;
}

#[tokio::test]
async fn d11_who_answers_is_checked_before_remember() {
    let (h, t, question, _) = asked(Asked::Req, None).await;
    let refused = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Thread),
        &sujin(),
    )
    .await;
    assert_eq!(refused, Err(ErrorCode::AnswerNotAllowed));
}

#[tokio::test]
async fn d12_remember_not_offered() {
    let (h, t, question, _) = asked(Asked::Req, None).await;
    let refused = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Thread),
        &minsu(),
    )
    .await;
    assert_eq!(refused, Err(ErrorCode::RememberNotOffered));
    assert_eq!(
        h.question(&t, &question.id).await.status,
        QuestionStatus::Pending
    );
    assert_empty(
        &h.a()
            .engine
            .grants(&GrantQuery::new().agent("a"))
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn d13_remember_on_a_rejection_is_not_offered() {
    let (h, t, question, _) = offered(None).await;
    let refused = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::reject(question.id.clone()).remember(Remember::Thread),
        &minsu(),
    )
    .await;
    assert_eq!(refused, Err(ErrorCode::RememberNotOffered));
    // Refused: the reply `offered` left for a carrier is not taken.
    h.overdrawn_ok();
}

#[tokio::test]
async fn d14_a_run_nobody_asked_for_offers_nothing() {
    let (tool, _) = push();
    let model =
        ScriptedProvider::new().then_call("push", json!({"repo": "acme/site", "branch": "f"}));
    let anyone: Arc<MayAnswerFn> = Arc::new(|_q, _a, _by| futures::future::ready(Ok(true)).boxed());
    let h = Setup::new(1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()))
        .may_answer(anyone)
        .memory()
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
    let question = interrupts(&result).remove(0);
    assert_eq!(question.remember, None);
    let refused = answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Thread),
        &minsu(),
    )
    .await;
    assert_eq!(refused, Err(ErrorCode::RememberNotOffered));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d15_a_refused_request_stores_nothing_on_any_path() {
    let (h, t, question, _) = asked(Asked::Req, None).await;
    let before = (
        h.messages(&t).await.len(),
        h.questions(&t).await,
        h.calls(&t).await,
        h.events(&t).await.len(),
    );
    let mut message = Message::user("같이 보낸 말").author(sujin());
    message.question_id = None;
    let refused = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![yes(&question)],
                messages: vec![message],
                ..Incoming::default()
            },
            &sujin(),
        )
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    let after = (
        h.messages(&t).await.len(),
        h.questions(&t).await,
        h.calls(&t).await,
        h.events(&t).await.len(),
    );
    assert_eq!(before, after);
}

#[tokio::test]
async fn d16_skipped_answers_lists_each_closed_one() {
    let (mail, _) = send_mail();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("send_mail", json!({"to": "1", "subject": "s", "body": "b"}))
                .and_call("send_mail", json!({"to": "2", "subject": "s", "body": "b"}))
                .and_call("send_mail", json!({"to": "3", "subject": "s", "body": "b"})),
        )
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("셋").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    h.a()
        .engine
        .answer(
            &t,
            vec![
                Answer::approve(asks[0].id.clone()),
                Answer::approve(asks[1].id.clone()),
            ],
            &minsu(),
        )
        .await
        .unwrap();
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: asks
                    .iter()
                    .map(|asked| Answer::approve(asked.id.clone()))
                    .collect(),
                messages: vec![Message::user("그리고").author(minsu())],
                ..Incoming::default()
            },
            &minsu(),
        )
        .await
        .unwrap();
    assert_eq!(
        received.skipped_answers,
        [asks[0].id.clone(), asks[1].id.clone()]
    );
    assert_eq!(
        h.question(&t, &asks[2].id).await.status,
        QuestionStatus::Answered
    );
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.content == "그리고")
    );
    received.continued[0].wait().await.unwrap();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d17_remember_thread_writes_a_grant_for_this_thread_and_requester() {
    let (h, t, question, model) = offered(None).await;
    answer_by(
        &h,
        &t,
        Path::P1,
        Answer::approve(question.id.clone()).remember(Remember::Thread),
        &minsu(),
    )
    .await
    .unwrap();
    let grant = h
        .a()
        .engine
        .grants(&GrantQuery::new().agent("a"))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(grant.key, "github.push:acme/site");
    assert_eq!(grant.account, None);
    assert_eq!(grant.requested_by, Some(minsu()));
    assert_eq!(grant.thread, Some(t.clone()));
    assert_eq!(grant.granted_by, minsu());
    assert_eq!(grant.question_id, Some(question.id.clone()));
    assert_eq!(h.a().store.inputs().len(), 1, "one transaction");
    wait_until("the carrier to take its reply", || async {
        model.remaining() == 0
    })
    .await;
}

#[tokio::test]
async fn d18_remember_always_writes_a_grant_for_every_thread() {
    let notion = TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(jiyoung())
        .gate(|_tool, _args, _cx| {
            PermissionDecision::approval("만들까요?")
                .remember("notion.page")
                .upto(Remember::Always)
        });
    let model = ScriptedProvider::new()
        .then_call("notion__create_page", json!({"title": "x"}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(notion).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("만들어").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Always)],
            &jiyoung(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let grant = h
        .a()
        .engine
        .grants(&GrantQuery::new().agent("a"))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(grant.thread, None);
    assert_eq!(grant.requested_by, Some(minsu()));
    assert_eq!(grant.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d19_an_offer_to_anyone_writes_a_grant_for_anyone() {
    let tool = push().0.gate(|_args, _cx| {
        PermissionDecision::approval("push?")
            .remember("k")
            .any_requester()
    });
    let model = ScriptedProvider::new()
        .then_call("push", json!({"repo": "r", "branch": "f"}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("push").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let grant = h
        .a()
        .engine
        .grants(&GrantQuery::new().agent("a"))
        .await
        .unwrap()
        .remove(0);
    assert!(grant.any_requester);
    assert_eq!(grant.requested_by, None);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d20_approving_again_renews_the_live_grant() {
    // Two questions with one key, both open (one step called push twice): each approved "always".
    let (tool, pushes) = push();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("push", json!({"repo": "acme/site", "branch": "f"}))
                .and_call("push", json!({"repo": "acme/site", "branch": "g"})),
        )
        .then_text("둘 다 push했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("push").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Always)],
            &minsu(),
        )
        .await
        .unwrap();
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[1].id.clone()).remember(Remember::Always)],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let live = h
        .a()
        .engine
        .grants(&GrantQuery::new().agent("a"))
        .await
        .unwrap();
    assert_eq!(live.len(), 1, "one live row");
    assert_eq!(live[0].question_id, Some(asks[1].id.clone()));
    assert_eq!(pushes.get(), 2);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d21_a_blocking_answer_is_carried_on_by_the_same_persons_queued_run() {
    let (h, t, question, model) = asked(Asked::Req, None).await;
    let model = model.then_text("ok");
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(Message::user("그리고").author(minsu()))
                .requested_by(minsu())
                .client_tools([ToolSpec::builder("open_page")
                    .description("o")
                    .parameters(json!({"type": "object"}))
                    .build()]),
        )
        .await
        .unwrap();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![yes(&question)], &minsu())
        .await
        .unwrap();
    assert_eq!(carrier.run_ref().run_id, queued.run_ref().run_id);
    carrier.wait().await.unwrap();
    let record = h.run(&carrier.run_ref()).await;
    assert_eq!(
        record.request.client_tools.as_ref().unwrap()[0].name,
        "open_page",
        "kept as given"
    );
    // A carrier offers only what the asking run offered: here nothing (D1b).
    assert_empty(&record.agent_snapshot.as_ref().unwrap().client_tools);
    assert!(record.continues.is_some());
    assert_eq!(record.starts_after, None);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d22_without_one_a_new_run_inherits_the_asking_runs_request() {
    let (h, t, question, model) = asked(Asked::Req, None).await;
    let model = model.then_text("ok");
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![yes(&question)], &minsu())
        .await
        .unwrap();
    carrier.wait().await.unwrap();
    let record = h.run(&carrier.run_ref()).await;
    assert_eq!(record.requested_by, Some(minsu()));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d23_another_persons_queued_run_does_not_carry_it_on() {
    let (h, t, question, model) = asked(Asked::Req, None).await;
    let model = model.then_text("ok").then_text("sujin");
    let sujins = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(Message::user("나도").author(sujin()))
                .requested_by(sujin()),
        )
        .await
        .unwrap();
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![yes(&question)], &minsu())
        .await
        .unwrap();
    assert_ne!(carrier.run_ref().run_id, sujins.run_ref().run_id);
    carrier.wait().await.unwrap();
    sujins.wait().await.unwrap();
    assert_eq!(h.run(&carrier.run_ref()).await.requested_by, Some(minsu()));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d26_the_approved_call_runs_with_the_asking_runs_requester() {
    let notion = TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(jiyoung());
    let model = ScriptedProvider::new()
        .then_call("notion__create_page", json!({"title": "x"}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(notion.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(
                ask(&t, "a")
                    .message(Message::user("만들어").author(minsu()))
                    .requested_by(minsu()),
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &jiyoung())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "notion__create_page").await.remove(0);
    assert_eq!(call.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(call.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(notion.calls().len(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn d27_an_answer_to_a_question_closed_by_expiry_or_stop() {
    let (h, t, question, _) = asked(Asked::Req, None).await;
    h.a().engine.cancel_thread(&t).await.unwrap();
    let received = h
        .a()
        .engine
        .receive(
            &t,
            Incoming {
                answers: vec![yes(&question)],
                ..Incoming::default()
            },
            &minsu(),
        )
        .await
        .unwrap();
    assert_eq!(received.skipped_answers, std::slice::from_ref(&question.id));
    assert_eq!(
        answer_by(&h, &t, Path::P1, yes(&question), &minsu()).await,
        Err(ErrorCode::QuestionNotPending)
    );
    let mut message = Message::user("늦은 답").author(minsu());
    message.question_id = Some(question.id.clone());
    h.a()
        .engine
        .receive(
            &t,
            Incoming {
                messages: vec![message],
                ..Incoming::default()
            },
            &minsu(),
        )
        .await
        .unwrap();
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.content == "늦은 답")
    );
}

crate::both!(d28_two_screens_answer_the_same_approval, #[tokio::test(flavor = "multi_thread", worker_threads = 4)]);
async fn d28_two_screens_answer_the_same_approval(backend: Backend) {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(Reply::call(
            "send_mail",
            json!({"to": "t", "subject": "s", "body": "b"}),
        ))
        .then_text("보냈습니다");
    let Some(h) = Setup::new(2)
        .agents(Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()))
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let screen = |pod: usize, text: &'static str| {
        let engine = h.pods[pod].engine.clone();
        let t = t.clone();
        let answer = Answer::approve(asks[0].id.clone());
        async move {
            engine
                .receive(
                    &t,
                    Incoming {
                        answers: vec![answer],
                        messages: vec![Message::user(text).author(minsu())],
                        ..Incoming::default()
                    },
                    &minsu(),
                )
                .await
                .unwrap()
        }
    };
    let (on_a, on_b) = tokio::join!(screen(0, "A 화면에서"), screen(1, "B 화면에서"));
    let skipped = [&on_a, &on_b]
        .iter()
        .filter(|received| received.skipped_answers == [asks[0].id.clone()])
        .count();
    assert_eq!(skipped, 1, "one answer taken, the other skipped");
    let carrier = on_a
        .continued
        .first()
        .or(on_b.continued.first())
        .expect("the taken answer has its carrier")
        .clone();
    carrier.wait().await.unwrap();
    assert_eq!(sent.get(), 1);
    let stored: Vec<String> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|stored| stored.message.content)
        .collect();
    for text in ["A 화면에서", "B 화면에서"] {
        assert!(
            stored.iter().any(|content| content == text),
            "{text} in {stored:?}"
        );
    }
    assert_eq!(model.remaining(), 0);
}
