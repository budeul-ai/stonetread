//! Exercise the HTTP adapter, the run loop and durable approval continuation together.
#![cfg(feature = "openai-responses")]
#![allow(clippy::unwrap_used)]
mod support;

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{Json, Router, extract::State, http::header, routing::post};
use serde_json::{Value, json};
use stonetread::prelude::*;
use stonetread::{OpenAiCompatible, Store, ToolCapabilities, ToolLoading, ToolPolicy};
use stonetread::{Outcome, SkillToolset, ToolTarget};
use stonetread_store::testing::TestDatabase;
use tokio::sync::mpsc;

struct Issues {
    calls: Arc<AtomicUsize>,
    target: ToolTarget,
}

#[toolset(name = "issues", description = "Issue operations", target = repo)]
impl Issues {
    fn repo(&self) -> ToolTarget {
        self.target.clone()
    }

    /// Find an issue.
    #[tool(idempotent)]
    async fn find(&self, id: u32) -> ToolResult<String> {
        tokio::task::yield_now().await;
        Ok(id.to_string())
    }

    /// Close an issue.
    #[tool(approval)]
    async fn close(&self, id: u32) -> ToolResult<String> {
        tokio::task::yield_now().await;
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!("closed {id}"))
    }

    /// A hidden operation.
    #[tool(approval)]
    async fn private_action(&self) -> ToolResult<String> {
        tokio::task::yield_now().await;
        panic!("hidden tool invoked")
    }
}

async fn responses(
    State(seen): State<mpsc::UnboundedSender<Value>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let after_tool = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["type"] == "function_call_output");
    let mut frames = String::new();
    let mut output = Vec::new();
    if after_tool {
        output.push(json!({"type":"message","role":"assistant","id":"msg_1",
            "status":"completed","content":[{"type":"output_text","text":"Done","annotations":[]}]}));
    } else {
        let tools = body["tools"].as_array().unwrap();
        let grouped = tools.iter().find(|tool| tool["type"] == "namespace");
        if tools.iter().any(|tool| tool["type"] == "tool_search") {
            output.push(
                json!({"type":"tool_search_call","execution":"server","id":"ts_1",
                "call_id":null,"status":"completed","arguments":{"paths":["issues"]}}),
            );
            let mut loaded = grouped.unwrap().clone();
            loaded["tools"]
                .as_array_mut()
                .unwrap()
                .retain(|t| t["name"] == "close");
            output.push(
                json!({"type":"tool_search_output","execution":"server","id":"ts_2",
                "call_id":null,"status":"completed","tools":[loaded]}),
            );
        }
        let mut call = json!({"type":"function_call","id":"fc_1","call_id":"provider_123",
            "name":"issues__close","arguments":"{\"id\":7}","status":"completed"});
        if grouped.is_some() {
            call["namespace"] = json!("issues");
            call["name"] = json!("close");
        }
        output.push(call);
        // The completed item is also present in the terminal response.
        for (index, item) in output.iter().enumerate() {
            let done = json!({"type":"response.output_item.done","output_index":index,
                "sequence_number":index+1,"item":item});
            writeln!(frames, "data: {done}\n").unwrap();
        }
    }
    seen.send(body).unwrap();
    let terminal = json!({"type":"response.completed","sequence_number":10,"response":{
        "object":"response","id":if after_tool {"resp_2"} else {"resp_1"},"model":"demo",
        "created_at":123,"status":"completed","output":output}});
    writeln!(frames, "data: {terminal}\n").unwrap();
    ([(header::CONTENT_TYPE, "text/event-stream")], frames)
}

async fn host(
    store: Arc<dyn Store>,
    url: &str,
    policy: ToolPolicy,
    calls: &Arc<AtomicUsize>,
) -> anyhow::Result<Runtime> {
    let provider = OpenAiCompatible::new("fixture", url, "fake-key")?
        .responses()
        .max_retries(0)
        .tool_policy("demo", policy);
    let service = Issues {
        calls: calls.clone(),
        target: ToolTarget::new("issue", "internal/tenant-004")?,
    };
    let mut members = service
        .into_group()
        .defer(["close", "private_action"])?
        .into_tools();
    let private = members.pop().unwrap();
    let agent = Agent::builder("helper")
        .model("fixture:demo")
        .tools(members)
        .skill(
            SkillToolset::new(
                Skill::builder("private-issues")
                    .description("Restricted issue operations")
                    .body("Require an explicit review.")
                    .approval(Approval::new())
                    .build(),
            )
            .tool(private),
        )
        .build()?;
    Ok(Runtime::builder()
        .store(store)
        .model_provider(provider)
        .agent(agent)
        .build()
        .await?)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Flat,
    Namespace,
    Deferred,
}

async fn roundtrip(store: Arc<dyn Store>, mode: Mode) -> anyhow::Result<()> {
    let (seen, mut requests) = mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/responses", post(responses))
        .with_state(seen);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let calls = Arc::new(AtomicUsize::new(0));
    let policy = match mode {
        Mode::Flat => ToolPolicy::new().loading(ToolLoading::Auto).strict(true),
        Mode::Namespace => ToolPolicy::new().capabilities(ToolCapabilities::namespace()),
        Mode::Deferred => ToolPolicy::new()
            .capabilities(ToolCapabilities::namespace_with_server_search())
            .loading(ToolLoading::Deferred),
    };
    let rt = host(store.clone(), &url, policy, &calls).await?;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let run = rt
        .run(RunRequest::new(&thread, "helper").message(Message::user("Close 7").author(&owner)))
        .await?;
    let outcome = support::within("approval", run.wait()).await?.outcome;
    let Outcome::Interrupted(asks) = outcome else {
        panic!("expected approval, got {outcome:?}")
    };
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].tool.as_deref(), Some("issues__close"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    rt.shutdown().await;

    let reopened = host(store.clone(), &url, policy, &calls).await?;
    let run = reopened
        .answer(&thread, [Answer::approve(&asks[0].id)], &owner)
        .await?;
    let result = support::within("finish after restart", run.wait()).await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "Done");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let first = requests.try_recv()?;
    let second = requests.try_recv()?;
    assert!(requests.try_recv().is_err());
    assert_requests(mode, &first, &second);
    reopened.shutdown().await;
    server.abort();
    // Neither deleting the last member nor changing its execution target can
    // expose the old arguments or results to another provider.
    check_revoked(store.clone(), &thread, &owner, true).await?;
    check_revoked(store, &thread, &owner, false).await
}

async fn check_revoked(
    store: Arc<dyn Store>,
    thread: &ThreadId,
    owner: &Author,
    rebind: bool,
) -> anyhow::Result<()> {
    let mut builder = Agent::builder("helper").model("scripted");
    if rebind {
        let service = Issues {
            target: ToolTarget::new("issue", "internal/tenant-005")?,
            calls: Arc::default(),
        };
        builder = builder.tool_group(service.into_group());
    }
    let model = stonetread::testing::ScriptedProvider::new().then_text("OK");
    let rt = Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(builder.build()?)
        .build()
        .await?;
    let run = rt
        .run(RunRequest::new(thread, "helper").message(Message::user("Continue").author(owner)))
        .await?;
    assert_eq!(run.wait().await?.text(), "OK");
    let history = serde_json::to_string(&model.requests()[0].request.messages)?;
    assert!(!history.contains("issues__close"));
    assert!(!history.contains("closed 7"));
    rt.shutdown().await;
    Ok(())
}

fn assert_requests(mode: Mode, first: &Value, second: &Value) {
    for req in [first, second] {
        let raw = req.to_string();
        for hidden in [
            "private_action",
            "tenant-004",
            "fake-key",
            "tool_history_v1",
        ] {
            assert!(!raw.contains(hidden), "{hidden} was sent");
        }
        let tools = req["tools"].as_array().unwrap();
        assert_eq!(
            tools.iter().any(|t| t["type"] == "tool_search"),
            mode == Mode::Deferred
        );
        if mode == Mode::Flat {
            assert!(tools.iter().any(|t| t["name"] == "issues__close"));
            let read = tools.iter().find(|t| t["name"] == "read_skill").unwrap();
            assert_eq!(read["strict"], true);
            assert_eq!(read["parameters"]["additionalProperties"], false);
        } else {
            let group = tools.iter().find(|t| t["type"] == "namespace").unwrap();
            assert_eq!(group["name"], "issues");
            assert_eq!(group["tools"].as_array().unwrap().len(), 2);
            assert!(group.get("defer_loading").is_none());
            assert!(group["tools"][0].get("defer_loading").is_none());
            assert_eq!(
                group["tools"][1]["defer_loading"] == true,
                mode == Mode::Deferred
            );
        }
        assert!(!tools.iter().any(|t| t["name"] == "read_skill_file"));
    }
    let input = second["input"].as_array().unwrap();
    let idx = input
        .iter()
        .position(|i| i["type"] == "function_call")
        .unwrap();
    let call = &input[idx];
    if mode == Mode::Deferred {
        assert_eq!(input[idx - 2]["type"], "tool_search_call");
        assert_eq!(input[idx - 1]["type"], "tool_search_output");
    }
    if mode != Mode::Flat {
        assert_eq!(call["namespace"], "issues");
        assert_eq!(call["name"], "close");
        assert_eq!(call["call_id"], "provider_123");
    }
    assert_eq!(input[idx + 1]["type"], "function_call_output");
    assert_eq!(input[idx + 1]["call_id"], call["call_id"]);
    assert!(
        input[idx + 1]["output"]
            .as_str()
            .unwrap()
            .contains("closed 7")
    );
}

#[tokio::test]
async fn grouped_tools_survive_restart_with_all_three_encodings() -> anyhow::Result<()> {
    for mode in [Mode::Flat, Mode::Namespace, Mode::Deferred] {
        roundtrip(Arc::new(MemoryStore::new()), mode).await?;
    }
    Ok(())
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires MySQL")]
async fn mysql_restores_search_and_call_ids_on_approval() -> anyhow::Result<()> {
    let db = TestDatabase::create("st_group_replay").await.unwrap();
    roundtrip(Arc::new(db.store()), Mode::Deferred).await
}
