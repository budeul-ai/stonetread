//! `McpToolset`'s failures through whole runs of the engine (skills-and-toolsets.md "`Toolset`
//! trait", the four calls without a result, and "규칙"): what the model reads for a call that
//! was not sent, refused credentials, and a call whose result is unknown, with the engine's
//! unknown rules on top (an idempotent tool is sent once more after the re-checks; a call a
//! person approved asks that person; a call a gate opened is told it is unknown). The lead's
//! rulings 1 and 2 sort 401, 403, 429, 503, 500, 502 and 504.

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, Author, Gate, Outcome, QuestionKind, ThreadId, ToolCallStatus,
};
use stonetread_mcp::{CredentialPurpose, CredentialRequest};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::engine::{Pods, agent_with, interrupts, result_in, wait_until};
use support::raw::{Raw, RawRequest, RawServer, raw_server};
use support::{Asked, Era, server, toolset};

/// How the server answers a call.
type Respond = fn() -> Raw;

const UNKNOWN: &str = "The result of this call is unknown: it was started, but no result came back. It may or may not have taken effect.";

fn script() -> ScriptedProvider {
    ScriptedProvider::new()
        .then(Reply::call("ext__echo", json!({"text": "hi"})))
        .then_text("done")
}

fn open(_tool: &stonetread_core::ToolsetTool, _cx: &stonetread_core::ToolContext) -> Gate {
    Gate::Open
}

/// A 2026-07-28 server that lists `echo` and answers its n-th call (0, 1, ..) with `answer(n)`.
async fn answering(
    answer: impl Fn(usize, &RawRequest) -> Raw + Send + Sync + 'static,
) -> RawServer {
    let calls = Arc::new(AtomicUsize::new(0));
    raw_server(move |r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
        ),
        "tools/call" => answer(calls.fetch_add(1, Ordering::SeqCst), r),
        _ => Raw::accepted(),
    })
    .await
}

fn status(code: u16) -> Raw {
    Raw::Respond(code, vec![], String::new())
}

#[tokio::test]
async fn a_401_at_the_call_asks_the_application_once_more_and_sends_once_more() {
    let server = answering(|_, r| match r.header("authorization") {
        Some("Bearer fresh") => Raw::tool_text(&r.id, "sent with the fresh token"),
        _ => Raw::Respond(
            401,
            vec![("www-authenticate", r#"Bearer error="invalid_token""#.into())],
            String::new(),
        ),
    })
    .await;
    let url = server.url.clone();
    let asked = Asked::default();
    let model = script();
    let pods = Pods::start(1, &model, {
        let asked = asked.clone();
        move || {
            agent_with(
                toolset(&url)
                    .account("acct")
                    .credentials(asked.function(|request: &CredentialRequest| {
                        if request.refused() {
                            "fresh"
                        } else {
                            "expired"
                        }
                        .to_owned()
                    }))
                    .gate(open)
                    .build()
                    .unwrap(),
            )
        }
    })
    .await;
    let t = ThreadId::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "sent with the fresh token"
    );
    let for_the_call: Vec<bool> = asked
        .requests()
        .iter()
        .filter(|request| matches!(request.purpose(), CredentialPurpose::Call { .. }))
        .map(CredentialRequest::refused)
        .collect();
    assert_eq!(for_the_call, [false, true]);
    assert_eq!(server.count("tools/call"), 2);
    pods.assert_script_used();
}

#[tokio::test]
async fn a_403_is_unauthorized_and_the_application_is_not_asked_again() {
    let server = answering(|_, _| {
        Raw::Respond(
            403,
            vec![("content-type", "text/plain".into())],
            "forbidden".into(),
        )
    })
    .await;
    let url = server.url.clone();
    let asked = Asked::default();
    let model = script();
    let pods = Pods::start(1, &model, {
        let asked = asked.clone();
        move || {
            agent_with(
                toolset(&url)
                    .account("acct")
                    .credentials(asked.function(|_| "tok".to_owned()))
                    .gate(open)
                    .build()
                    .unwrap(),
            )
        }
    })
    .await;
    let t = ThreadId::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Error (TOOLSET_UNAUTHORIZED): the tool server refused the request: the account lacks the permission (HTTP 403)"
    );
    assert!(asked.requests().iter().all(|request| !request.refused()));
    assert_eq!(server.count("tools/call"), 1);
    pods.assert_script_used();
}

#[tokio::test]
async fn a_busy_or_unavailable_server_is_read_by_the_model_as_not_sent() {
    // A 503 is "not sent" only with `Retry-After` (review Q1).
    for code in [429u16, 503] {
        let server = answering(move |_, _| {
            Raw::Respond(code, vec![("retry-after", "7".into())], String::new())
        })
        .await;
        let url = server.url.clone();
        let model = script();
        let pods = Pods::start(1, &model, move || {
            agent_with(
                toolset(&url)
                    .gate(open)
                    .idempotent(["echo"])
                    .build()
                    .unwrap(),
            )
        })
        .await;
        let t = ThreadId::from("t");
        pods.run_to_end(&t, "minsu").await;

        let call = pods.call_of(&t, "ext__echo").await;
        assert_eq!(
            (call.status, call.retries),
            (ToolCallStatus::Failed, 0),
            "{code}"
        );
        assert_eq!(
            result_in(&pods.request(1), &call.tool_call_id),
            format!(
                "Error (TOOLSET_UNAVAILABLE): the tool server is busy or unavailable (HTTP {code})"
            )
        );
        assert_eq!(
            server.count("tools/call"),
            1,
            "{code}: not sent again, even idempotent"
        );
        pods.assert_script_used();
    }
}

/// 500, 502, 504, a 503 without `Retry-After` and a dropped connection: the result is unknown. A call its gate opened is told
/// so and is not run again.
#[tokio::test]
async fn a_server_failure_or_a_dropped_connection_is_unknown_and_not_run_again() {
    let cases: [(&str, Respond); 5] = [
        ("500", || status(500)),
        // A 503 without `Retry-After`: a proxy may have passed the call on (review Q1).
        ("503", || status(503)),
        ("502", || status(502)),
        ("504", || status(504)),
        ("dropped", || Raw::Close),
    ];
    for (label, answer) in cases {
        let server = answering(move |_, _| answer()).await;
        let url = server.url.clone();
        let model = script();
        let pods = Pods::start(1, &model, move || {
            agent_with(toolset(&url).gate(open).build().unwrap())
        })
        .await;
        let t = ThreadId::from("t");
        pods.run_to_end(&t, "minsu").await;

        let call = pods.call_of(&t, "ext__echo").await;
        assert_eq!(call.status, ToolCallStatus::Unknown, "{label}");
        assert_eq!(
            result_in(&pods.request(1), &call.tool_call_id),
            UNKNOWN,
            "{label}"
        );
        assert!(
            pods.questions(&t).await.is_empty(),
            "{label}: nobody is asked"
        );
        assert_eq!(server.count("tools/call"), 1, "{label}");
        pods.assert_script_used();
    }
}

#[tokio::test]
async fn an_idempotent_call_whose_result_is_unknown_is_sent_once_more() {
    let server = answering(|n, r| match n {
        0 => status(502),
        _ => Raw::tool_text(&r.id, "the second time"),
    })
    .await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .gate(open)
                .idempotent(["echo"])
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ThreadId::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "the second time"
    );
    assert_eq!(server.count("tools/call"), 2);
    assert_eq!(pods.questions(&t).await.len(), 0);
    pods.assert_script_used();
}

/// The retry of an idempotent call passes the re-checks first: a gate that refuses now stops it
/// before anything is sent again. The call stays `unknown`, and the model reads why it was not
/// sent again (dogfooding D7, 7A.120).
#[tokio::test]
async fn an_idempotent_retry_is_not_sent_when_the_gate_refuses_now() {
    let server = answering(|_, _| status(502)).await;
    let url = server.url.clone();
    let gated = Arc::new(AtomicUsize::new(0));
    let model = script();
    let pods = Pods::start(1, &model, {
        let gated = gated.clone();
        move || {
            let gated = gated.clone();
            agent_with(
                toolset(&url)
                    .idempotent(["echo"])
                    .gate(move |_tool, _cx| {
                        if gated.fetch_add(1, Ordering::SeqCst) == 0 {
                            Gate::Open
                        } else {
                            Gate::deny("the quota for today is used up")
                        }
                    })
                    .build()
                    .unwrap(),
            )
        }
    })
    .await;
    let t = ThreadId::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "The result of this call is unknown: an earlier attempt was sent, but no result came back. It was not sent again because a rule refuses it now: the quota for today is used up."
    );
    assert_eq!(server.count("tools/call"), 1, "not sent again");
    pods.assert_script_used();
}

/// The default gate asks; after the approval the call's result is unknown, so the person is asked
/// whether to run it again; approved, it is re-checked and sent once more.
#[tokio::test]
async fn an_approved_call_whose_result_is_unknown_asks_whether_to_send_it_again() {
    let server = answering(|n, r| match n {
        0 => status(500),
        _ => Raw::tool_text(&r.id, "the second time"),
    })
    .await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ThreadId::from("t");
    let minsu = Author::user("minsu");
    let approval = interrupts(&pods.run_to_end(&t, "minsu").await).remove(0);

    let carried = pods
        .a()
        .answer(&t, vec![Answer::approve(approval.id.clone())], &minsu)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let retry = interrupts(&carried).remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(
        (call.status, call.allowed_by),
        (ToolCallStatus::AwaitingApproval, Some(AllowedBy::Approval))
    );
    assert_eq!(server.count("tools/call"), 1);

    let again = pods
        .a()
        .answer(&t, vec![Answer::approve(retry.id.clone())], &minsu)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(again.outcome, Outcome::Succeeded);
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(server.count("tools/call"), 2);
    let read = result_in(&pods.request(1), &call.tool_call_id);
    assert!(read.contains("the second time"), "{read}");
    pods.assert_script_used();
}

/// Engine a dies while the server holds the call; engine b takes the run over, finds the call
/// running, makes it unknown and, the tool being idempotent, sends it once more.
#[tokio::test]
async fn after_a_takeover_an_idempotent_call_cut_off_by_the_dead_engine_is_sent_once_more() {
    let server = answering(|n, r| match n {
        0 => Raw::Hang,
        _ => Raw::tool_text(&r.id, "sent by the taker"),
    })
    .await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(2, &model, move || {
        agent_with(
            toolset(&url)
                .gate(open)
                .idempotent(["echo"])
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ThreadId::from("t");
    let run = pods.run(&t, "minsu").await;
    wait_until("the call to reach the server", || {
        let calls = server.count("tools/call");
        async move { calls == 1 }
    })
    .await;

    pods.take_over().await;
    let result = run.wait().await.unwrap();

    assert_eq!(result.outcome, Outcome::Succeeded);
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Succeeded, 1));
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "sent by the taker"
    );
    assert_eq!(server.count("tools/call"), 2);
    pods.assert_script_used();
}

/// Engine a dies during an approved call; the taker asks the person whether to send it again
/// rather than sending it on its own.
#[tokio::test]
async fn after_a_takeover_an_approved_call_cut_off_by_the_dead_engine_asks_a_person() {
    let server = answering(|n, r| match n {
        0 => Raw::Hang,
        _ => Raw::tool_text(&r.id, "not reached"),
    })
    .await;
    let url = server.url.clone();
    let model = ScriptedProvider::new().then(Reply::call("ext__echo", json!({"text": "hi"})));
    let pods = Pods::start(2, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ThreadId::from("t");
    let approval = interrupts(&pods.run_to_end(&t, "minsu").await).remove(0);
    let carrier = pods
        .a()
        .answer(
            &t,
            vec![Answer::approve(approval.id.clone())],
            &Author::user("minsu"),
        )
        .await
        .unwrap();
    wait_until("the call to reach the server", || {
        let calls = server.count("tools/call");
        async move { calls == 1 }
    })
    .await;

    pods.take_over().await;
    let retry = interrupts(&carrier.wait().await.unwrap()).remove(0);

    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_eq!(retry.toolset.as_deref(), Some("ext"));
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(
        server.count("tools/call"),
        1,
        "not sent again without the person"
    );
    pods.assert_script_used();
}

/// A stop while the server holds the call: the cancellation reaches the server, the call's result
/// is unknown, and no later run sends it again.
#[tokio::test]
async fn a_stop_during_a_call_cancels_it_on_the_server_and_it_is_not_run_again() {
    for era in [Era::Modern, Era::Legacy] {
        let server = server(era).await;
        let url = server.url.clone();
        let model = ScriptedProvider::new()
            .then(Reply::call("ext__sleep", json!({"ms": 30_000})))
            .then_text("I could not tell whether it ran");
        let pods = Pods::start(1, &model, move || {
            agent_with(
                toolset(&url)
                    .gate(open)
                    .timeout(std::time::Duration::from_secs(60))
                    .build()
                    .unwrap(),
            )
        })
        .await;
        let t = ThreadId::from("t");
        let run = pods.run(&t, "minsu").await;
        let state = server.state.clone();
        wait_until("the call to reach the server", || {
            let calls = state.tool_calls();
            async move { calls == 1 }
        })
        .await;

        pods.a().cancel(&run.run_ref()).await.unwrap();
        let stopped = run.wait().await.unwrap();
        assert_eq!(stopped.outcome, Outcome::Cancelled, "{era:?}");
        let state = server.state.clone();
        wait_until("the server to see the cancellation", || {
            let cancels = state.tool_cancels();
            async move { cancels == 1 }
        })
        .await;
        let call = pods.call_of(&t, "ext__sleep").await;
        assert_eq!(call.status, ToolCallStatus::Unknown, "{era:?}");

        // The agent's next run reads that the result is unknown and sends nothing.
        pods.run_to_end(&t, "minsu").await;
        assert_eq!(
            result_in(&pods.request(1), &call.tool_call_id),
            UNKNOWN,
            "{era:?}"
        );
        assert_eq!(server.state.tool_calls(), 1, "{era:?}: never sent again");
        assert_eq!(pods.questions(&t).await.len(), 0);
        pods.assert_script_used();
    }
}
