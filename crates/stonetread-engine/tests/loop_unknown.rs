//! Checks calls with unknown results and the approval question that can authorize a retry.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, Author, ErrorCode, ExecutionScope, NewGrant, Outcome, PermissionDecision,
    QuestionId, QuestionKind, QuestionStatus, RunStatus, Tool, ToolCallRecord, ToolCallStatus,
    ToolsetCallError, ToolsetOutput,
};
use stonetread_engine::RunHandle;
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{Counter, held, stubborn};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);
const UNKNOWN: &str = "The result of this call is unknown: it was started, but no result came back. It may or may not have taken effect.";
const AFTER_RETRY: &str = "The result of this call is unknown: it was started twice and no result came back either time. It may or may not have taken effect.";
const NOT_RUN_AGAIN: &str = "The result of this call is unknown: it was started, but no result came back. A person chose not to run it again, so it was not run again.";

fn minsu() -> Author {
    person("minsu")
}

/// How the held tool `t` comes to run.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Allowed {
    Gate,
    Approval,
    Grant,
}

/// The held tool `t`, gated per `allowed`.
fn tool_t(hold: &support::Hold, allowed: Allowed, idempotent: bool) -> (Tool, Counter) {
    let (tool, count) = held("t", hold);
    let tool = match allowed {
        Allowed::Gate => tool,
        Allowed::Approval => tool.approval(),
        Allowed::Grant => {
            tool.gate(|_args, _cx| PermissionDecision::approval("t?").remember("t:key"))
        }
    };
    (if idempotent { tool.idempotent() } else { tool }, count)
}

struct Killed {
    h: Harness,
    t: ExecutionScope,
    model: ScriptedProvider,
    run: RunHandle,
    count: Counter,
    hold: support::Hold,
}

/// `t` runs (after its approval when asked) on engine a, which is killed; b takes the run over.
/// `after` is the script once b asks the model again.
async fn killed_while_running(
    allowed: Allowed,
    idempotent: bool,
    engines: usize,
    after: Vec<Reply>,
) -> Killed {
    killed_while_running_on(Backend::Memory, allowed, idempotent, engines, after)
        .await
        .unwrap()
}

async fn killed_while_running_on(
    backend: Backend,
    allowed: Allowed,
    idempotent: bool,
    engines: usize,
    after: Vec<Reply>,
) -> Option<Killed> {
    let hold = support::Hold::new();
    let (tool, count) = tool_t(&hold, allowed, idempotent);
    let mut script = vec![Reply::call("t", json!({}))];
    script.extend(after);
    let model = ScriptedProvider::new().script("a", script);
    let h = Harness::agents_on(
        backend,
        engines,
        Parts::new(&model).agent(agent_own("a").tool(tool).build().unwrap()),
    )
    .await?;
    let t = thread("t");
    if allowed == Allowed::Grant {
        h.a()
            .engine
            .grant(
                NewGrant::new("a", "t:key")
                    .requested_by(minsu())
                    .every_thread()
                    .granted_by(minsu()),
            )
            .await
            .unwrap();
    }
    let mut run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("해 줘").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    if allowed == Allowed::Approval {
        let asks = interrupts(&run.wait().await.unwrap());
        run = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
            .await
            .unwrap();
    }
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    Some(Killed {
        h,
        t,
        model,
        run,
        count,
        hold,
    })
}

async fn call_t(h: &Harness, t: &ExecutionScope) -> ToolCallRecord {
    calls_named(h, t, "t").await.remove(0)
}

fn result_of(model: &ScriptedProvider, index: usize, call: &ToolCallRecord) -> String {
    results(&model.requests_for("a")[index])
        .into_iter()
        .find(|(id, _)| id == call.tool_call_id.as_str())
        .map_or_else(
            || panic!("no result for {}", call.tool_call_id),
            |(_, content)| content,
        )
}

crate::both!(e20_a_call_running_at_a_takeover_becomes_unknown);
async fn e20_a_call_running_at_a_takeover_becomes_unknown(backend: Backend) {
    let Some(k) =
        killed_while_running_on(backend, Allowed::Gate, false, 2, vec![Reply::text("다시")]).await
    else {
        return;
    };
    k.run.wait().await.unwrap();
    let call = call_t(&k.h, &k.t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(k.count.get(), 1);
    assert_eq!(k.model.remaining(), 0);
}

#[tokio::test]
async fn e21_an_idempotent_call_is_run_again_once_whoever_allowed_it() {
    for allowed in [Allowed::Gate, Allowed::Approval, Allowed::Grant] {
        let k = killed_while_running(allowed, true, 2, vec![Reply::text("다시 했습니다")]).await;
        let result = k.run.wait().await.unwrap();
        assert_eq!(result.outcome, Outcome::Succeeded);
        let call = call_t(&k.h, &k.t).await;
        assert_eq!((call.retries, call.status), (1, ToolCallStatus::Succeeded));
        assert_eq!(k.count.get(), 2);
        // Run again by the taker, it reads who let it through as the first run did, and its
        // result says so (the review of 2026-11-17, item 1).
        let approver = (allowed != Allowed::Gate).then(|| minsu().id().to_owned());
        assert_eq!(
            k.count.approvers(),
            [approver.clone(), approver.clone()],
            "what the tool read as cx.approved_by()"
        );
        let result =
            k.h.messages(&k.t)
                .await
                .into_iter()
                .find(|stored| stored.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
                .unwrap()
                .message;
        assert_eq!(
            result.approved_by.as_ref().map(|by| by.id().to_owned()),
            approver,
            "{allowed:?}"
        );
        assert!(
            k.h.questions(&k.t)
                .await
                .iter()
                .all(|question| question.kind != QuestionKind::Retry)
        );
        assert_eq!(k.model.remaining(), 0);
    }
}

crate::both!(a_retry_stops_if_the_grant_changes_approver_during_recheck);
async fn a_retry_stops_if_the_grant_changes_approver_during_recheck(backend: Backend) {
    let hold = Hold::new();
    let (tool, calls) = tool_t(&hold, Allowed::Grant, true);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("done");
    let parts = Parts::new(&model).agent(agent("a").tool(tool).build().unwrap());
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let grant = NewGrant::new("a", "t:key")
        .requested_by(minsu())
        .every_thread();
    let original = h
        .a()
        .engine
        .grant(grant.clone().granted_by(minsu()))
        .await
        .unwrap();
    let scope = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&scope, "a").requested_by(minsu()))
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();

    // Pause after the gate checked the original approver, before the live lookup.
    let checking = h.b().store.hold_next("find_grant");
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    checking.entered().await;
    let renewed = h
        .b()
        .engine
        .grant(grant.granted_by(person("jiyoung")))
        .await
        .unwrap();
    assert_eq!(renewed.id, original.id);
    assert_ne!(renewed.granted_by, original.granted_by);
    checking.release();

    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = call_t(&h, &scope).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(calls.get(), 1);
}

crate::both!(a_standalone_retry_restores_the_private_approver_before_rechecking);
async fn a_standalone_retry_restores_the_private_approver_before_rechecking(backend: Backend) {
    use std::sync::{Arc, Mutex};
    use stonetread_core::{Remember, RunId};

    // The first tool asks. Its approval also covers a second tool in this journal.
    let (first, _) = support::tools::counting("first");
    let first = first.gate(|_, _| PermissionDecision::approval("allow?").remember("shared"));
    let hold = Hold::new();
    let (second, calls) = held("second", &hold);
    let gates = Arc::new(Mutex::new(Vec::new()));
    let seen = gates.clone();
    let second = second.idempotent().gate(move |_, cx| {
        seen.lock().unwrap().push(cx.approved_by().cloned());
        PermissionDecision::approval("allow?").remember("shared")
    });
    let model = ScriptedProvider::new()
        .then_call("first", json!({}))
        .then_call("second", json!({}))
        .then_text("done");
    let parts = Parts::new(&model).agent(agent("a").tool(first).tool(second).build().unwrap());
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let scope = ExecutionScope::standalone(&RunId::from("task"));
    let root = h
        .a()
        .engine
        .run(
            ask(&scope, "a")
                .message(said("minsu", "run both"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupts(&root.wait().await.unwrap());
    let continuation = h
        .a()
        .engine
        .answer_run(
            &root.run_ref(),
            vec![Answer::approve(asks[0].id.clone()).remember(Remember::Thread)],
            &minsu(),
        )
        .await
        .unwrap();

    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(
        continuation.wait().await.unwrap().outcome,
        Outcome::Succeeded
    );
    assert_eq!(*gates.lock().unwrap(), [None, Some(minsu())]);
    let by = Some(minsu().id().to_owned());
    assert_eq!(calls.approvers(), [by.clone(), by]);
    assert_eq!(h.b().store.count("grants"), 0);
    let call = calls_named(&h, &scope, "second").await.remove(0);
    assert_eq!((call.allowed_by, call.retries), (Some(AllowedBy::Grant), 1));
    let result = h
        .messages(&scope)
        .await
        .into_iter()
        .find(|m| m.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
        .unwrap()
        .message;
    assert_eq!(result.approved_by, Some(minsu()));
}

#[tokio::test]
async fn e22_an_idempotent_call_unknown_again_is_final() {
    let hold = support::Hold::new();
    let (tool, count) = tool_t(&hold, Allowed::Gate, true);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("모릅니다");
    let h = Harness::agents(
        3,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    // b runs it again and is killed during the retry; c takes over.
    support::wait_until("the retry to start", || {
        let count = count.clone();
        async move { count.get() == 2 }
    })
    .await;
    h.b().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.pods[2].tick_sweep().await;
    run.wait().await.unwrap();
    let call = call_t(&h, &t).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 1));
    assert_eq!(count.get(), 2, "no third run");
    assert!(
        results(&model.requests()[1])
            .iter()
            .any(|(_, c)| c == AFTER_RETRY)
    );
    assert_empty(
        &h.questions(&t)
            .await
            .into_iter()
            .filter(|q| q.kind == QuestionKind::Retry)
            .collect::<Vec<_>>(),
    );
    assert_eq!(model.remaining(), 0);
}

async fn retry_asked(allowed: Allowed) -> Killed {
    retry_asked_on(Backend::Memory, allowed).await.unwrap()
}

async fn retry_asked_on(backend: Backend, allowed: Allowed) -> Option<Killed> {
    let k = killed_while_running_on(backend, allowed, false, 2, Vec::new()).await?;
    let result = k.run.wait().await.unwrap();
    let asks = interrupts(&result);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].kind, QuestionKind::Retry);
    Some(k)
}

crate::both!(e23_a_call_a_person_approved_asks_whether_to_run_again);
async fn e23_a_call_a_person_approved_asks_whether_to_run_again(backend: Backend) {
    let Some(k) = retry_asked_on(backend, Allowed::Approval).await else {
        return;
    };
    let call = call_t(&k.h, &k.t).await;
    let question =
        k.h.question(&k.t, &QuestionId::retry_of(&call.tool_call_id))
            .await;
    assert!(question.blocking && question.gates_call);
    assert_eq!(call.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(
        k.h.run(&k.run.run_ref()).await.status,
        RunStatus::Interrupted
    );
    assert_eq!(k.model.remaining(), 0);
}

#[tokio::test]
async fn e24_a_call_a_grant_allowed_asks_whether_to_run_again() {
    let k = retry_asked(Allowed::Grant).await;
    let call = call_t(&k.h, &k.t).await;
    assert_eq!(call.allowed_by, Some(AllowedBy::Grant));
    let question =
        k.h.question(&k.t, &QuestionId::retry_of(&call.tool_call_id))
            .await;
    assert_eq!(
        question.status,
        QuestionStatus::Pending,
        "the grant does not answer it"
    );
    assert_eq!(k.model.remaining(), 0);
}

#[tokio::test]
async fn e29_one_retry_question_per_call_and_no_grant_answers_it() {
    let k = retry_asked(Allowed::Grant).await;
    k.h.b().tick_sweep().await;
    let retries: Vec<_> =
        k.h.questions(&k.t)
            .await
            .into_iter()
            .filter(|question| question.kind == QuestionKind::Retry)
            .collect();
    assert_eq!(retries.len(), 1);
    assert_eq!(retries[0].status, QuestionStatus::Pending);
    assert_eq!(k.model.remaining(), 0);
}

#[tokio::test]
async fn e25_a_call_a_gate_opened_is_told_unknown_without_asking() {
    let k = killed_while_running(Allowed::Gate, false, 2, vec![Reply::text("모릅니다")]).await;
    let result = k.run.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    let call = call_t(&k.h, &k.t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(result_of(&k.model, 1, &call), UNKNOWN);
    assert_empty(&k.h.questions(&k.t).await);
    assert_eq!(k.model.remaining(), 0);
}

crate::both!(e26_an_approved_retry_runs_once_more_after_the_re_check);
async fn e26_an_approved_retry_runs_once_more_after_the_re_check(backend: Backend) {
    let Some(k) = killed_while_running_on(
        backend,
        Allowed::Approval,
        false,
        2,
        vec![Reply::text("다시 했습니다")],
    )
    .await
    else {
        return;
    };
    let asks = interrupts(&k.run.wait().await.unwrap());
    let call = call_t(&k.h, &k.t).await;
    let carrier =
        k.h.b()
            .engine
            .answer(&k.t, vec![Answer::approve(asks[0].id.clone())], &minsu())
            .await
            .unwrap();
    k.hold.release();
    carrier.wait().await.unwrap();
    let call_after = call_t(&k.h, &k.t).await;
    assert_eq!(call_after.retries, 1);
    assert_eq!(call_after.status, ToolCallStatus::Succeeded);
    assert_eq!(k.count.get(), 2);
    assert_eq!(result_of(&k.model, 1, &call), "done");
    // Who let it through is on the stored message: the person who answered the retry (D14).
    let result =
        k.h.messages(&k.t)
            .await
            .into_iter()
            .find(|stored| stored.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
            .unwrap();
    assert_eq!(result.message.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(
        result.message.approved_by.as_ref().map(Author::id),
        Some(minsu().id())
    );
    assert_eq!(k.model.remaining(), 0);
}

#[tokio::test]
async fn e27_a_declined_retry_leaves_it_unknown_and_says_so() {
    let k = killed_while_running(
        Allowed::Approval,
        false,
        2,
        vec![Reply::text("그만두겠습니다")],
    )
    .await;
    let asks = interrupts(&k.run.wait().await.unwrap());
    k.h.b()
        .engine
        .answer(&k.t, vec![Answer::reject(asks[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = call_t(&k.h, &k.t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(result_of(&k.model, 1, &call), NOT_RUN_AGAIN);
    assert_eq!(k.count.get(), 1);
    assert_eq!(k.model.remaining(), 0);
}

/// D33: a retry question declined with a reason: the model reads the reason, as for a refused
/// approval.
#[tokio::test]
async fn d33_a_retry_declined_with_a_reason_says_the_reason() {
    let k = killed_while_running(
        Allowed::Approval,
        false,
        2,
        vec![Reply::text("보냈다고 전하겠습니다")],
    )
    .await;
    let asks = interrupts(&k.run.wait().await.unwrap());
    k.h.b()
        .engine
        .answer(
            &k.t,
            vec![Answer::reject(asks[0].id.clone()).reason("I checked: it went out")],
            &minsu(),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = call_t(&k.h, &k.t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(
        result_of(&k.model, 1, &call),
        "The result of this call is unknown: it was started, but no result came back. A person chose not to run it again: I checked: it went out."
    );
    assert_eq!(k.count.get(), 1);
    assert_eq!(k.model.remaining(), 0);
}

/// A toolset call opened by its gate whose call ends with `outcome`.
async fn toolset_call_ends(
    outcome: Result<ToolsetOutput, ToolsetCallError>,
) -> (Harness, ExecutionScope, ScriptedProvider, TestToolset) {
    let docs = TestToolset::new("docs", vec![toolset_tool("search", &["q"])])
        .gate(|_tool, _args, _cx| PermissionDecision::Open);
    docs.result("search", outcome);
    let model = ScriptedProvider::new()
        .then_call("docs__search", json!({"q": "x"}))
        .then_text("읽었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(docs.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (h, t, model, docs)
}

#[tokio::test]
async fn e32_a_toolset_call_without_an_answer_in_time_is_unknown() {
    let (h, t, model, _) =
        toolset_call_ends(Err(ToolsetCallError::Unknown("timed out".into()))).await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(
        results(&model.requests()[1])
            .iter()
            .any(|(_, c)| c == UNKNOWN)
    );
    assert_eq!(model.remaining(), 0);
}

/// A toolset call whose result comes back unknown in the run; `refuse` makes the gate refuse
/// from the second call on.
async fn unknown_in_run(refuse: bool) -> (Harness, ExecutionScope, ScriptedProvider, TestToolset) {
    let gated = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let docs = TestToolset::new(
        "docs",
        vec![toolset_tool("search", &["q"]).idempotent(true)],
    )
    .gate(move |_tool, _args, _cx| {
        let n = gated.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if refuse && n > 0 {
            PermissionDecision::deny("no longer")
        } else {
            PermissionDecision::Open
        }
    });
    docs.result_once("search", Err(ToolsetCallError::Unknown("502".into())));
    let model = ScriptedProvider::new()
        .then_call("docs__search", json!({"q": "x"}))
        .then_text("읽었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(docs.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (h, t, model, docs)
}

#[tokio::test]
async fn an_idempotent_toolset_call_unknown_in_the_run_is_sent_once_more() {
    let (h, t, model, docs) = unknown_in_run(false).await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(
        docs.calls().len(),
        2,
        "sent once more after the re-check passed"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_idempotent_toolset_retry_in_the_run_is_refused_when_the_gate_refuses_now() {
    let (h, t, model, docs) = unknown_in_run(true).await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(docs.calls().len(), 1, "not sent again");
    let told = results(&model.requests()[1])
        .into_iter()
        .find(|(id, _)| id == call.tool_call_id.as_str())
        .unwrap()
        .1;
    assert_eq!(
        told,
        "The result of this call is unknown: an earlier attempt was sent, but no result came back. It was not sent again because a rule refuses it now: no longer."
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e33_a_toolset_call_not_sent_is_toolset_unavailable() {
    let (h, t, model, docs) =
        toolset_call_ends(Err(ToolsetCallError::NotSent("down".into()))).await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Failed, 0));
    assert!(
        results(&model.requests()[1])
            .iter()
            .any(|(_, c)| c == "Error (TOOLSET_UNAVAILABLE): down")
    );
    assert_eq!(docs.calls().len(), 1);
    assert_eq!(model.remaining(), 0);
}

/// An owned toolset call that ran after its approval, cut off by a takeover: its retry question.
async fn owned_retry() -> (
    Harness,
    ExecutionScope,
    ScriptedProvider,
    stonetread_core::PendingQuestion,
) {
    let hold = support::Hold::new();
    let notion = TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(person("jiyoung"));
    notion.hold("create_page", &hold);
    let model =
        ScriptedProvider::new().then_call("notion__create_page", json!({"title": "회의록"}));
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent("a").toolset(notion).build().unwrap()),
    )
    .await;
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
    let carrier = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(asks[0].id.clone())],
            &person("jiyoung"),
        )
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let retry = interrupts(&carrier.wait().await.unwrap()).remove(0);
    (h, t, model, retry)
}

#[tokio::test]
async fn e30_the_retry_question_shows_what_it_would_run_and_offers_nothing() {
    let (_h, _t, model, retry) = owned_retry().await;
    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_eq!(retry.tool.as_deref(), Some("notion__create_page"));
    assert_eq!(retry.arguments.as_deref(), Some(r#"{"title":"회의록"}"#));
    assert_eq!(retry.toolset.as_deref(), Some("notion"));
    assert_eq!(retry.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(retry.account_owner, Some(person("jiyoung")));
    assert_eq!(retry.requested_by, Some(minsu()));
    assert_eq!(retry.remember, None);
    assert_eq!(
        retry.message,
        "The result of notion__create_page is unknown: it was started, but no result came back, so it may or may not have taken effect. Run it again?"
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e31_the_retry_question_is_answered_by_whoever_may_approve() {
    let (h, t, model, retry) = owned_retry().await;
    let by_minsu = h
        .b()
        .engine
        .answer(&t, vec![Answer::reject(retry.id.clone())], &minsu())
        .await;
    assert_eq!(by_minsu.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    let model = model.then_text("그만두겠습니다");
    h.b()
        .engine
        .answer(
            &t,
            vec![Answer::reject(retry.id.clone())],
            &person("jiyoung"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e37_stopping_the_run_that_asks_to_run_again_cancels_the_earlier_runs_call() {
    let hold = support::Hold::new();
    let (tool, count) = held("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("이제 묻지 않습니다");
    let h = Setup::new(2)
        .settings(|settings| settings.max_attempts = 1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()))
        .memory()
        .await;
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let run = |pod: usize, text: &str| {
        h.pods[pod].engine.run(
            ask(&t, "a")
                .message(stonetread_core::Message::user(text).author(minsu()))
                .requested_by(minsu()),
        )
    };
    let asks = interrupts(&run(0, "해 줘").await.unwrap().wait().await.unwrap());
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    // Not a stop: the owner dies, and the taker fails the run with TOO_MANY_ATTEMPTS.
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let failed = carrier.wait().await.unwrap();
    assert_eq!(failure(&failed).code(), ErrorCode::TooManyAttempts);
    let call = call_t(&h, &t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(call.result_seq.is_none());
    hold.release();
    // A new run finds it and asks whether to run it again.
    let asking = run(1, "어떻게 됐어?").await.unwrap();
    let retry = interrupts(&asking.wait().await.unwrap()).remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    h.b().engine.cancel(&asking.run_ref()).await.unwrap();
    assert_eq!(
        h.question(&t, &retry.id).await.status,
        QuestionStatus::Cancelled
    );
    assert_eq!(call_t(&h, &t).await.status, ToolCallStatus::Cancelled);
    run(1, "다시").await.unwrap().wait().await.unwrap();
    let last = model.requests().pop().unwrap();
    assert!(results(&last).contains(&(
        call.tool_call_id.to_string(),
        "No result: this call started, and it is not known whether it finished.".to_owned()
    )));
    assert_eq!(
        h.questions(&t).await.len(),
        2,
        "the next run asks nothing about it"
    );
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e35_a_later_run_that_finds_an_unknown_call_applies_the_same_rules() {
    let hold = support::Hold::new();
    let (tool, count) = tool_t(&hold, Allowed::Gate, false);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("모릅니다");
    let h = Setup::new(2)
        .settings(|settings| settings.max_attempts = 1)
        .agents(Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()))
        .memory()
        .await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let failed = first.wait().await.unwrap();
    assert_eq!(failure(&failed).code(), ErrorCode::TooManyAttempts);
    assert_eq!(call_t(&h, &t).await.status, ToolCallStatus::Unknown);
    h.b()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = call_t(&h, &t).await;
    assert!(call.result_seq.is_some(), "the rules were applied once");
    assert!(
        results(&model.requests()[1])
            .iter()
            .any(|(_, c)| c == UNKNOWN)
    );
    assert_eq!(count.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn e36_a_stop_with_a_stubborn_tool_leaves_it_unknown_and_final() {
    let hold = support::Hold::new();
    let (tool, count) = stubborn("t", &hold);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("모릅니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent("a")
                    .tool(tool.approval().idempotent())
                    .build()
                    .unwrap(),
            )
            .grace(Duration::from_millis(20)),
    )
    .await;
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
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    // The stopped run's finish wrote the call's result itself.
    let call = call_t(&h, &t).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(call.result_seq.is_some());
    h.a()
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    hold.release();
    assert_eq!(count.get(), 1, "not run again, though it is idempotent");
    assert_eq!(h.questions(&t).await.len(), 1, "nothing asked about it");
    assert!(
        results(&model.requests()[1])
            .contains(&(call.tool_call_id.to_string(), UNKNOWN.to_owned()))
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e34_retries_rises_once_whichever_engine_finds_it() {
    let hold = support::Hold::new();
    let (tool, count) = tool_t(&hold, Allowed::Gate, true);
    let model = ScriptedProvider::new()
        .then_call("t", json!({}))
        .then_text("다시 했습니다");
    let Some(h) = Harness::agents_on(
        Backend::Mysql,
        3,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await
    else {
        return;
    };
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let run = h.pods[0]
        .engine
        .run(ask(&t, "a").requested_by(minsu()))
        .await
        .unwrap();
    hold.entered().await;
    h.pods[0].kill();
    // A takes the run over, finds the call unknown, and freezes before its retry starts.
    let a_retry = h.pods[1].store.hold_next("start_tool_calls");
    h.advance(PAST_THE_LEASE);
    h.pods[1].tick_sweep().await;
    a_retry.entered().await;
    assert_eq!(call_t(&h, &t).await.status, ToolCallStatus::Unknown);
    // A's lease lapses; B finds the call unknown too and runs it again.
    h.advance(PAST_THE_LEASE);
    h.pods[2].tick_sweep().await;
    support::wait_until("b's retry to run", || {
        let count = count.clone();
        async move { count.get() == 2 }
    })
    .await;
    hold.release();
    run.wait().await.unwrap();
    // A resumes: its start is refused (its attempt is over), so it runs nothing.
    a_retry.release();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let call = call_t(&h, &t).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(count.get(), 2, "one retry");
    let record = h.run(&run.run_ref()).await;
    assert_eq!((record.status, record.attempt), (RunStatus::Succeeded, 3));
    assert_eq!(model.remaining(), 0);
}

// ---- a call that was sent is never told "not sent" ----

const SENT_NOT_AGAIN: &str = "The result of this call is unknown: an earlier attempt was sent, but no result came back. It was not sent again because the account changed since then.";

/// The toolset `n` on kim's account: `w` is idempotent and its gate opens; `a` asks approval.
/// Both calls wait at `hold`.
fn on_kims_account(hold: &support::Hold) -> TestToolset {
    let n = TestToolset::new(
        "n",
        vec![
            toolset_tool("w", &[]).idempotent(true),
            toolset_tool("a", &[]),
        ],
    )
    .account("kim@example.com")
    .gate(|tool, _args, _cx| {
        if tool.name() == "a" {
            PermissionDecision::approval("보낼까요?")
        } else {
            PermissionDecision::Open
        }
    });
    n.hold("w", hold);
    n.hold("a", hold);
    n
}

/// The call `name` after the owner died while it was out and the toolset came back on another
/// account: what it says and what the model read.
async fn sent_then_switched(backend: Backend, name: &str) -> Option<()> {
    let hold = support::Hold::new();
    let n = on_kims_account(&hold);
    let model = ScriptedProvider::new()
        .then_call(name, json!({}))
        .then_text("보내지 않았습니다");
    let h = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").toolset(n.clone()).build().unwrap()),
    )
    .await?;
    let t = thread("t");
    let mut run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("해 줘").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    if name == "n__a" {
        let asks = interrupts(&run.wait().await.unwrap());
        run = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
            .await
            .unwrap();
    }
    hold.entered().await;
    h.a().kill();
    n.set_account(Some("minsu@example.com"));
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, name).await.remove(0);
    assert_eq!(
        (call.status, call.retries, call.error.as_deref()),
        (ToolCallStatus::Unknown, 0, Some("TOOLSET_ACCOUNT_CHANGED")),
        "{name}"
    );
    assert_eq!(n.calls().len(), 1, "{name}: not sent again");
    let last = model.requests().pop().unwrap();
    let told = results(&last)
        .into_iter()
        .find(|(id, _)| id == call.tool_call_id.as_str())
        .unwrap()
        .1;
    assert_eq!(told, SENT_NOT_AGAIN, "{name}");
    assert!(
        h.questions(&t)
            .await
            .iter()
            .all(|question| question.kind != QuestionKind::Retry),
        "{name}: not asked about"
    );
    assert_eq!(model.remaining(), 0);
    Some(())
}

crate::both!(a_taker_cannot_relax_the_original_toolsets_replay_restriction);
async fn a_taker_cannot_relax_the_original_toolsets_replay_restriction(backend: Backend) {
    let hold = support::Hold::new();
    let tools = on_kims_account(&hold);
    tools.allow_unknown_retry(false);
    let model = ScriptedProvider::new()
        .then_call("n__w", json!({}))
        .then_text("Checking the original service");
    let Some(h) = Harness::agents_on(
        backend,
        2,
        Parts::new(&model).agent(agent("a").toolset(tools.clone()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("original");
    let run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("Please send").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    // Same account, policy and idempotent tool. The resolver now permits
    // retries, but the owner of the original attempt explicitly forbade one.
    tools.allow_unknown_retry(true);
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "n__w").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(tools.calls().len(), 1);
    assert_eq!(h.questions(&t).await.len(), 0);
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_sent_call_refused_at_its_retry_stays_unknown_and_says_so);
/// An idempotent toolset call a gate opened, and an approved one.
async fn a_sent_call_refused_at_its_retry_stays_unknown_and_says_so(backend: Backend) {
    if sent_then_switched(backend, "n__w").await.is_none() {
        return;
    }
    sent_then_switched(backend, "n__a").await.unwrap();
}

/// An approved server tool left `unknown` whose gate now refuses is not
/// asked about; the model reads why it was not run again, and the run goes on.
#[tokio::test]
async fn the_re_checks_run_before_the_retry_question() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let hold = support::Hold::new();
    let refuse = Arc::new(AtomicBool::new(false));
    let now = refuse.clone();
    let (tool, count) = held("t", &hold);
    let tool = tool.gate(move |_args, _cx| {
        if now.load(Ordering::SeqCst) {
            PermissionDecision::deny("no longer")
        } else {
            PermissionDecision::approval("t?")
        }
    });
    let model = ScriptedProvider::new().script(
        "a",
        [Reply::call("t", json!({})), Reply::text("못 했습니다")],
    );
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent_own("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asking = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("해 줘").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupts(&asking.wait().await.unwrap());
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    refuse.store(true, Ordering::SeqCst);
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(
        carrier.wait().await.unwrap().outcome,
        Outcome::Succeeded,
        "the run goes on"
    );
    let call = call_t(&h, &t).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(count.get(), 1, "not run again");
    assert_eq!(
        result_of(&model, 1, &call),
        "The result of this call is unknown: an earlier attempt was started, but no result came back. It was not run again because a rule refuses it now: no longer."
    );
    assert!(
        h.questions(&t)
            .await
            .iter()
            .all(|question| question.kind != QuestionKind::Retry)
    );
    assert_eq!(model.remaining(), 0);
}

// ---- Tool reports an unknown result ----

/// `u` says it cannot tell (`ToolError::unknown`) on its first call and answers on the next;
/// the counter counts its calls.
fn unsure() -> (Tool, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let tool = Tool::builder("u")
        .description("The u tool.")
        .input_schema(support::tools::schema(&[]))
        .function(move |_cx, _args| {
            let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    Err(stonetread_core::ToolError::unknown("the server timed out"))
                } else {
                    Ok("done".to_owned())
                }
            }
        });
    (tool, calls)
}

/// The call is `unknown` without a result, and the unknown rules apply at once: a call a
/// gate opened is told unknown, an approved one is asked about, an idempotent one runs again.
#[tokio::test]
async fn a_tool_error_unknown_follows_the_unknown_rules() {
    use std::sync::atomic::Ordering;
    let request = |t: &ExecutionScope| {
        ask(t, "a")
            .message(stonetread_core::Message::user("해 줘").author(minsu()))
            .requested_by(minsu())
    };

    // A gate opened it, and it is not idempotent: told unknown, not asked about.
    let (tool, calls) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("모릅니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(request(&t)).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(
        result_of(&model, 1, &call),
        format!("{UNKNOWN} The tool said: the server timed out")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_empty(&h.questions(&t).await);
    assert_eq!(model.remaining(), 0);

    // A person approved it, and it is not idempotent: asked whether to run it again.
    let (tool, calls) = unsure();
    let model = ScriptedProvider::new().then_call("u", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool.approval()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(request(&t))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    let retry = interrupts(&carrier.wait().await.unwrap());
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].kind, QuestionKind::Retry);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(model.remaining(), 0);

    // Idempotent: run again once, which answers.
    let (tool, calls) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool.idempotent()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(request(&t)).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(result_of(&model, 1, &call), "done");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(model.remaining(), 0);
}

/// D31: what a tool says with `ToolError::unknown` follows the fixed sentence the model reads, is
/// the call's `error`, and follows the retry question.
#[tokio::test]
async fn d31_what_a_tool_says_of_an_unknown_result_reaches_the_model_and_the_person() {
    let said = " The tool said: the server timed out";
    let request = |t: &ExecutionScope| {
        ask(t, "a")
            .message(stonetread_core::Message::user("해 줘").author(minsu()))
            .requested_by(minsu())
    };

    // Told unknown in the run that made it.
    let (tool, _) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("모릅니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(request(&t)).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(call.error.as_deref(), Some("the server timed out"));
    assert_eq!(result_of(&model, 1, &call), format!("{UNKNOWN}{said}"));

    // Asked about, then declined: the question and the result both say it.
    let (tool, _) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("그만두겠습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool.approval()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(request(&t))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    let retry = interrupts(&carrier.wait().await.unwrap());
    assert_eq!(
        retry[0].message,
        format!(
            "The result of u is unknown: it was started, but no result came back, so it may or may not have taken effect. Run it again?{said}"
        )
    );
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(call.error.as_deref(), Some("the server timed out"));
    h.a()
        .engine
        .answer(&t, vec![Answer::reject(retry[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(
        result_of(&model, 1, &call),
        format!("{NOT_RUN_AGAIN}{said}")
    );
    assert_eq!(model.remaining(), 0);
}

/// A successful retry has no error, whether it started again by
/// itself (idempotent, from `unknown`) or after a person said yes (from `approved`); the reason
/// the first attempt gave no longer describes the call (store S4).
#[tokio::test]
async fn d31_a_retry_that_succeeds_has_no_error() {
    let request = |t: &ExecutionScope| {
        ask(t, "a")
            .message(stonetread_core::Message::user("해 줘").author(minsu()))
            .requested_by(minsu())
    };

    // Idempotent: started again at once.
    let (tool, _) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool.idempotent()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let run = h.a().engine.run(request(&t)).await.unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(
        (call.status, call.retries, call.error),
        (ToolCallStatus::Succeeded, 1, None)
    );

    // Approved, then asked whether to run it again, and run again.
    let (tool, _) = unsure();
    let model = ScriptedProvider::new()
        .then_call("u", json!({}))
        .then_text("했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent_own("a").tool(tool.approval()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asks = interrupts(
        &h.a()
            .engine
            .run(request(&t))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    let retry = interrupts(&carrier.wait().await.unwrap());
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(call.error.as_deref(), Some("the server timed out"));
    let again = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(retry[0].id.clone())], &minsu())
        .await
        .unwrap();
    assert_eq!(again.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = calls_named(&h, &t, "u").await.remove(0);
    assert_eq!(
        (call.status, call.retries, call.error.as_deref()),
        (ToolCallStatus::Succeeded, 1, None)
    );
    assert_eq!(result_of(&model, 1, &call), "done");
    assert_eq!(model.remaining(), 0);
}

// ---- step 0 of the continuation plan: arms nothing ran ----

/// D11: an approved retry of a call that already started, refused by the re-check, goes back to
/// `unknown`, and the model reads why it was not run again.
#[tokio::test]
async fn an_approved_retry_refused_by_the_re_check_stays_unknown_and_says_why() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let hold = support::Hold::new();
    let refuse = Arc::new(AtomicBool::new(false));
    let now = refuse.clone();
    let (tool, count) = held("t", &hold);
    let tool = tool.gate(move |_args, _cx| {
        if now.load(Ordering::SeqCst) {
            PermissionDecision::deny("no longer")
        } else {
            PermissionDecision::approval("t?")
        }
    });
    let model = ScriptedProvider::new().script(
        "a",
        [Reply::call("t", json!({})), Reply::text("못 했습니다")],
    );
    let h = Harness::agents(
        2,
        Parts::new(&model).agent(agent_own("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let asking = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("해 줘").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupts(&asking.wait().await.unwrap());
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().kill();
    hold.release();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let retry = interrupts(&carrier.wait().await.unwrap());
    assert_eq!(retry[0].kind, QuestionKind::Retry);
    refuse.store(true, Ordering::SeqCst);
    let again = h
        .b()
        .engine
        .answer(&t, vec![Answer::approve(retry[0].id.clone())], &minsu())
        .await
        .unwrap();
    assert_eq!(again.wait().await.unwrap().outcome, Outcome::Succeeded);
    let call = call_t(&h, &t).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(count.get(), 1, "not run again");
    assert_eq!(
        result_of(&model, 1, &call),
        "The result of this call is unknown: an earlier attempt was started, but no result came back. It was not run again because a rule refuses it now: no longer."
    );
    assert_eq!(model.remaining(), 0);
}

/// E9 as it can happen: two engines find the same unknown idempotent call. The first holds it in
/// the re-check while its lease lapses; the second takes the run over and runs the call once
/// more; the first one's start is then fenced out, so the call never runs a third time (the
/// store answers `Lost` before it would say `RetryUsed`).
#[tokio::test]
async fn two_engines_on_one_unknown_idempotent_call_run_it_once_more() {
    use futures::FutureExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (work, gate_hold) = (support::Hold::new(), support::Hold::new());
    let (tool, count) = held("t", &work);
    let gates = Arc::new(AtomicUsize::new(0));
    let seen = gates.clone();
    let waiting = gate_hold.clone();
    // The second gate call (b's re-check) waits for `gate_hold`; the others open at once.
    let gate: Arc<stonetread_core::AppGateFn> = Arc::new(move |_call, _cx| {
        let second = seen.fetch_add(1, Ordering::SeqCst) == 1;
        let waiting = waiting.clone();
        async move {
            if second {
                waiting.wait().await;
            }
            Ok(PermissionDecision::Open)
        }
        .boxed()
    });
    let model =
        ScriptedProvider::new().script("a", [Reply::call("t", json!({})), Reply::text("했습니다")]);
    let h = Harness::agents(
        3,
        Parts::new(&model)
            .agent(agent_own("a").tool(tool.idempotent()).build().unwrap())
            .async_gate(gate),
    )
    .await;
    let t = thread("t");
    let run = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .message(stonetread_core::Message::user("해 줘").author(minsu()))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    work.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    gate_hold.entered().await;
    // b sits in the re-check while its lease lapses; c takes the run over.
    h.advance(PAST_THE_LEASE);
    h.pods[2].tick_sweep().await;
    work.release();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    gate_hold.release();
    h.b().tick_lease().await;
    let call = call_t(&h, &t).await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(count.get(), 2, "the first run, and c's one more");
    assert_eq!(
        gates.load(Ordering::SeqCst),
        3,
        "a's gate, b's and c's re-checks"
    );
    assert_eq!(model.remaining(), 0);
}

// ---- the review of 2026-11-17, item 2: which results say who let the call through ----

/// The stored result of the thread's call of `t`.
async fn stored_result_of_t(h: &Harness, t: &ExecutionScope) -> stonetread_core::Message {
    let call = call_t(h, t).await;
    h.messages(t)
        .await
        .into_iter()
        .find(|stored| stored.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
        .unwrap()
        .message
}

/// A tool that says it stopped ran and came back: its result says who let it through, on the
/// stored message and on the event.
#[tokio::test]
async fn a_tool_that_says_it_stopped_says_who_let_it_through() {
    let hold = support::Hold::new();
    let (tool, _) = held("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool.approval()).build().unwrap()),
    )
    .await;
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
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(call_t(&h, &t).await.status, ToolCallStatus::Cancelled);
    let result = stored_result_of_t(&h, &t).await;
    assert_eq!(result.content, "Stopped: stopped");
    assert_eq!(result.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(
        result.approved_by.as_ref().map(Author::id),
        Some(minsu().id())
    );
    let events = payloads(&h.events(&t).await, "TOOL_RESULT");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["allowed_by"], "approval");
    assert_eq!(events[0]["approved_by"]["id"], minsu().id());
}

/// No result came back: the sentences the framework writes for a call whose result is unknown
/// say nothing about who let it through, whether a stop's finish writes it (a stubborn tool) or
/// the unknown rules do (a takeover of a call a gate opened).
#[tokio::test]
async fn an_unknown_result_says_nothing_about_who_let_the_call_through() {
    // A stop's finish, for a call a person approved.
    let hold = support::Hold::new();
    let (tool, _) = stubborn("t", &hold);
    let model = ScriptedProvider::new().then_call("t", json!({}));
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(tool.approval()).build().unwrap())
            .grace(Duration::from_millis(20)),
    )
    .await;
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
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    hold.release();
    assert_eq!(call_t(&h, &t).await.allowed_by, Some(AllowedBy::Approval));
    let result = stored_result_of_t(&h, &t).await;
    assert_eq!(result.content, UNKNOWN);
    assert_eq!((result.allowed_by, result.approved_by), (None, None));

    // The unknown rules, at a takeover.
    let k = killed_while_running(Allowed::Gate, false, 2, vec![Reply::text("모릅니다")]).await;
    k.run.wait().await.unwrap();
    let result = stored_result_of_t(&k.h, &k.t).await;
    assert_eq!(result.content, UNKNOWN);
    assert_eq!((result.allowed_by, result.approved_by), (None, None));
    for payload in payloads(&k.h.events(&k.t).await, "TOOL_RESULT") {
        let object = payload.as_object().unwrap();
        assert!(
            !object.contains_key("allowed_by") && !object.contains_key("approved_by"),
            "{payload}"
        );
    }
}
