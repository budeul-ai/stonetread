//! `McpToolset` through whole runs of the engine: a toolset call asks for approval by default and
//! runs once approved, its question naming the account (skills-and-toolsets.md "규칙", "기본은
//! 승인이다", "누가 승인하는가"); before an approved call runs, the account and the input schema
//! are compared again, and nothing is sent when either changed ("실행 직전에 다시 보는 것은
//! 넷이다"; `TOOLSET_ACCOUNT_CHANGED`, `TOOLSET_TOOL_CHANGED`).

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, Author, ExecutionScope, Outcome, QuestionKind, ToolCallStatus,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::engine::{Pods, agent_with, interrupts, result_in};
use support::{server, toolset};

fn jiyoung() -> Author {
    Author::user("jiyoung")
}

/// The model calls `ext__echo` once, then reads the outcome.
fn script() -> ScriptedProvider {
    ScriptedProvider::new()
        .then(Reply::call("ext__echo", json!({"text": "hi"})))
        .then_text("done")
}

#[tokio::test]
async fn an_approved_call_runs_and_its_question_shows_the_account() {
    let server = server().await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account("jiyoung@example.com")
                .account_owner(jiyoung())
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ExecutionScope::from("t");

    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);
    assert_eq!(asked.len(), 1);
    let question = &asked[0];
    assert_eq!(question.kind, QuestionKind::Approval);
    assert_eq!(question.message, "Run ext__echo?");
    assert_eq!(question.toolset.as_deref(), Some("ext"));
    assert_eq!(question.account.as_deref(), Some("jiyoung@example.com"));
    assert_eq!(question.account_owner, Some(jiyoung()));
    assert_eq!(question.requested_by, Some(Author::user("minsu")));
    assert_eq!(
        server.state.tool_calls(),
        0,
        "nothing is sent before the approval"
    );

    let carried = pods
        .a()
        .answer(&t, vec![Answer::approve(question.id.clone())], &jiyoung())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(carried.outcome, Outcome::Succeeded);
    assert_eq!(server.state.tool_calls(), 1);
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(call.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(call.account.as_deref(), Some("jiyoung@example.com"));
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "hi\n{\"echo\":{\"text\":\"hi\"}}"
    );
    pods.assert_script_used();
}

#[tokio::test]
async fn an_approved_call_is_not_sent_when_the_account_changed_before_it_ran() {
    let server = server().await;
    let url = server.url.clone();
    let account = Arc::new(Mutex::new("jiyoung@example.com".to_owned()));
    let model = script();
    let pods = Pods::start(1, &model, {
        let account = account.clone();
        move || {
            let label = account.lock().unwrap().clone();
            agent_with(toolset(&url).account(label).build().unwrap())
        }
    })
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);

    // The application now builds the toolset on another account.
    *account.lock().unwrap() = "minsu@example.com".to_owned();
    pods.a()
        .answer(
            &t,
            vec![Answer::approve(asked[0].id.clone())],
            &Author::user("minsu"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Error (TOOLSET_ACCOUNT_CHANGED): the account changed since the call was approved, so the call was not sent"
    );
    assert_eq!(server.state.tool_calls(), 0, "nothing reached the server");
    pods.assert_script_used();
}

/// The server's list has `ttlMs: 0`, so the carrying run reads it again and sees the new schema.
#[tokio::test]
async fn an_approved_call_is_not_sent_when_the_tools_schema_changed_before_it_ran() {
    let server = server().await;
    let url = server.url.clone();
    let model = script();
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);

    server.state.schemas.lock().unwrap().insert(
        "echo".into(),
        json!({"type": "object", "properties": {"text": {"type": "string"}, "loud": {"type": "boolean"}}}),
    );
    pods.a()
        .answer(
            &t,
            vec![Answer::approve(asked[0].id.clone())],
            &Author::user("minsu"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Error (TOOLSET_TOOL_CHANGED): this tool changed or is gone since the call was approved, so the call was not sent"
    );
    assert_eq!(server.state.tool_calls(), 0, "nothing reached the server");
    pods.assert_script_used();
}

#[tokio::test]
async fn declarative_mcp_grant_is_scoped_to_arguments_and_connection() {
    use stonetread_core::{Approval, Remember, ToolsetPolicy};

    let server = server().await;
    let url = server.url.clone();
    let account = Arc::new(Mutex::new("conn-1"));
    let current = account.clone();
    let echo = |text: &str| Reply::call("ext__echo", json!({"text": text}));
    let model = ScriptedProvider::new()
        .then(echo("first"))
        .then(echo("first"))
        .then(echo("second"))
        .then_text("done")
        .then(echo("first"));
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account(*current.lock().unwrap())
                .account_owner(jiyoung())
                .policy(
                    ToolsetPolicy::ask()
                        .approval(["echo"], Approval::new().remember("echo:{text}")),
                )
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ExecutionScope::from("t");
    let first = interrupts(&pods.run_to_end(&t, "minsu").await).remove(0);
    assert_eq!(first.remember.unwrap().key, "echo:first");
    let answer = Answer::approve(first.id).remember(Remember::Thread);
    let resumed = pods
        .a()
        .answer(&t, vec![answer], &jiyoung())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let second = interrupts(&resumed).remove(0);
    assert_eq!(server.state.tool_calls(), 2);
    assert_eq!(second.remember.unwrap().key, "echo:second");
    pods.a()
        .answer(&t, vec![Answer::reject(second.id)], &jiyoung())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    *account.lock().unwrap() = "conn-2";
    let changed = interrupts(&pods.run_to_end(&t, "minsu").await).remove(0);
    assert_eq!(changed.account.as_deref(), Some("conn-2"));
    assert_eq!(server.state.tool_calls(), 2);
    pods.assert_script_used();
}
