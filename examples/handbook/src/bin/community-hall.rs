//! Book a community hall through two independent HTTP endpoints on loopback.
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use stonetread::definition::AgentStore;
use stonetread::{
    PendingQuestion, QuestionKind, RunStart, TaskStatus, ToolEffect, ToolOutcomeReason,
    ToolsetPolicy,
    definition::{MemoryAgents, ToolsetRequest},
};
use stonetread::{
    ToolCallStatus,
    mcp::{McpBinding, McpServer},
    prelude::*,
    store::ToolObservation,
    testing::{Reply, ScriptedProvider},
};

#[derive(Clone)]
struct Desk {
    member: &'static str,
    entries: Arc<Mutex<Vec<Value>>>,
}
async fn handle(State(desk): State<Desk>, headers: HeaderMap, Json(rpc): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer example-pass") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = match rpc["method"].as_str() {
        Some("server/discover") => {
            json!({"resultType":"complete","supportedVersions":["2026-07-28"],
            "capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private"})
        }
        Some("tools/list") => json!({"resultType":"complete","cacheScope":"private","ttlMs":0,
            "tools":[{"name":desk.member,"inputSchema":{"type":"object","required":["slot"],
            "properties":{"slot":{"type":"integer"}}}}]}),
        Some("tools/call") if rpc["params"]["name"] == desk.member => {
            if desk.member == "reserve" {
                desk.entries
                    .lock()
                    .expect("desk")
                    .push(rpc["params"]["arguments"].clone());
                return StatusCode::BAD_GATEWAY.into_response();
            }
            json!({"resultType":"complete","content":[{"type":"text","text":"Slot 7 available"}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":rpc["id"],"result":result})).into_response()
}

fn binding(req: ToolsetRequest, active: Arc<AtomicBool>) -> Option<McpBinding> {
    let owner = Author::user("sam");
    if req.requested_by() != Some(&owner) {
        return None;
    }
    let access = McpBinding::new(format!("{}-sam", req.name), owner, |_| async {
        Ok(Some("example-pass".into()))
    })
    .recheck(move |_, _, _| std::future::ready(active.load(Ordering::Acquire)));
    Some(match req.name.as_str() {
        "calendar" => access
            .tools(["lookup"])
            .effect("lookup", ToolEffect::ReadOnly)
            .policy(ToolsetPolicy::ask().open(["lookup"])),
        "hall" => access
            .tools(["reserve"])
            .effect("reserve", ToolEffect::ExternalChange)
            .observe_only_on_unknown(["reserve"]),
        _ => return None,
    })
}

async fn pending_reservation(
    child: &TaskHandle,
    account: &Author,
    question: &PendingQuestion,
    reason: Option<ToolOutcomeReason>,
) -> anyhow::Result<()> {
    let call = child
        .tool_outcomes(account)
        .await?
        .into_iter()
        .find(|call| Some(&call.tool_call_id) == question.tool_call_id.as_ref())
        .context("reservation call")?;
    ensure!(call.effect == ToolEffect::ExternalChange);
    ensure!(call.status == ToolCallStatus::AwaitingApproval && call.reason == reason);
    Ok(())
}

async fn exercise(
    runtime: &Runtime,
    model: &ScriptedProvider,
    active: &AtomicBool,
    entries: &Mutex<Vec<Value>>,
    account: &Author,
) -> anyhow::Result<()> {
    for action in ["accept", "reject", "withdraw"] {
        model.queue_for(
            "lead",
            Reply::call(
                "spawn_agent",
                json!({"agent":"desk","task":"Reserve slot 7"}),
            ),
        );
        model.queue_for(
            "lead",
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":12000}),
            ),
        );
        model.queue_for("lead", Reply::text("Request closed."));
        model.queue_for("desk", Reply::call("calendar__lookup", json!({"slot":7})));
        model.queue_for("desk", Reply::call("hall__reserve", json!({"slot":7})));
        model.queue_for("desk", Reply::text("Checked the outcome."));
        let thread = ThreadId::generate();
        let root = runtime
            .start_task(TaskRequest::new(
                &thread,
                "lead",
                account,
                action,
                "Book a hall",
            ))
            .await?;
        let question = root
            .wait_for_questions(account)
            .await?
            .context("approval")?
            .remove(0);
        ensure!(question.kind == QuestionKind::Approval);
        ensure!(question.account.as_deref() == Some("hall-sam"));
        let child = runtime
            .task_handle(&thread, question.origin.task.as_deref().context("origin")?)
            .await?;
        ensure!(child.id() != root.id());
        pending_reservation(&child, account, &question, None).await?;
        // No report yet. Only the desk's own path includes both roles.
        ensure!(root.context_agents(account).await? == [AgentKey::from("lead")]);
        ensure!(
            child.context_agents(account).await?
                == [AgentKey::from("desk"), AgentKey::from("lead")]
        );
        if action == "withdraw" {
            active.store(false, Ordering::Release);
        }
        let answer = if action == "reject" {
            Answer::reject(&question.id)
        } else {
            Answer::approve(&question.id)
        };
        runtime.answer(&thread, [answer], account).await?;
        if action == "accept" {
            let retry = root
                .wait_for_questions(account)
                .await?
                .context("expected observation")?
                .remove(0);
            ensure!(retry.is_observation_only());
            // The same waiting status now follows a lost reply.
            pending_reservation(
                &child,
                account,
                &retry,
                Some(ToolOutcomeReason::ResultUnknown),
            )
            .await?;
            ensure!(
                runtime
                    .answer(&thread, [Answer::approve(&retry.id)], account)
                    .await
                    .is_err()
            );
            let target = child
                .retry_target(account, &retry)
                .await?
                .context("original approval")?;
            ensure!(target.approval.id == question.id);
            let original: Value =
                serde_json::from_str(target.approval.arguments.as_deref().context("slot")?)?;
            ensure!(*entries.lock().expect("desk") == [original]);
            let receipt = ToolObservation::new("hall-7", "The desk registered slot 7.")?;
            ensure!(child.reconcile_retry(account, &target, &receipt).await?);
        }
        ensure!(root.wait().await?.status == TaskStatus::Completed);
        // Recheck these roles against current access before using the desk's report.
        ensure!(
            root.context_agents(account).await? == [AgentKey::from("desk"), AgentKey::from("lead")]
        );
        let calls = child.tool_outcomes(account).await?;
        ensure!(calls.len() == 2 && calls[0].status == ToolCallStatus::Succeeded);
        let expected = match action {
            "accept" => ToolCallStatus::Unknown,
            "reject" => ToolCallStatus::Rejected,
            _ => ToolCallStatus::Failed,
        };
        ensure!(calls[1].status == expected);
        ensure!(entries.lock().expect("desk").len() == 1);
    }
    Ok(())
}

async fn example() -> anyhow::Result<()> {
    let entries = Arc::<Mutex<Vec<Value>>>::default();
    let active = Arc::new(AtomicBool::new(true));
    let mut servers = tokio::task::JoinSet::new();
    let mut catalog = AgentCatalog::builder()
        .model("lead", "scripted", "lead")
        .model("desk", "scripted", "desk");
    for (name, member) in [("calendar", "lookup"), ("hall", "reserve")] {
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let server =
            McpServer::new(name, format!("http://{}/mcp", port.local_addr()?)).tools([member]);
        let app = Router::new().route("/mcp", post(handle)).with_state(Desk {
            member,
            entries: entries.clone(),
        });
        servers.spawn(async move { axum::serve(port, app).await });
        let active = active.clone();
        catalog = catalog.toolset_provider(
            server.name(),
            server.provider(move |req| std::future::ready(Ok(binding(req, active.clone())))),
        );
    }

    let catalog = catalog.build()?;
    let desk = AgentSpec::from_yaml(
        "key: desk\nmodel: desk\ninstructions: Verify and reserve.\ntoolsets: [calendar,hall]",
    )?;
    let guest = RunStart::new(
        "guest-thread".into(),
        RunId::generate(),
        "desk".into(),
        Some(Author::user("guest")),
        1,
    );
    ensure!(
        catalog
            .assemble_for_resolver(&desk, &guest)
            .await
            .map_err(|_| anyhow::anyhow!("guest resolution failed"))?
            .build()?
            .toolsets()
            .is_empty()
    );

    let model = ScriptedProvider::new();
    let account = Author::user("sam");
    let source = MemoryAgents::new();
    let runtime = Runtime::builder()
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .delegated_approvals(true)
        .catalog(catalog)
        .agent_source(source.clone())
        .task_lead("lead", Collaboration::new().max_tasks(2))
        .build()
        .await?;
    let lead = AgentSpec::from_yaml(
        "key: lead\nmodel: lead\ninstructions: Ask the desk.\nsubagents: [{key: desk, description: Verify the calendar and reserve a slot.}]",
    )?;
    for definition in [desk, lead] {
        source
            .create(runtime.check_agent(definition).await?, &account)
            .await?;
    }
    exercise(&runtime, &model, &active, &entries, &account).await?;
    runtime.shutdown().await;
    model.assert_done();
    println!("Two MCP providers. One verified reservation. No writes on rejection or withdrawal.");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(45), example()).await?
}

#[tokio::test]
async fn resolve_and_recheck() -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(45), example()).await?
}
