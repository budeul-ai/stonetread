//! Actual Deskhand HTTP requests on a temporary loopback port. Every test uses its
//! own MemoryStore, app and model. No external services or model credentials.
use std::time::Duration;

use deskhand::{
    server::{App, router},
    shop::Shop,
};
use serde_json::{Value, json};
use stonetread::{
    Outcome, RunStatus,
    dispatch::{DispatchSnapshot, DispatchStatus, StepStatus},
};
use stonetread::{
    Store,
    prelude::*,
    store::RunQuery,
    testing::{Pause, Reply, ScriptedProvider},
};

/// Looks up the documents requested by the customer.
#[tool(idempotent)]
async fn lookup() -> ToolResult<String> {
    Ok("documents".into())
}

struct Desk {
    url: String,
    runtime: Runtime,
    store: MemoryStore,
    thread: ThreadId,
    task: tokio::task::JoinHandle<()>,
}

impl Desk {
    async fn start(model: &ScriptedProvider) -> anyhow::Result<Self> {
        let store = MemoryStore::new();
        let shop = Shop::memory();
        let runtime = Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .observer(
                "handoff",
                deskhand::observers::Handoff { shop: shop.clone() },
            )
            .agent(
                Agent::builder("support")
                    .model("scripted:support")
                    .tool(lookup)
                    .build()?,
            )
            .agent(Agent::builder("ops").model("scripted:ops").build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let app = App {
            runtime: runtime.clone(),
            shop,
            worker: "test".into(),
        };
        let thread = ThreadId::generate();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/threads/{thread}/messages", socket.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(socket, router(app)).await.unwrap() });
        Ok(Self {
            url,
            runtime,
            store,
            thread,
            task,
        })
    }

    async fn submit(&self, messages: Value) -> anyhow::Result<()> {
        let body = json!({"threadId":self.thread,"runId":"post","messages":messages,
           "tools":[deskhand::tools::confirm_address_tool(),
               {"name":"unlisted","description":"not offered","parameters":{"type":"object"}}],
           "forwardedProps":{},"context":[],"state":{}});
        let response = reqwest::Client::new()
            .post(&self.url)
            .header("X-User", "ivy")
            .timeout(Duration::from_secs(10))
            .json(&body)
            .send()
            .await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::ACCEPTED,
            "{}",
            response.text().await?
        );
        Ok(())
    }

    async fn dispatch(&self, id: &str) -> anyhow::Result<DispatchSnapshot> {
        let handle = self.runtime.dispatch_handle(&self.thread, id).await?;
        Ok(tokio::time::timeout(Duration::from_secs(8), handle.wait()).await??)
    }

    async fn stop(self) {
        self.task.abort();
        self.runtime.shutdown().await;
    }
}

fn user(id: &str, text: &str) -> Value {
    json!({"id":id,"role":"user","content":text})
}

#[tokio::test]
async fn old_mentions_do_not_redirect_new_messages_or_replay_a_plan() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "ops",
            [Reply::text("old result"), Reply::text("new ops result")],
        )
        .script("support", [Reply::text("new support result")]);
    let desk = Desk::start(&model).await?;
    let old = user("old", "@ops @ops check");
    desk.submit(json!([old])).await?;
    let rows = desk.store.runs(&RunQuery::new(&desk.thread)).await?;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].request.dispatch_id.is_none());
    let handle = desk.runtime.run_handle(&rows[0].run_ref()).await?;
    tokio::time::timeout(Duration::from_secs(8), handle.wait()).await??;
    let history = json!([old, user("new", "help"), user("last", "@ops check")]);
    desk.submit(history.clone()).await?;
    let support = desk.dispatch("new").await?;
    assert_eq!(support.steps.len(), 1);
    assert_eq!(support.steps[0].agent.as_str(), "support");
    assert_eq!(support.final_message.unwrap().text(), "new support result");
    let ops = desk.dispatch("last").await?;
    assert_eq!(ops.steps.len(), 1);
    assert_eq!(ops.steps[0].agent.as_str(), "ops");
    desk.submit(history).await?;
    assert_eq!(
        desk.store.runs(&RunQuery::new(&desk.thread)).await?.len(),
        3
    );
    assert_eq!(model.requests_for("ops").len(), 2);
    assert_eq!(model.requests_for("support").len(), 1);
    assert!(
        model
            .requests_for("ops")
            .iter()
            .all(|r| r.tool_names().is_empty())
    );
    model.assert_done();
    desk.stop().await;
    Ok(())
}

#[tokio::test]
async fn ordered_plan_waits_for_the_screen_and_offers_only_the_allowed_tool() -> anyhow::Result<()>
{
    let model = ScriptedProvider::new()
        .script(
            "support",
            [
                Reply::call(
                    "confirm_address",
                    json!({"order_id":"A-1002","address":"Elm"}),
                ),
                Reply::text("confirmed @ops"),
            ],
        )
        .script("ops", [Reply::text("done")]);
    let desk = Desk::start(&model).await?;
    let original = user("both", "@support @ops address");
    desk.submit(json!([original])).await?;
    let blocked = desk.dispatch("both").await?;
    assert_eq!(blocked.status, DispatchStatus::WaitingInput);
    assert_eq!(blocked.steps[1].status, StepStatus::Pending);
    assert!(model.requests_for("ops").is_empty());
    let pending = desk.runtime.snapshot(&desk.thread).await?.pending_questions;
    let call = pending[0].tool_call_id.as_ref().unwrap();
    desk.submit(json!([original,{"role":"tool","id":"answer","toolCallId":call,"content":"ok"}]))
        .await?;
    let complete = desk.dispatch("both").await?;
    assert_eq!(complete.status, DispatchStatus::Succeeded);
    assert_eq!(complete.final_message.unwrap().text(), "done");
    // A support reply mentioning ops must not start an extra observer handoff.
    stonetread::testing::observers_delivered(&desk.runtime).await?;
    assert_eq!(
        desk.store.runs(&RunQuery::new(&desk.thread)).await?.len(),
        3
    );
    let support = model.requests_for("support");
    assert_eq!(support.len(), 2);
    for request in support {
        let names = request.tool_names();
        assert!(names.contains(&"confirm_address"));
        assert!(!names.contains(&"unlisted"));
    }
    assert!(model.requests_for("ops")[0].tool_names().is_empty());
    model.assert_done();
    desk.stop().await;
    Ok(())
}

#[tokio::test]
async fn reversed_mentions_skip_support_when_ops_fails() -> anyhow::Result<()> {
    let model = ScriptedProvider::new().script(
        "ops",
        [Reply::fails(stonetread::model::ModelError::Other(
            "ops failed".into(),
        ))],
    );
    let desk = Desk::start(&model).await?;
    desk.submit(json!([user("both", "@ops @support @ops")]))
        .await?;
    let result = desk.dispatch("both").await?;
    assert_eq!(result.status, DispatchStatus::Failed);
    assert_eq!(result.steps[0].agent.as_str(), "ops");
    assert_eq!(result.steps[1].status, StepStatus::Skipped);
    assert!(model.requests_for("support").is_empty());
    model.assert_done();
    desk.stop().await;
    Ok(())
}

#[tokio::test]
async fn ordinary_followup_stays_in_the_mergeable_queue() -> anyhow::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "support",
        [
            Reply::call("lookup", json!({})).pause_after(0, pause.clone()),
            Reply::text("two"),
        ],
    );
    let desk = Desk::start(&model).await?;
    let first = user("m1", "help");
    desk.submit(json!([first])).await?;
    tokio::time::timeout(Duration::from_secs(8), pause.entered()).await?;
    let second = user("m2", "@support PDF");
    desk.submit(json!([first, second])).await?;
    desk.submit(json!([first, second, user("m3", "this week")]))
        .await?;
    let runs = desk.store.runs(&RunQuery::new(&desk.thread)).await?;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|r| r.request.dispatch_id.is_none()));
    pause.release();
    for row in runs {
        let handle = desk.runtime.run_handle(&row.run_ref()).await?;
        let result = tokio::time::timeout(Duration::from_secs(8), handle.wait()).await??;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    let rows = desk.store.runs(&RunQuery::new(&desk.thread)).await?;
    assert_eq!(
        rows.iter()
            .filter(|r| r.status == RunStatus::Merged)
            .count(),
        1
    );
    let requests = model.requests_for("support");
    assert_eq!(requests.len(), 2);
    for text in ["PDF", "this week"] {
        assert!(
            requests[1]
                .messages()
                .iter()
                .any(|m| m.text().contains(text))
        );
    }
    model.assert_done();
    desk.stop().await;
    Ok(())
}
