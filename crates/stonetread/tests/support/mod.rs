//! What the facade's tests share: waiting with a cap, reading an SSE
//! body, and a test server for examples/server.md's handlers.

#![allow(dead_code, unreachable_pub)]

pub mod sse;

use std::future::Future;
use std::time::Duration;
use stonetread::agui;

use serde_json::{Value, json};
use stonetread::agui::RunAgentInput;
use stonetread::testing::ScriptedProvider;
use stonetread::{Agent, MemoryStore, Runtime, RuntimeBuilder, ThreadId};

/// An agent on the scripted model with these tools.
pub fn scripted_agent(key: &str, tools: Vec<stonetread::Tool>) -> Agent {
    Agent::builder(key)
        .model("scripted")
        .tools(tools)
        .build()
        .expect("a test agent builds")
}

/// Keep the short write cycle when a test overrides other worker fields.
pub fn test_worker() -> stonetread::WorkerSettings {
    stonetread::WorkerSettings {
        flush_interval: Duration::from_millis(2),
        ..stonetread::WorkerSettings::default()
    }
}

/// A builder on `store` and `provider`, with a 2 ms write cycle.
pub fn builder(store: &MemoryStore, provider: &ScriptedProvider) -> RuntimeBuilder {
    Runtime::builder()
        .store(store.clone())
        .model_provider(provider.clone())
        .worker(test_worker())
}

/// A tool that asks for approval on every call and returns "done".
pub fn approval_tool(name: &str) -> stonetread::Tool {
    stonetread::Tool::builder(name)
        .description("Does something that needs approval.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _arguments| async move { Ok::<_, stonetread::ToolError>("done") })
        .approval()
}

/// A tool the screen offers.
pub fn client_tool(name: &str) -> stonetread::agui::Tool {
    stonetread::agui::Tool::builder(name)
        .description("Picks something on the screen.")
        .parameters(json!({ "type": "object" }))
        .build()
}

/// An AG-UI request body for `thread` with these messages, `resume` entries and tools,
/// decoded as `agui::Input` reads it.
#[allow(clippy::needless_pass_by_value)]
pub fn request(thread: &ThreadId, messages: Value, resume: Value, tools: Value) -> RunAgentInput {
    let body = json!({
        "threadId": thread.as_str(), "runId": "client-run", "state": {},
        "messages": messages, "tools": tools, "context": [], "forwardedProps": {},
        "resume": resume,
    });
    stonetread::agui::decode(body.to_string().as_bytes()).expect("a test request decodes")
}

/// How long `wait_until` waits before the test fails.
const WAIT_CAP: Duration = Duration::from_secs(5);

/// Polls `condition` every 2 ms until it holds; fails the test after 5 s, naming `what`.
pub async fn wait_until<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + WAIT_CAP;
    loop {
        if condition().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited 5 s for {what}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Runs `future` with a cap of 5 s; fails the test naming `what` when it is not done.
pub async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT_CAP, future)
        .await
        .unwrap_or_else(|_elapsed| panic!("waited 5 s for {what}"))
}

/// The thread's tool calls, as the store has them.
pub async fn calls(
    store: &MemoryStore,
    thread: &ThreadId,
) -> Vec<stonetread::store::ToolCallRecord> {
    use stonetread::Store;
    store
        .tool_calls(&stonetread::store::ToolCallQuery::new(thread))
        .await
        .expect("the calls can be read")
}

/// The thread's questions, as the store has them.
pub async fn questions(
    store: &MemoryStore,
    thread: &ThreadId,
) -> Vec<stonetread::store::QuestionRecord> {
    use stonetread::Store;
    store
        .questions(&stonetread::store::QuestionQuery::new(thread))
        .await
        .expect("the questions can be read")
}

/// The thread's runs, as the store has them.
pub async fn runs(store: &MemoryStore, thread: &ThreadId) -> Vec<stonetread::store::RunRecord> {
    use stonetread::Store;
    store
        .runs(&stonetread::store::RunQuery::new(thread))
        .await
        .expect("the runs can be read")
}

/// Waits until no run of the thread is queued or running.
pub async fn wait_idle(store: &MemoryStore, thread: &ThreadId) {
    wait_until("the thread to be idle", || async {
        runs(store, thread).await.iter().all(|run| {
            !matches!(
                run.status,
                stonetread::RunStatus::Queued | stonetread::RunStatus::Running
            )
        })
    })
    .await;
}

/// The text of every message of the model's request `index`, joined by newlines.
pub fn request_text(provider: &ScriptedProvider, index: usize) -> String {
    provider.requests()[index]
        .messages()
        .iter()
        .map(|message| message.text().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Tests that serve hold this for their whole length: the server's stop is a SIGTERM to this
/// process (`app::stop_server`), so two servers of two tests must not run at once (under
/// `cargo test`; nextest runs each test in its own process).
pub async fn server_turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    TURN.lock().await
}

/// Waits until the thread has no run that is running, through the Runtime only.
pub async fn wait_idle_of(runtime: &Runtime, thread: &ThreadId) {
    let mut frames = agui::subscribe(
        runtime,
        thread,
        stonetread::agui::Subscribe::join().until_idle(),
    )
    .await
    .expect("a subscription");
    within("the thread to be idle", async {
        while let Some(frame) = frames.next().await {
            frame.expect("the subscription stays readable until the thread is idle");
        }
    })
    .await;
}
