//! Checks approved tool calls before execution and exercises multiple calls in a single step.
//! The first run interrupts for approval. The continuation executes the approved call.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::json;
use stonetread_core::{
    Agent, AllowedBy, Answer, AppGateFn, Author, ErrorCode, ExecutionScope, Outcome,
    PendingQuestion, PermissionDecision, ResolveError, RunStatus, Tool, ToolCallStatus, ToolError,
    tools::ask_user,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{Counter, reading_cx, schema, send_mail, transfer};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

fn minsu() -> Author {
    person("minsu")
}

fn mail_call() -> Reply {
    Reply::call(
        "send_mail",
        json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
    )
}

/// r1 for minsu ends interrupted; returns its questions.
async fn interrupted(h: &Harness, t: &ExecutionScope, agent: &str) -> Vec<PendingQuestion> {
    let result = h
        .a()
        .engine
        .run(
            ask(t, agent)
                .message(Message::user("부탁해").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    interrupts(&result)
}

use stonetread_core::Message;

/// Answers with `answers` as `by` and waits for the carrying run.
async fn carried(
    h: &Harness,
    t: &ExecutionScope,
    answers: Vec<Answer>,
    by: &Author,
) -> stonetread_core::RunResult {
    h.a()
        .engine
        .answer(t, answers, by)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn result_of(model: &ScriptedProvider, index: usize, call: &stonetread_core::ToolCallId) -> String {
    results(&model.requests()[index])
        .into_iter()
        .find(|(id, _)| id == call.as_str())
        .map_or_else(|| panic!("no result for {call}"), |(_, content)| content)
}

#[tokio::test]
async fn e1_an_approved_call_runs_after_the_four_checks() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    assert_eq!(sent.get(), 1);
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(
        result_of(&model, 1, &call.tool_call_id),
        "team@example.com에게 보냈다",
        "the tool's own output (decision 12, D14)"
    );
    assert_eq!(model.remaining(), 0);
}

async fn refused_after_change(
    first: Agent,
    then: Agent,
) -> (Harness, ExecutionScope, ScriptedProvider) {
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("못 보냈습니다");
    let resolver = TestResolver::with(vec![first]);
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    resolver.set(vec![then]);
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    (h, t, model)
}

#[tokio::test]
async fn e2_a_server_tool_no_longer_attached_is_refused() {
    let (mail, sent) = send_mail();
    let (h, t, model) = Box::pin(refused_after_change(
        agent("a").tool(mail).build().unwrap(),
        agent("a").build().unwrap(),
    ))
    .await;
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_of(&model, 1, &call.tool_call_id),
        "Not run: this tool is no longer available."
    );
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e5_a_server_tools_changed_schema_is_refused() {
    let (mail, sent) = send_mail();
    let changed = Tool::builder("send_mail")
        .description("메일을 보낸다.")
        .input_schema(schema(&["to", "subject", "body", "cc"]))
        .function(|_cx, _args| async move { Ok::<_, ToolError>("sent") })
        .approval();
    let (h, t, model) = Box::pin(refused_after_change(
        agent("a").tool(mail).build().unwrap(),
        agent("a").tool(changed).build().unwrap(),
    ))
    .await;
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_of(&model, 1, &call.tool_call_id),
        "Not run: this tool changed after the call was approved."
    );
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

fn notion() -> TestToolset {
    TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(person("jiyoung"))
}

fn page_call() -> Reply {
    Reply::call("notion__create_page", json!({"title": "회의록"}))
}

crate::both!(changing_the_connection_during_the_start_write_prevents_dispatch);
async fn changing_the_connection_during_the_start_write_prevents_dispatch(backend: Backend) {
    let mut set = notion();
    let target = stonetread_core::ToolTarget::new("rooms", "east").unwrap();
    set.target = Some(target.clone());
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("not sent");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(agent("a").toolset(set.clone()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let q = interrupted(&h, &t, "a").await.remove(0);
    assert_eq!(q.target.as_ref(), Some(&target));
    let hold = h.a().store.hold_next("start_tool_calls");
    let run = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(q.id)], &person("jiyoung"))
        .await
        .unwrap();
    hold.entered().await;
    set.set_account(Some("changed"));
    hold.release();
    run.wait().await.unwrap();
    assert_empty(&set.calls());
    let row = calls_named(&h, &t, "notion__create_page").await.remove(0);
    assert_eq!(row.status, ToolCallStatus::Failed);
    assert_eq!(row.target, Some(target));
    assert_eq!(row.account.as_deref(), Some("jiyoung@acme"));
    model.assert_done();
}

/// Apply `change` before the original owner or requester answers the toolset question.
async fn toolset_after(
    toolset: &TestToolset,
    resolver_then: Option<Agent>,
    change: impl FnOnce(&TestToolset),
) -> (Harness, ExecutionScope, ScriptedProvider) {
    let model = ScriptedProvider::new()
        .then(page_call())
        .then_text("결과를 읽었습니다");
    let resolver = TestResolver::with(vec![agent("a").toolset(toolset.clone()).build().unwrap()]);
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let asks = Box::pin(interrupted(&h, &t, "a")).await;
    change(toolset);
    if let Some(agent) = resolver_then {
        resolver.set(vec![agent]);
    }
    let by = asks[0].account_owner.clone().unwrap_or_else(minsu);
    Box::pin(carried(&h, &t, vec![Answer::approve(&asks[0].id)], &by)).await;
    (h, t, model)
}

fn toolset_refusal(code: &str, message: &str) -> String {
    format!("Error ({code}): {message}")
}

const CHANGED: &str =
    "this tool changed or is gone since the call was approved, so the call was not sent";

async fn assert_page_call(
    h: &Harness,
    t: &ExecutionScope,
    model: &ScriptedProvider,
    status: ToolCallStatus,
    content: &str,
) {
    let call = calls_named(h, t, "notion__create_page").await.remove(0);
    assert_eq!(call.status, status);
    assert_eq!(result_of(model, 1, &call.tool_call_id), content);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e3_a_toolset_tool_no_longer_attached_is_toolset_tool_changed() {
    let removed = notion();
    let (h, t, model) =
        toolset_after(&removed, None, |toolset| toolset.remove_tool("create_page")).await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Denied,
        &toolset_refusal("TOOLSET_TOOL_CHANGED", CHANGED),
    )
    .await;
    assert_empty(&removed.calls());
    let gone = notion();
    let (h, t, model) = toolset_after(&gone, Some(agent("a").build().unwrap()), |_| {}).await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Denied,
        &toolset_refusal("TOOLSET_TOOL_CHANGED", CHANGED),
    )
    .await;
    assert_empty(&gone.calls());
}

#[tokio::test]
async fn e4_a_toolset_tools_changed_schema_is_toolset_tool_changed() {
    let toolset = notion();
    let (h, t, model) = toolset_after(&toolset, None, |toolset| {
        toolset.set_schema("create_page", &schema(&["title", "parent"]));
    })
    .await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Denied,
        &toolset_refusal("TOOLSET_TOOL_CHANGED", CHANGED),
    )
    .await;
    assert_empty(&toolset.calls());
}

#[tokio::test]
async fn e9_a_changed_account_is_toolset_account_changed() {
    let toolset = notion();
    let (h, t, model) = toolset_after(&toolset, None, |toolset| {
        toolset.set_account(Some("other@x"));
    })
    .await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Denied,
        &toolset_refusal(
            "TOOLSET_ACCOUNT_CHANGED",
            "the account changed since the call was approved, so the call was not sent",
        ),
    )
    .await;
    assert_empty(&toolset.calls());
}

#[tokio::test]
async fn the_same_account_label_requires_the_same_approving_owner_id() {
    let unowned = || {
        TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
            .account("jiyoung@acme")
    };
    for (before, after) in [
        (notion(), unowned().owner(person("other"))),
        (notion(), unowned()),
        (unowned(), notion()),
    ] {
        let replacement = agent("a").toolset(after.clone()).build().unwrap();
        let (h, t, model) = toolset_after(&before, Some(replacement), |_| {}).await;
        let call = calls_named(&h, &t, "notion__create_page").await.remove(0);
        assert_eq!(call.status, ToolCallStatus::Denied);
        assert!(result_of(&model, 1, &call.tool_call_id).contains("TOOLSET_ACCOUNT_CHANGED"));
        assert_empty(&before.calls());
        assert_empty(&after.calls());
        model.assert_done();
    }

    let renamed = unowned().owner(person("jiyoung").name("New display name"));
    let replacement = agent("a").toolset(renamed.clone()).build().unwrap();
    let (_, _, model) = toolset_after(&notion(), Some(replacement), |_| {}).await;
    assert_eq!(renamed.calls().len(), 1);
    model.assert_done();
}

#[tokio::test]
async fn e10_a_toolset_that_cannot_be_listed_now_is_toolset_unavailable() {
    let toolset = notion();
    let (h, t, model) = toolset_after(&toolset, None, |toolset| toolset.fail_listing(true)).await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Failed,
        &toolset_refusal(
            "TOOLSET_UNAVAILABLE",
            "the tool server could not be reached, so the call was not sent",
        ),
    )
    .await;
    assert_empty(&toolset.calls());
}

#[tokio::test]
async fn e11_the_checks_go_tool_schema_account_gate() {
    let toolset = notion().gate(|_tool, _args, cx| {
        if cx.approved_by().is_some() {
            PermissionDecision::deny("now refused")
        } else {
            PermissionDecision::approval("만들까요?")
        }
    });
    let (h, t, model) = toolset_after(&toolset, None, |toolset| {
        toolset.set_schema("create_page", &schema(&["title", "parent"]));
        toolset.set_account(Some("other@x"));
    })
    .await;
    assert_page_call(
        &h,
        &t,
        &model,
        ToolCallStatus::Denied,
        &toolset_refusal("TOOLSET_TOOL_CHANGED", CHANGED),
    )
    .await;
}

#[tokio::test]
async fn e12_the_schema_compared_is_the_asking_runs() {
    let toolset = notion();
    let (h, t, model) = toolset_after(&toolset, None, |toolset| {
        toolset.set_schema("create_page", &schema(&["title", "parent"]));
        toolset.set_schema("create_page", &schema(&["title"]));
    })
    .await;
    let call = calls_named(&h, &t, "notion__create_page").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(toolset.calls().len(), 1);
    assert_eq!(model.remaining(), 0);
}

/// An app gate that refuses once `refuse` is set, recording the `approved_by` it saw.
fn switchable_gate(
    refuse: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Option<Author>>>>,
) -> Arc<AppGateFn> {
    Arc::new(move |_call, cx| {
        seen.lock().unwrap().push(cx.approved_by().cloned());
        let decided = if refuse.load(Ordering::SeqCst) {
            Ok(PermissionDecision::deny("민수의 권한이 없어졌다"))
        } else {
            Ok(PermissionDecision::Open)
        };
        futures::future::ready(decided).boxed()
    })
}

#[tokio::test]
async fn e6_a_gate_that_now_refuses_refuses() {
    let (mail, sent) = send_mail();
    let refuse = Arc::new(AtomicBool::new(false));
    let seen = Arc::default();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("못 보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(mail).build().unwrap())
            .async_gate(switchable_gate(refuse.clone(), seen)),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    refuse.store(true, Ordering::SeqCst);
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_of(&model, 1, &call.tool_call_id),
        "Not allowed: 민수의 권한이 없어졌다. A rule refused this call; no person decided it. Do not try to do the same thing in another way."
    );
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e7_the_app_gate_sees_who_approved() {
    let (mail, sent) = send_mail();
    let refuse = Arc::new(AtomicBool::new(false));
    let seen: Arc<Mutex<Vec<Option<Author>>>> = Arc::default();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("못 보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(mail).build().unwrap())
            .async_gate(switchable_gate(refuse.clone(), seen.clone())),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    refuse.store(true, Ordering::SeqCst);
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    assert_eq!(*seen.lock().unwrap(), [None, Some(minsu())]);
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e8_a_gate_that_asks_again_raises_no_second_question() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    assert_eq!(sent.get(), 1);
    assert_eq!(h.questions(&t).await.len(), 1);
    assert_eq!(model.remaining(), 0);
}

crate::both!(approval_requires_the_same_question_and_remember_offer);
async fn approval_requires_the_same_question_and_remember_offer(backend: Backend) {
    let model = ScriptedProvider::new();
    let resolver = TestResolver::with(Vec::new());
    let Some(h) =
        Harness::agents_on(backend, 1, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let initial = PermissionDecision::approval("Deliver the message?").remember("mail");
    for legacy in [false, true] {
        h.a().store.write_legacy_questions(legacy);
        for (case, next) in [
            ("same", initial.clone()),
            (
                "message",
                PermissionDecision::approval("Deliver another message?").remember("mail"),
            ),
            (
                "key",
                PermissionDecision::approval("Deliver the message?").remember("other-mail"),
            ),
            ("scope", initial.clone().any_requester()),
            (
                "upto",
                initial.clone().upto(stonetread_core::Remember::Always),
            ),
            (
                "lifetime",
                initial
                    .clone()
                    .remember_expires_in(std::time::Duration::from_secs(30)),
            ),
            ("open", PermissionDecision::Open),
        ] {
            let (tool, seen) = reading_cx("deliver", schema(&[]));
            let original = initial.clone();
            let tool = tool.gate(move |_, cx| {
                if cx.approved_by().is_some() {
                    next.clone()
                } else {
                    original.clone()
                }
            });
            resolver.set(vec![agent("a").tool(tool).build().unwrap()]);
            model.queue(Reply::call("deliver", json!({})));
            model.queue(Reply::text("done"));
            let t = thread(&format!("approval-{case}-{legacy}"));
            let question = interrupted(&h, &t, "a").await.remove(0);
            let stored = h.question(&t, &question.id).await;
            assert_eq!(stored.body.authorization_fingerprint.is_none(), legacy);
            let result = carried(&h, &t, vec![Answer::approve(question.id)], &minsu()).await;
            assert_eq!(result.outcome, Outcome::Succeeded);
            let call = calls_named(&h, &t, "deliver").await.remove(0);
            let attempts = seen.lock().unwrap().len();
            if case == "same" {
                assert_eq!((call.status, attempts), (ToolCallStatus::Succeeded, 1));
            } else {
                assert_eq!(
                    (call.status, attempts),
                    (ToolCallStatus::Denied, 0),
                    "{case} legacy={legacy}"
                );
                assert!(call.error.unwrap().contains("approval terms changed"));
            }
        }
    }
    model.assert_done();
}

#[tokio::test]
async fn a_retry_question_keeps_the_original_authorization_terms() {
    for (legacy, grant, changed, expected) in [
        (false, false, true, ToolCallStatus::Unknown),
        (true, false, false, ToolCallStatus::Succeeded),
        (true, false, true, ToolCallStatus::Unknown),
        (true, true, false, ToolCallStatus::Unknown),
    ] {
        let update = Arc::new(AtomicBool::new(false));
        let gate = update.clone();
        let first = AtomicBool::new(true);
        let tool = Tool::builder("deliver")
            .description("Deliver a message.")
            .input_schema(schema(&[]))
            .function(move |_, _| {
                let unknown = first.swap(false, Ordering::SeqCst);
                async move {
                    if unknown {
                        Err(ToolError::unknown("no receipt"))
                    } else {
                        Ok("sent")
                    }
                }
            })
            .gate(move |_, _| {
                PermissionDecision::approval(if gate.load(Ordering::SeqCst) {
                    "Deliver another message?"
                } else {
                    "Deliver the message?"
                })
                .remember("mail")
            });
        let model = ScriptedProvider::new()
            .then_call("deliver", json!({}))
            .then_text("done");
        let h = Harness::agents(
            1,
            Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
        )
        .await;
        h.a().store.write_legacy_questions(legacy);
        if grant {
            h.a()
                .engine
                .grant(
                    stonetread_core::NewGrant::new("a", "mail")
                        .requested_by(minsu())
                        .every_thread()
                        .granted_by(minsu()),
                )
                .await
                .unwrap();
        }
        let t = thread("retry");
        let first = interrupted(&h, &t, "a").await.remove(0);
        let retry = if grant {
            first
        } else {
            let result = carried(&h, &t, vec![Answer::approve(first.id)], &minsu()).await;
            interrupts(&result).remove(0)
        };
        assert_eq!(retry.kind, stonetread_core::QuestionKind::Retry);
        update.store(changed, Ordering::SeqCst);
        let finished = carried(&h, &t, vec![Answer::approve(retry.id)], &minsu()).await;
        assert_eq!(finished.outcome, Outcome::Succeeded);
        let call = calls_named(&h, &t, "deliver").await.remove(0);
        assert_eq!(
            call.status, expected,
            "legacy={legacy} grant={grant} changed={changed}"
        );
        assert_eq!(
            call.retries,
            u8::from(expected == ToolCallStatus::Succeeded)
        );
        if expected == ToolCallStatus::Unknown {
            assert!(result_of(&model, 1, &call.tool_call_id).contains("approval terms changed"));
        }
        model.assert_done();
    }
}

fn input_tool() -> (Tool, Arc<Mutex<Vec<support::tools::Seen>>>) {
    let (tool, seen) = reading_cx("deploy", schema(&[]));
    let tool = tool
        .gate(|_args, _cx| PermissionDecision::input("어느 저장소?", json!({"type": "object"})));
    (tool, seen)
}

#[tokio::test]
async fn e13_an_input_gates_answer_reaches_the_tool() {
    let (tool, seen) = input_tool();
    let model = ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then_text("배포했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    carried(
        &h,
        &t,
        vec![Answer::reply(asks[0].id.clone(), json!({"repo": "x"}))],
        &minsu(),
    )
    .await;
    assert_eq!(seen.lock().unwrap()[0].input, Some(json!({"repo": "x"})));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_retried_call_receives_the_original_validated_input() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let tool = Tool::builder("reserve")
        .description("Reserve a room.")
        .input_schema(schema(&[]))
        .function(move |cx, _| {
            let record = record.clone();
            async move {
                let mut inputs = record.lock().unwrap();
                inputs.push(cx.input().cloned());
                if inputs.len() == 1 {
                    Err(ToolError::unknown("no receipt"))
                } else {
                    Ok("reserved")
                }
            }
        })
        .gate(|_, _| {
            PermissionDecision::input("Which room?", json!({"type":"object","required":["room"]}))
        });
    let model = ScriptedProvider::new()
        .then_call("reserve", json!({}))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("input-retry");
    let question = interrupted(&h, &t, "a").await.remove(0);
    let invalid = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(question.id.clone(), json!({}))],
            &minsu(),
        )
        .await;
    assert_eq!(invalid.err().unwrap().code(), ErrorCode::InvalidArgument);
    assert!(seen.lock().unwrap().is_empty());
    let input = json!({"room":"A"});
    let retry = carried(
        &h,
        &t,
        vec![Answer::reply(question.id, input.clone())],
        &minsu(),
    )
    .await;
    let retry = interrupts(&retry).remove(0);
    assert_eq!(
        carried(&h, &t, vec![Answer::approve(retry.id)], &minsu())
            .await
            .outcome,
        Outcome::Succeeded
    );
    assert_eq!(*seen.lock().unwrap(), [Some(input.clone()), Some(input)]);
    model.assert_done();
}

#[tokio::test]
async fn e13b_the_carrying_run_reads_the_answer_as_it_was_given() {
    let (tool, seen) = input_tool();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("deploy", json!({}))
                .and_call("ask_user", json!({"question": "형식?", "wait": true})),
        )
        .then_text("읽었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).tool(ask_user()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    let looks_like_a_refusal = json!({"approved": false, "note": "x"});
    let answers: Vec<Answer> = asks
        .iter()
        .map(|asked| {
            if asked.tool.as_deref() == Some("ask_user") {
                Answer::reply(asked.id.clone(), json!("{\"a\": 1}"))
            } else {
                Answer::reply(asked.id.clone(), looks_like_a_refusal.clone())
            }
        })
        .collect();
    carried(&h, &t, answers, &minsu()).await;
    assert_eq!(seen.lock().unwrap()[0].input, Some(looks_like_a_refusal));
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(result_of(&model, 1, &call.tool_call_id), "{\"a\": 1}");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e14_the_tool_reads_who_approved() {
    let (tool, seen) = reading_cx("push", schema(&["repo", "mode"]));
    let tool = tool.gate(|args, _cx| match args["mode"].as_str() {
        Some("ask") => PermissionDecision::approval("push?"),
        Some("grant") => PermissionDecision::approval("push?").remember("push:g"),
        _ => PermissionDecision::Open,
    });
    let model = ScriptedProvider::new()
        .then_call("push", json!({"repo": "r", "mode": "ask"}))
        .then_text("1")
        .then_call("push", json!({"repo": "r", "mode": "grant"}))
        .then_text("2")
        .then_call("push", json!({"repo": "r", "mode": "open"}))
        .then_text("3");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    carried(&h, &t, vec![Answer::approve(asks[0].id.clone())], &minsu()).await;
    h.a()
        .engine
        .grant(
            stonetread_core::NewGrant::new("a", "push:g")
                .requested_by(minsu())
                .every_thread()
                .granted_by(person("jiyoung")),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        h.a()
            .engine
            .run(ask(&t, "a").requested_by(minsu()))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
    }
    let approved: Vec<Option<Author>> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.approved_by.clone())
        .collect();
    assert_eq!(approved, [Some(minsu()), Some(person("jiyoung")), None]);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e15_a_stop_between_answer_and_run_runs_nothing() {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new().then(mail_call());
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    let start = h.a().store.hold_next("start_run");
    let answering = {
        let engine = h.a().engine.clone();
        let t = t.clone();
        let id = asks[0].id.clone();
        tokio::spawn(async move { engine.answer(&t, vec![Answer::approve(id)], &minsu()).await })
    };
    start.entered().await;
    h.a().engine.cancel_thread(&t).await.unwrap();
    start.release();
    answering.await.unwrap().unwrap();
    h.a().tick_sweep().await;
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e15b_stopping_the_asking_run_stops_its_carrier_before_the_call_runs() {
    let (mail, sent) = send_mail();
    let held_gate = support::Hold::new();
    let calls = Arc::new(Mutex::new(0usize));
    let gate: Arc<AppGateFn> = {
        let held_gate = held_gate.clone();
        Arc::new(move |_call, _cx| {
            let n = {
                let mut calls = calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            let held_gate = held_gate.clone();
            async move {
                if n == 2 {
                    held_gate.wait().await;
                }
                Ok(PermissionDecision::Open)
            }
            .boxed()
        })
    };
    let model = ScriptedProvider::new().then(mail_call());
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(mail).build().unwrap())
            .async_gate(gate),
    )
    .await;
    let t = thread("t");
    let r1 = h
        .a()
        .engine
        .run(ask(&t, "a").message(Message::user("보내 줘").author(minsu())))
        .await
        .unwrap();
    let asks = interrupts(&r1.wait().await.unwrap());
    let r2 = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    held_gate.entered().await;
    h.a().engine.cancel(&r1.run_ref()).await.unwrap();
    held_gate.release();
    let result = r2.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Cancelled);
    assert_eq!(
        calls_named(&h, &t, "send_mail").await[0].status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e15c_a_carrier_that_fails_is_not_replaced_and_its_call_never_runs() {
    let (mail, sent) = send_mail();
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(mail_call().and_call("transfer", json!({"to": "kim", "amount": 500_000})))
        .then_text("다시 물어볼게요");
    let resolver = TestResolver::with(vec![agent("a").tool(mail).tool(money).build().unwrap()]);
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    let (mail_ask, money_ask) = if asks[0].tool.as_deref() == Some("send_mail") {
        (&asks[0], &asks[1])
    } else {
        (&asks[1], &asks[0])
    };
    h.a()
        .engine
        .answer(
            &t,
            vec![Answer::reject(money_ask.id.clone()).reason("no")],
            &minsu(),
        )
        .await
        .unwrap();
    resolver.fail_once(ResolveError::new("db down"));
    let r2 = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(mail_ask.id.clone())], &minsu())
        .await
        .unwrap();
    let failed = r2.wait().await.unwrap();
    assert_eq!(failure(&failed).code(), ErrorCode::AgentSetupFailed);
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), 2, "no carrier after r2");
    h.a()
        .engine
        .run(ask(&t, "a").message(Message::user("어떻게 됐어?").author(minsu())))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    // r2 was the last carrier: the approved call it did not reach is closed (D10).
    let mail_call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert_eq!(mail_call.status, ToolCallStatus::Failed);
    assert_eq!(sent.get(), 0);
    assert_eq!(moved.get(), 0);
    assert_eq!(result_of(&model, 1, &mail_call.tool_call_id), NOT_RUN);
    let money_call = calls_named(&h, &t, "transfer").await.remove(0);
    assert_eq!(
        result_of(&model, 1, &money_call.tool_call_id),
        "A person declined this call: no. Do not try to do the same thing again unless that person asks for it again."
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(e17_two_approvals_in_one_step_are_both_approved_and_run_by_one_carrying_run);
async fn e17_two_approvals_in_one_step_are_both_approved_and_run_by_one_carrying_run(
    backend: Backend,
) {
    let (mail, sent) = send_mail();
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(mail_call().and_call("transfer", json!({"to": "kim", "amount": 500_000})))
        .then_text("둘 다 했습니다");
    let parts = Parts::new(&model).agent(agent("a").tool(mail).tool(money).build().unwrap());
    let Some(h) = Harness::agents_on(backend, 1, parts).await else {
        return;
    };
    // Isolate the waiting-call scan from the earlier sub-agent lookup and later history reads.
    let waiting_reads = || {
        let calls = h.a().store.calls();
        let prepared = calls
            .iter()
            .rposition(|c| c.method == "prepare_run")
            .unwrap();
        calls[prepared + 1..]
            .iter()
            .map(|c| c.method)
            .take_while(|m| !matches!(*m, "begin_step" | "start_tool_calls"))
            .skip_while(|m| *m != "tool_calls")
            .filter(|m| matches!(*m, "tool_calls" | "questions"))
            .collect::<Vec<_>>()
    };
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    assert_eq!(asks.len(), 2);
    assert_eq!(waiting_reads(), ["tool_calls"]);
    let r2 = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    h.a().tick_sweep().await;
    assert_eq!(h.run(&r2.run_ref()).await.status, RunStatus::Queued);
    let again = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[1].id.clone())], &minsu())
        .await
        .unwrap();
    assert_eq!(again.run_ref().run_id, r2.run_ref().run_id);
    r2.wait().await.unwrap();
    assert_eq!(waiting_reads(), ["tool_calls", "questions"]);
    assert_eq!((sent.get(), moved.get()), (1, 1));
    let request = &model.requests()[1];
    let calls = {
        let mut calls = calls_named(&h, &t, "send_mail").await;
        calls.extend(calls_named(&h, &t, "transfer").await);
        calls.sort_by_key(|call| call.ordinal);
        calls
    };
    let order: Vec<String> = results(request).into_iter().map(|(id, _)| id).collect();
    assert_eq!(
        order,
        calls
            .iter()
            .map(|call| call.tool_call_id.to_string())
            .collect::<Vec<_>>()
    );
    assert!(
        calls
            .iter()
            .all(|call| call.allowed_by == Some(AllowedBy::Approval))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e17b_one_approved_and_one_rejected_in_one_step() {
    let (mail, sent) = send_mail();
    let (money, moved) = transfer();
    let model = ScriptedProvider::new()
        .then(mail_call().and_call("transfer", json!({"to": "kim", "amount": 500_000})))
        .then_text("메일만 보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(mail).tool(money).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    let answers = asks
        .iter()
        .map(|asked| {
            if asked.tool.as_deref() == Some("send_mail") {
                Answer::approve(asked.id.clone())
            } else {
                Answer::reject(asked.id.clone()).reason("too much")
            }
        })
        .collect();
    carried(&h, &t, answers, &minsu()).await;
    assert_eq!((sent.get(), moved.get()), (1, 0));
    let money_call = calls_named(&h, &t, "transfer").await.remove(0);
    assert_eq!(money_call.status, ToolCallStatus::Rejected);
    assert_eq!(
        result_of(&model, 1, &money_call.tool_call_id),
        "A person declined this call: too much. Do not try to do the same thing again unless that person asks for it again."
    );
    assert_eq!(results(&model.requests()[1]).len(), 2);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e18_an_open_call_and_an_asking_call_in_one_step() {
    let (search, searched): (Tool, Counter) = support::tools::counting("search");
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(Reply::call("search", json!({})).and_call(
            "send_mail",
            json!({"to": "team@example.com", "subject": "s", "body": "b"}),
        ))
        .then_text("보냈습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(search).tool(mail).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    assert_eq!(asks.len(), 1);
    let r1 = h.runs(&t).await.remove(0).run_id;
    let search_call = calls_named(&h, &t, "search").await.remove(0);
    assert_eq!(search_call.allowed_by, Some(AllowedBy::Gate));
    let result_run = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| Some(stored.seq) == search_call.result_seq)
        .unwrap()
        .run_id;
    assert_eq!(result_run, Some(r1.clone()));
    let r2 = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    r2.wait().await.unwrap();
    assert_eq!((searched.get(), sent.get()), (1, 1));
    let mail_call = calls_named(&h, &t, "send_mail").await.remove(0);
    let mail_result_run = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| Some(stored.seq) == mail_call.result_seq)
        .unwrap()
        .run_id;
    assert_eq!(mail_result_run, Some(r2.run_ref().run_id));
    let order: Vec<String> = results(&model.requests()[1])
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        order,
        [
            search_call.tool_call_id.to_string(),
            mail_call.tool_call_id.to_string()
        ]
    );
    assert_eq!(model.remaining(), 0);
}

// ---- a carrier that fails leaves nothing in limbo ----

const NOT_RUN: &str = "Not run: this call was approved, but the run that was to carry it out failed before it started (AGENT_SETUP_FAILED). Ask again if it is still wanted.";

/// What the log's `TOOL_RESULT` events say about `call`.
async fn told_in_log(
    h: &Harness,
    t: &ExecutionScope,
    call: &stonetread_core::ToolCallId,
) -> Vec<String> {
    payloads(&h.events(t).await, "TOOL_RESULT")
        .into_iter()
        .filter(|payload| payload["call"] == call.as_str())
        .map(|payload| payload["content"].as_str().unwrap().to_owned())
        .collect()
}

crate::both!(a_failed_carrier_closes_the_approved_call_it_did_not_reach);
/// The finding's `d10_approved_call_after_a_failed_setup`: an approval is answered and
/// the carrier's resolver fails.
async fn a_failed_carrier_closes_the_approved_call_it_did_not_reach(backend: Backend) {
    let (mail, sent) = send_mail();
    let model = ScriptedProvider::new()
        .then(mail_call())
        .then_text("다시 물어볼게요");
    let resolver = TestResolver::with(vec![agent("a").tool(mail).build().unwrap()]);
    let Some(h) =
        Harness::agents_on(backend, 1, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    resolver.fail_once(ResolveError::new("db down"));
    // The first read of the approved call fails while finishing the failed
    // continuation. Retry that read, never the resolver or the tool.
    h.a().store.fault_next("tool_calls", Fault::Before);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    assert_eq!(
        failure(&carrier.wait().await.unwrap()).code(),
        ErrorCode::AgentSetupFailed
    );
    let call = calls_named(&h, &t, "send_mail").await.remove(0);
    assert!(
        h.a()
            .store
            .calls_of("tool_calls")
            .iter()
            .any(|read| !read.ok)
    );
    assert_eq!(
        (call.status, call.error.as_deref()),
        (ToolCallStatus::Failed, Some("AGENT_SETUP_FAILED"))
    );
    assert_eq!(
        told_in_log(&h, &t, &call.tool_call_id).await,
        [NOT_RUN],
        "the card closes"
    );
    assert_eq!(
        h.question(&t, &asks[0].id).await.status,
        stonetread_core::QuestionStatus::Answered
    );
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), 2, "no other carrier");
    // The agent's next run neither runs nor asks about it; its model reads why.
    h.a()
        .engine
        .run(ask(&t, "a").message(Message::user("어떻게 됐어?").author(minsu())))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(sent.get(), 0);
    assert_eq!(h.questions(&t).await.len(), 1);
    assert_eq!(result_of(&model, 1, &call.tool_call_id), NOT_RUN);
    assert_eq!(model.remaining(), 0);
}

/// The same with an answered waiting `ask_user`, and with an approved retry of a call whose
/// result is unknown.
#[tokio::test]
async fn a_failed_carrier_writes_an_answered_ask_user_and_an_approved_retry() {
    // An answered waiting `ask_user`: its answer is its result, and nothing runs.
    let model =
        ScriptedProvider::new().then_call("ask_user", json!({"question": "언제?", "wait": true}));
    let resolver = TestResolver::with(vec![agent("a").tool(ask_user()).build().unwrap()]);
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    resolver.fail_once(ResolveError::new("db down"));
    let carrier = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(asks[0].id.clone(), json!("내일"))],
            &minsu(),
        )
        .await
        .unwrap();
    assert_eq!(
        failure(&carrier.wait().await.unwrap()).code(),
        ErrorCode::AgentSetupFailed
    );
    let call = calls_named(&h, &t, "ask_user").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(told_in_log(&h, &t, &call.tool_call_id).await, ["내일"]);
    assert_eq!(model.remaining(), 0);

    // An approved retry: the call ran once, its result is unknown after a takeover, and the
    // retry a person approved never starts.
    let hold = Hold::new();
    let (tool, count) = support::tools::held("t", &hold);
    let model = ScriptedProvider::new().script("a", [Reply::call("t", json!({}))]);
    let resolver = TestResolver::with(vec![agent_own("a").tool(tool.approval()).build().unwrap()]);
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let asks = interrupted(&h, &t, "a").await;
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(std::time::Duration::from_secs(17));
    h.b().tick_sweep().await;
    let retry =
        stonetread_core::QuestionId::retry_of(&calls_named(&h, &t, "t").await[0].tool_call_id);
    wait_until("the retry question", || async {
        h.questions(&t).await.iter().any(|q| q.question_id == retry)
    })
    .await;
    resolver.fail_once(ResolveError::new("db down"));
    let carrier = h
        .b()
        .engine
        .answer(&t, vec![Answer::approve(retry)], &minsu())
        .await
        .unwrap();
    assert_eq!(
        failure(&carrier.wait().await.unwrap()).code(),
        ErrorCode::AgentSetupFailed
    );
    let call = calls_named(&h, &t, "t").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(count.get(), 1, "not run again");
    assert_eq!(
        told_in_log(&h, &t, &call.tool_call_id)
            .await
            .last()
            .map(String::as_str),
        Some(
            "The result of this call is unknown: an earlier attempt was started, but no result came back. It was not run again because the run that was to do it failed before it started (AGENT_SETUP_FAILED)."
        )
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(local_target_cannot_be_changed_added_or_dropped_after_approval);
async fn local_target_cannot_be_changed_added_or_dropped_after_approval(backend: Backend) {
    let model = ScriptedProvider::new();
    let resolver = TestResolver::with(Vec::new());
    let Some(h) =
        Harness::agents_on(backend, 1, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    for (index, (first, next)) in [(Some("a"), Some("b")), (Some("a"), None), (None, Some("b"))]
        .into_iter()
        .enumerate()
    {
        let service = |target: Option<&str>| {
            let (mail, sent) = send_mail();
            let tool = match target {
                Some(id) => mail.with_target(stonetread_core::ToolTarget::new("mail", id).unwrap()),
                None => mail,
            };
            (agent("a").tool(tool).build().unwrap(), sent)
        };
        let (before, original) = service(first);
        let (after, replacement) = service(next);
        let t = thread(&format!("scope-{index}"));
        resolver.set(vec![before]);
        model.queue(mail_call());
        model.queue(Reply::text("다시 확인해 주세요."));
        let asks = interrupted(&h, &t, "a").await;
        let expected = first.map(|id| format!("local:v1:mail:{id}"));
        assert_eq!(
            asks[0]
                .target
                .as_ref()
                .map(stonetread_core::ToolTarget::as_str),
            expected.as_deref()
        );
        assert!(asks[0].account.is_none());
        assert_eq!(asks[0].account_owner, None);
        resolver.set(vec![after]);
        carried(&h, &t, vec![Answer::approve(&asks[0].id)], &minsu()).await;
        let call = calls_named(&h, &t, "send_mail").await.remove(0);
        assert_eq!(
            call.target
                .as_ref()
                .map(stonetread_core::ToolTarget::as_str),
            expected.as_deref()
        );
        assert!(call.account.is_none());
        assert_eq!(call.status, ToolCallStatus::Denied);
        assert_eq!((original.get(), replacement.get()), (0, 0));
        let requests = model.requests();
        let continuation = requests.last().unwrap();
        assert_empty(&results(continuation));
        let history = serde_json::to_string(continuation.messages()).unwrap();
        assert!(!history.contains("team@example.com"));
    }
    for request in model.requests() {
        assert!(
            !serde_json::to_string(&request.request)
                .unwrap()
                .contains("local:v1:")
        );
    }
    model.assert_done();
}
