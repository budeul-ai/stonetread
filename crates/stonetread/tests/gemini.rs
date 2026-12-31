//! Signed function calls on the ordinary tool path across approval and restart.
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{Json, Router, extract::State, http::header, routing::post};
use serde_json::{Value, json};
use stonetread::Store;
use stonetread::prelude::*;
use stonetread::{Gemini, Outcome, store::MysqlStore};
use stonetread_store::testing::TestDatabase;
use tokio::sync::mpsc;

/// Reserve a synthetic room.
#[tool(approval)]
async fn reserve(calls: Data<Arc<AtomicUsize>>, room: String) -> ToolResult<String> {
    tokio::task::yield_now().await;
    calls.fetch_add(1, Ordering::SeqCst);
    Ok(format!("reserved {room}"))
}

fn signed_turn() -> Value {
    json!({"role":"model","parts":[{"text":"확인 중"},
        {"functionCall":{"id":"remote-7","name":"reserve","args":{"room":"A7"}},
         "thoughtSignature":"opaque-signature"}]})
}

async fn response(
    State(seen): State<mpsc::UnboundedSender<Value>>,
    Json(request): Json<Value>,
) -> impl axum::response::IntoResponse {
    let replied = request["contents"][1].is_object();
    seen.send(request).expect("capture request");
    let content = if replied {
        json!({"role":"model","parts":[{"text":"done"}]})
    } else {
        let mut turn = signed_turn();
        // The engine removes a repeated speaker label from public model text.
        turn["parts"][0]["text"] = json!("er:sam] 확인 중");
        turn["parts"]
            .as_array_mut()
            .expect("parts")
            .insert(0, json!({"text":"[us"}));
        turn
    };
    let frame = json!({"candidates":[{"content":content,"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":13,"candidatesTokenCount":9,"thoughtsTokenCount":3}});
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {frame}\n\n"),
    )
}

async fn host(
    store: Arc<dyn Store>,
    base: &str,
    calls: Arc<AtomicUsize>,
) -> anyhow::Result<Runtime> {
    let agent = Agent::builder("desk")
        .model("gemini:demo")
        .tool(reserve)
        .build()?;
    Ok(Runtime::builder()
        .store(store)
        .agent(agent)
        .data(calls)
        .model_provider(Gemini::with_base_url(base, "key-fixture")?.max_retries(0))
        .build()
        .await?)
}

async fn roundtrip(store: Arc<dyn Store>, reopened: Arc<dyn Store>) -> anyhow::Result<()> {
    let (seen, mut requests) = mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1beta", listener.local_addr()?);
    let app = Router::new()
        .route("/v1beta/models/{model}", post(response))
        .with_state(seen);
    let server =
        tokio::spawn(async move { axum::serve(listener, app).await.expect("fixture server") });
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = host(store.clone(), &base, calls.clone()).await?;
    let owner = Author::user("sam");
    let thread = ThreadId::generate();
    let run = rt
        .run(RunRequest::new(&thread, "desk").message(Message::user("Reserve A7").author(&owner)))
        .await?;
    let first = support::within("approval", run.wait()).await?;
    let Outcome::Interrupted(asks) = first.outcome else {
        anyhow::bail!("expected an approval, got {:?}", first.outcome);
    };
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].tool.as_deref(), Some("reserve"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let trace = store.model_calls(&run.run_ref()).await?;
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].provider, "gemini");
    assert!(!trace[0].usage_estimated);
    let detail = trace[0].detail.as_ref().expect("model detail").to_string();
    assert!(detail.contains("opaque-signature"));
    assert!(!detail.contains("key-fixture"));
    assert!(!detail.contains("A7"));
    rt.shutdown().await;
    let rt = host(reopened, &base, calls.clone()).await?;
    let resumed = rt
        .answer(&thread, [Answer::approve(&asks[0].id)], &owner)
        .await?;
    assert_ne!(resumed.run_id, run.run_id);
    let answer = support::within("resume", resumed.wait()).await?;
    assert_eq!(answer.outcome, Outcome::Succeeded);
    assert_eq!(answer.text(), "done");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let history = format!("{:?}", rt.stored_messages(&thread).await?);
    assert!(!history.contains("opaque-signature"));
    assert!(!history.contains("remote-7"));
    let initial = requests.try_recv()?;
    assert_eq!(
        initial["tools"][0]["functionDeclarations"][0]["name"],
        "reserve"
    );
    let after = requests.try_recv()?;
    assert!(requests.try_recv().is_err());
    assert_eq!(after["contents"][1], signed_turn());
    let result = &after["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(result["name"], "reserve");
    assert_eq!(result["id"], "remote-7");
    assert_eq!(result["response"]["output"], "reserved A7");
    rt.shutdown().await;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn signed_tool_turn_survives_runtime_restart() -> anyhow::Result<()> {
    let store = Arc::new(MemoryStore::new());
    roundtrip(store.clone(), store).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires MySQL")]
async fn signed_tool_turn_survives_mysql_reopen() -> anyhow::Result<()> {
    let db = TestDatabase::create("st_gemini").await.expect("test DB");
    let peer = MysqlStore::connect(&db.url()).await?;
    roundtrip(Arc::new(db.store()), Arc::new(peer)).await
}
