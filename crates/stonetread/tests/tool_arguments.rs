//! Verify model input, approval and execution across a Runtime restart.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stonetread::Outcome;
use stonetread::Store;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread_store::testing::TestDatabase;

#[derive(Debug, PartialEq)]
enum Seen {
    Gate(u32),
    App(String),
    Body(u32),
}
type Calls = Arc<Mutex<Vec<Seen>>>;

fn record(cx: &ToolContext, call: Seen) {
    cx.data::<Calls>().lock().unwrap().push(call);
}

fn check(args: &ArchiveRecordsArgs, cx: &ToolContext) -> PermissionDecision {
    record(cx, Seen::Gate(args.days));
    PermissionDecision::Open
}

/// Archive records.
#[tool(name = "archive", gate = check, approval)]
async fn archive_records(
    cx: &ToolContext,
    /// Minimum age in days.
    #[arg(default = 30, min = 1, max = 90)]
    days: u32,
) -> ToolResult<String> {
    record(cx, Seen::Body(days));
    Ok(format!("archived after {days} days"))
}

/// Archive records.
#[tool(name = "archive", approval)]
async fn different_default(
    cx: &ToolContext,
    /// Minimum age in days.
    #[arg(default = 60, min = 1, max = 90)]
    days: u32,
) -> ToolResult<String> {
    record(cx, Seen::Body(days));
    Ok(String::new())
}

async fn runtime(
    store: Arc<dyn Store>,
    model: &ScriptedProvider,
    calls: &Calls,
    tool: Tool,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .data(calls.clone())
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(2),
            ..stonetread::WorkerSettings::default()
        })
        .gate(|call, cx| async move {
            record(&cx, Seen::App(call.arguments));
            PermissionDecision::Open
        })
        .agent(Agent::builder("a").model("scripted").tool(tool).build()?)
        .build()
        .await
}

async fn approval_after_restart(
    store: Arc<dyn Store>,
    change_default: bool,
) -> stonetread::Result<()> {
    let calls = Calls::default();
    let model = ScriptedProvider::new()
        .then_call("archive", json!({"days":91}))
        .then_call("archive", json!({}))
        .then_text("done");
    let owner = Author::user("sam");
    let thread = ThreadId::generate();
    let rt = runtime(store.clone(), &model, &calls, archive_records()).await?;
    let run = rt
        .run(RunRequest::new(&thread, "a").message(Message::user("archive").author(&owner)))
        .await?;
    let Outcome::Interrupted(asks) = run.wait().await?.outcome else {
        panic!("expected a single approval for the corrected call");
    };
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let spec = requests[0]
        .request
        .tools
        .iter()
        .find(|tool| tool.name == "archive")
        .unwrap();
    assert_eq!(
        spec.parameters["properties"]["days"],
        json!({
            "type": "integer", "description": "Minimum age in days.",
            "minimum": 1, "maximum": 90, "default": 30
        })
    );
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("/days"))
    );
    assert_eq!(asks.len(), 1);
    let question = &asks[0];
    assert_eq!(question.tool.as_deref(), Some("archive"));
    assert_eq!(question.arguments.as_deref(), Some("{}"));
    assert!(
        question.message.contains("days=30 (default)"),
        "{}",
        question.message
    );
    assert_eq!(
        *calls.lock().unwrap(),
        [Seen::Gate(30), Seen::App("{}".into())]
    );
    rt.shutdown().await;

    let current = if change_default {
        let tool = different_default();
        let mut expected_schema = spec.parameters.clone();
        expected_schema["properties"]["days"]["default"] = json!(60);
        assert_eq!(tool.input_schema(), &expected_schema);
        tool
    } else {
        archive_records()
    };
    let reopened = runtime(store, &model, &calls, current).await?;
    let resumed = reopened
        .answer(&thread, [Answer::approve(&question.id)], &owner)
        .await?;
    assert_eq!(resumed.wait().await?.text(), "done");
    let prompts = model.requests();
    let result = prompts[2].messages();
    if change_default {
        assert!(result.iter().any(|m| {
            m.text()
                .contains("tool changed after the call was approved")
        }));
        assert_eq!(
            *calls.lock().unwrap(),
            [Seen::Gate(30), Seen::App("{}".into())]
        );
    } else {
        assert!(
            result
                .iter()
                .any(|m| m.text().contains("archived after 30 days"))
        );
        assert_eq!(
            *calls.lock().unwrap(),
            [
                Seen::Gate(30),
                Seen::App("{}".into()),
                Seen::Gate(30),
                Seen::App("{}".into()),
                Seen::Body(30)
            ]
        );
    }
    reopened.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn corrected_call_shows_the_default_and_preserves_the_raw_arguments() -> stonetread::Result<()>
{
    approval_after_restart(Arc::new(MemoryStore::new()), false).await?;
    if let Some(db) = TestDatabase::create("st_tool_arguments").await {
        approval_after_restart(Arc::new(db.store()), false).await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_approval_does_not_authorize_a_changed_default() -> stonetread::Result<()> {
    approval_after_restart(Arc::new(MemoryStore::new()), true).await?;
    if let Some(db) = TestDatabase::create("st_tool_default").await {
        approval_after_restart(Arc::new(db.store()), true).await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_ordinary_approval_tool_rejects_a_mistyped_call_before_prompting()
-> stonetread::Result<()> {
    /// Send payment.
    #[tool(approval)]
    async fn transfer(cx: &ToolContext, amount: u32) -> ToolResult<String> {
        record(cx, Seen::Body(amount));
        Ok(amount.to_string())
    }

    let calls = Calls::default();
    let model = ScriptedProvider::new()
        .then_call("transfer", json!({"amount":"a lot"}))
        .then_text("correct the amount");
    let rt = runtime(Arc::new(MemoryStore::new()), &model, &calls, transfer()).await?;
    let run = rt
        .run(RunRequest::new("t", "a").message(Message::user("transfer").author("user:sam")))
        .await?;
    let result = run.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("/amount"))
    );
    assert_eq!(calls.lock().unwrap().len(), 0);
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_app_only_approval_includes_the_effective_default() -> stonetread::Result<()> {
    /// Keep the latest revisions.
    #[tool]
    async fn retain(#[arg(default = 12)] count: u8) -> ToolResult<String> {
        Ok(count.to_string())
    }

    let model = ScriptedProvider::new().then_call("retain", json!({}));
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("a").model("scripted").tool(retain).build()?)
        .gate(|_, _| async { PermissionDecision::approval("Confirm retention?") })
        .build()
        .await?;
    let run = rt
        .run(RunRequest::new("t", "a").message(Message::user("retain").author("user:sam")))
        .await?;
    let Outcome::Interrupted(asks) = run.wait().await?.outcome else {
        panic!("expected an app approval");
    };
    assert_eq!(asks.len(), 1);
    let question = &asks[0];
    assert!(
        question.message.contains("count=12 (default)"),
        "{}",
        question.message
    );
    assert!(
        question.message.contains("Confirm retention?"),
        "{}",
        question.message
    );
    assert_eq!(question.arguments.as_deref(), Some("{}"));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
