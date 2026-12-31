//! The real server the client probes run against: what the facade
//! will assemble, by hand. Two engines on one `MemoryStore` and one clock, each with the store wrapped in
//! `Waking`, its own tailer and `Subscriptions`; this crate's `Translator`; axum on
//! `127.0.0.1:<port>`.
//!
//! ```text
//! cargo run -p stonetread-agui --example probe_server [port]     # port 0 (any) by default
//! ```
//!
//! Its first line is `listening on http://127.0.0.1:<port>`. A scenario is a fresh thread with
//! its agents' scripted replies, the agents that answer each request, and held points:
//!
//! - `POST /scenarios/{name}` makes the thread and returns `{"threadId"}`.
//! - `POST /threads/{id}/runs?after=` reads the body with `Input`, stores it (`receive`), runs the
//!   scenario's next responders, and streams from `after` (else `join`) until idle.
//! - `POST /threads/{id}/messages` the same without a stream (202).
//! - `GET /threads/{id}/events?after=&until_idle=` streams from `after`, else from
//!   `Last-Event-ID`, else `join`; until idle only with `until_idle=1`.
//! - `GET /threads/{id}` the conversation snapshot.
//! - `POST /threads/{id}/release` lets the scenario's next held point go.
//! - `POST /control/takeover/{id}` kills the engine holding the thread's run, moves the clock
//!   past the lease, and lets the other engine take it over (a new standby engine starts).
//! - `POST /control/prune` moves the clock 25 hours and prunes every scenario thread.
//! - `GET /control/grants/{id}` the remembered approvals of the thread (for r06).
//! - `POST /control/shutdown` shuts the serving engine down gracefully (its `Subscriptions`
//!   close, so its streams say `stonetread.closing`); the other engine serves from then on and
//!   takes its runs over; a new standby starts (r14).
//! - `POST /control/delete/{id}` deletes the thread (r15); with `?from=other` the engine that does
//!   not serve the screens deletes it (r16).
//!
//! The person is the header `x-user` (default `user:1`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::missing_panics_doc)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::future::BoxFuture;
use serde_json::json;
use stonetread_agui::{EventTailer, Input, Subscriptions, TailerSettings, Translator, Waking};
use stonetread_core::{
    Agent, AgentResolver, Author, ClockOffset, Error, ExecutionScope, ResolveError, RunRequest,
    RunStart, Store, Subscribe, Tool, ToolError, tools::ask_user,
};
use stonetread_core::{
    EventDraft, EventTranslator, ReadBackBase, RunEvent, RunScope, StoredEvent, ThreadMoment,
};
use stonetread_engine::{Engine, EngineSettings, Incoming, TestControl};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use stonetread_store::MemoryStore;

/// Simulate a newer worker without extending the subscriber's protocol vocabulary.
struct FutureWorker(Translator);
impl EventTranslator for FutureWorker {
    fn run_event(&self, run: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft> {
        let mut wire = self.0.run_event(run, event);
        if run.scope.to_string().starts_with("future-")
            && matches!(event, RunEvent::RunStarted { .. })
        {
            wire.push(EventDraft::new(
                "FUTURE_EVENT",
                json!({"type":"FUTURE_EVENT","version":42}),
            ));
        }
        wire
    }
    fn news(&self, at: &ThreadMoment) -> Vec<EventDraft> {
        self.0.news(at)
    }
    fn read_back(&self, events: &[StoredEvent], base: &ReadBackBase) -> Vec<RunEvent> {
        self.0.read_back(events, base)
    }
}

/// One engine and what reads beside it in the same process.
struct Pod {
    engine: Engine,
    control: TestControl,
    subscriptions: Subscriptions,
    tailer: EventTailer,
}

/// What a scenario's thread does.
#[derive(Default)]
struct Scenario {
    /// The agents that answer each `/runs` request, in order (none once used up).
    on_runs: VecDeque<Vec<&'static str>>,
    /// The agents that answer each `/messages` request, in order.
    on_messages: VecDeque<Vec<&'static str>>,
    /// The held points, released in order.
    pauses: VecDeque<Pause>,
}

struct App {
    store: Arc<dyn Store>,
    clock: ClockOffset,
    model: ScriptedProvider,
    resolver: Arc<Resolver>,
    pods: Mutex<Vec<Arc<Pod>>>,
    /// The pod that serves requests now.
    current: AtomicUsize,
    scenarios: Mutex<HashMap<ExecutionScope, Scenario>>,
    made: AtomicUsize,
}

/// Every scenario's agents: a script of their own per thread (`scripted:{thread}/{agent}`).
#[derive(Default)]
struct Resolver;

impl AgentResolver for Resolver {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        let key = start.agent().to_string();
        let model = format!("scripted:{}/{key}", start.scope());
        let agent = Agent::builder(key.as_str())
            .name(key.to_uppercase())
            .model(model)
            .tool(ask_user())
            .tool(send_mail())
            .build()
            .map_err(|error| ResolveError::new(error.to_string()));
        Box::pin(async move { agent })
    }
}

/// `send_mail`, which needs an approval that may be remembered.
fn send_mail() -> Tool {
    Tool::builder("send_mail")
        .description("Sends a mail.")
        .input_schema(json!({ "type": "object", "properties": { "to": { "type": "string" } }, "required": ["to"] }))
        .function(|_cx, args| async move {
            Ok::<_, ToolError>(format!("sent to {}", args["to"].as_str().unwrap_or("?")))
        })
        .gate(|_args, _cx| stonetread_core::PermissionDecision::approval("Send this mail?").remember("mail.send"))
}

impl App {
    fn pod(&self) -> Arc<Pod> {
        let pods = self.pods.lock().unwrap();
        Arc::clone(&pods[self.current.load(Ordering::SeqCst)])
    }

    async fn start_pod(&self, index: usize) -> Arc<Pod> {
        let mut tailing = TailerSettings::new(Duration::from_millis(20));
        tailing.idle_poll = Duration::from_millis(200);
        let tailer = EventTailer::start(Arc::clone(&self.store), tailing);
        let store: Arc<dyn Store> = Arc::new(Waking::new(Arc::clone(&self.store), tailer.clone()));
        let settings = EngineSettings {
            worker: stonetread_engine::WorkerSettings {
                name: format!("probe-{index}"),
                flush_interval: Duration::from_millis(20),
                // A scenario's held point never ends by itself: a graceful shutdown stops it soon.
                shutdown_timeout: Duration::from_millis(500),
                ..stonetread_engine::WorkerSettings::default()
            },
            sweep_interval: Duration::from_millis(100),
            ..EngineSettings::default()
        };
        let resolver: Arc<dyn AgentResolver> = self.resolver.clone();
        let engine = Engine::builder()
            .store(store)
            .clock(self.clock.clone())
            .translator(Arc::new(FutureWorker(Translator::new())))
            .settings(settings)
            .model_provider(Arc::new(self.model.clone()))
            .agent_resolver(resolver)
            .start()
            .await
            .expect("the engine starts");
        let control = engine.test_control();
        let subscriptions = Subscriptions::new(
            Arc::clone(&self.store),
            tailer.clone(),
            Duration::from_millis(20),
        );
        Arc::new(Pod {
            engine,
            control,
            subscriptions,
            tailer,
        })
    }

    /// The scenario's thread, with its replies queued.
    #[allow(clippy::too_many_lines)] // One arm per scenario.
    fn make(&self, name: &str) -> Result<ExecutionScope, String> {
        let n = self.made.fetch_add(1, Ordering::SeqCst);
        let thread = ExecutionScope::from(format!("{name}-{n}").as_str());
        let script = |agent: &str, replies: Vec<Reply>| {
            let _ = self
                .model
                .clone()
                .script(format!("{thread}/{agent}"), replies);
        };
        let pause = Pause::new;
        let mut scenario = Scenario::default();
        match name {
            // One agent answers, in pieces, held after its third piece.
            "chat" => {
                let held = pause();
                script(
                    "x",
                    vec![
                        Reply::text("Hello there! How can I help you today?")
                            .in_pieces(4)
                            .pause_after(3, held.clone()),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
                scenario.pauses.push_back(held);
            }
            // One answer, no held point (prune, metadata).
            "short" | "future" => {
                script("x", vec![Reply::text("Short answer.")]);
                scenario.on_runs.push_back(vec!["x"]);
            }
            // One message, two agents.
            "two-agents" => {
                script("x", vec![Reply::text("x here.")]);
                script("y", vec![Reply::text("y here.")]);
                scenario.on_runs.push_back(vec!["x", "y"]);
            }
            // Nobody answers.
            "quiet" => {}
            // x answers, held; a message during the run asks x again (the run takes it).
            "busy" => {
                let held = pause();
                script(
                    "x",
                    vec![
                        Reply::text("Working on it, step by step.")
                            .in_pieces(4)
                            .pause_after(3, held.clone()),
                        Reply::text("Got your second message."),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
                scenario.on_messages.push_back(vec!["x"]);
                scenario.pauses.push_back(held);
            }
            // x asks to send a mail; after the approval it says so.
            "approval" => {
                script(
                    "x",
                    vec![
                        Reply::call("send_mail", json!({ "to": "kim" })),
                        Reply::text("Sent."),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
            }
            // x calls the screen's `open_page`; after the result it says so.
            "client-tool" => {
                script(
                    "x",
                    vec![
                        Reply::call("open_page", json!({ "path": "/projects/p1" })),
                        Reply::text("Opened."),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
            }
            // x streams, held after its second piece, until a takeover; the taker answers again.
            "takeover" => {
                let held = pause();
                script(
                    "x",
                    vec![
                        Reply::text("hello world, this is the first engine")
                            .in_pieces(6)
                            .pause_after(2, held.clone()),
                        Reply::text("done after the takeover"),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
                scenario.pauses.push_back(held);
            }
            // x asks a question that does not wait, then reads the answer.
            "card" => {
                script(
                    "x",
                    vec![
                        Reply::call(
                            "ask_user",
                            json!({ "question": "Which day?", "choices": ["Mon", "Tue"], "wait": false }),
                        ),
                        Reply::text("Asked."),
                        Reply::text("Tuesday it is."),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
            }
            // x waits for an approval; then y runs, held.
            "open-approval" => {
                let held = pause();
                script("x", vec![Reply::call("send_mail", json!({ "to": "kim" }))]);
                script(
                    "y",
                    vec![
                        Reply::text("y is busy for a while")
                            .in_pieces(3)
                            .pause_after(2, held.clone()),
                    ],
                );
                scenario.on_runs.push_back(vec!["x"]);
                scenario.on_runs.push_back(vec!["y"]);
                scenario.pauses.push_back(held);
            }
            other => return Err(format!("no scenario `{other}`")),
        }
        self.scenarios
            .lock()
            .unwrap()
            .insert(thread.clone(), scenario);
        Ok(thread)
    }

    fn responders(&self, thread: &ExecutionScope, runs: bool) -> Vec<&'static str> {
        let mut scenarios = self.scenarios.lock().unwrap();
        let Some(scenario) = scenarios.get_mut(thread) else {
            return Vec::new();
        };
        let queue = if runs {
            &mut scenario.on_runs
        } else {
            &mut scenario.on_messages
        };
        queue.pop_front().unwrap_or_default()
    }

    /// `receive`, then the scenario's responders: what examples/server.md's routes do.
    async fn take(
        &self,
        thread: &ExecutionScope,
        body: &ag_ui::RunAgentInput,
        me: &Author,
        runs: bool,
    ) -> Result<(), Error> {
        let pod = self.pod();
        let read = stonetread_agui::read_request(self.store.as_ref(), thread, body).await?;
        let incoming = Incoming {
            answers: read.answers,
            tool_results: read.tool_results,
            messages: read.messages,
            client_tools: read.client_tools,
        };
        let received = pod.engine.receive(thread, incoming, me).await?;
        for agent in self.responders(thread, runs) {
            pod.engine
                .run(
                    RunRequest::new(thread, agent)
                        .client_tools(received.client_tools.clone())
                        .requested_by(me.clone()),
                )
                .await?;
        }
        Ok(())
    }
}

/// An error as JSON with a status the code implies.
struct Failed(Error);

impl IntoResponse for Failed {
    fn into_response(self) -> Response {
        use stonetread_core::ErrorCode as C;
        let status = match self.0.code() {
            C::ThreadNotFound => StatusCode::NOT_FOUND,
            C::AnswerNotAllowed => StatusCode::FORBIDDEN,
            C::ThreadDeleted => StatusCode::GONE,
            C::StoreFailed | C::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        };
        let body = json!({ "code": self.0.code().as_str(), "message": self.0.message() });
        (status, Json(body)).into_response()
    }
}

impl From<Error> for Failed {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

/// The person: the header `x-user`, default `user:1`, with a display name.
fn me(headers: &HeaderMap) -> Author {
    let id = headers
        .get("x-user")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("user:1");
    let name = match id {
        "user:1" => "Minsu",
        "user:2" => "Jiyoung",
        _ => "Guest",
    };
    Author::new(id).name(name)
}

fn after(query: &HashMap<String, String>) -> Option<u64> {
    query.get("after").and_then(|after| after.parse().ok())
}

async fn scenario(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    match app.make(&name) {
        Ok(thread) => Json(json!({ "threadId": thread.conversation_id() })).into_response(),
        Err(message) => (StatusCode::NOT_FOUND, message).into_response(),
    }
}

async fn runs(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Input(body): Input,
) -> Result<stonetread_agui::Sse, Failed> {
    let thread = ExecutionScope::from(thread.as_str());
    app.take(&thread, &body, &me(&headers), true).await?;
    let at = after(&query).map_or_else(Subscribe::join, Subscribe::after);
    let subscription = app
        .pod()
        .subscriptions
        .subscribe(&thread, at.until_idle())
        .await?;
    Ok(stonetread_agui::sse(subscription))
}

async fn messages(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
    headers: HeaderMap,
    Input(body): Input,
) -> Result<StatusCode, Failed> {
    let thread = ExecutionScope::from(thread.as_str());
    app.take(&thread, &body, &me(&headers), false).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn events(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<stonetread_agui::Sse, Failed> {
    let thread = ExecutionScope::from(thread.as_str());
    let at = match after(&query).or_else(|| stonetread_agui::last_event_id(&headers)) {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    let until_idle = query
        .get("until_idle")
        .is_some_and(|v| v == "1" || v == "true");
    let at = if until_idle { at.until_idle() } else { at };
    let subscription = app.pod().subscriptions.subscribe(&thread, at).await?;
    Ok(stonetread_agui::sse(subscription))
}

async fn history(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
) -> Result<Json<stonetread_agui::ThreadSnapshot>, Failed> {
    let thread = ExecutionScope::from(thread.as_str());
    Ok(Json(
        stonetread_agui::snapshot(app.store.as_ref(), &thread).await?,
    ))
}

async fn release(State(app): State<Arc<App>>, Path(thread): Path<String>) -> StatusCode {
    let thread = ExecutionScope::from(thread.as_str());
    let next = app
        .scenarios
        .lock()
        .unwrap()
        .get_mut(&thread)
        .and_then(|scenario| scenario.pauses.pop_front());
    match next {
        Some(pause) => {
            pause.release();
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

async fn takeover(State(app): State<Arc<App>>, Path(_thread): Path<String>) -> StatusCode {
    let from = app.current.load(Ordering::SeqCst);
    let to = (from + 1) % 2;
    let (dying, taker) = {
        let pods = app.pods.lock().unwrap();
        (Arc::clone(&pods[from]), Arc::clone(&pods[to]))
    };
    // The engine's write cycle has written what was streamed (20 ms); then it dies.
    tokio::time::sleep(Duration::from_millis(60)).await;
    dying.control.kill();
    app.clock.advance(Duration::from_secs(17));
    taker.control.tick_sweep().await;
    app.current.store(to, Ordering::SeqCst);
    // A standby for the next takeover, in the dead engine's place.
    let standby = app.start_pod(app.made.load(Ordering::SeqCst) + 100).await;
    app.pods.lock().unwrap()[from] = standby;
    StatusCode::NO_CONTENT
}

async fn shutdown(State(app): State<Arc<App>>) -> StatusCode {
    let from = app.current.load(Ordering::SeqCst);
    let to = (from + 1) % 2;
    let leaving = Arc::clone(&app.pods.lock().unwrap()[from]);
    // The other engine serves new requests from now on.
    app.current.store(to, Ordering::SeqCst);
    // What the facade's shutdown does: streams say why they close, the engine lets its runs go.
    leaving.subscriptions.close();
    leaving.engine.shutdown().await;
    leaving.tailer.close().await;
    let taker = Arc::clone(&app.pods.lock().unwrap()[to]);
    taker.control.tick_sweep().await;
    let standby = app.start_pod(app.made.load(Ordering::SeqCst) + 200).await;
    app.pods.lock().unwrap()[from] = standby;
    StatusCode::NO_CONTENT
}

async fn delete(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<StatusCode, Failed> {
    let thread = ExecutionScope::from(thread.as_str());
    // `?from=other`: the engine that does not serve the screens deletes it.
    let pod = if query.get("from").is_some_and(|from| from == "other") {
        let other = (app.current.load(Ordering::SeqCst) + 1) % 2;
        Arc::clone(&app.pods.lock().unwrap()[other])
    } else {
        app.pod()
    };
    pod.engine.delete_thread(&thread).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn prune(State(app): State<Arc<App>>) -> Result<StatusCode, Failed> {
    app.clock.advance(Duration::from_hours(25));
    let threads: Vec<ExecutionScope> = app.scenarios.lock().unwrap().keys().cloned().collect();
    for thread in threads {
        app.store
            .prune_events(&thread, Duration::from_hours(24), 100_000)
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn grants(
    State(app): State<Arc<App>>,
    Path(thread): Path<String>,
) -> Result<Json<serde_json::Value>, Failed> {
    let thread = stonetread_core::ThreadId::from(thread);
    let query = stonetread_core::GrantQuery::new().thread(&thread);
    let grants = app.pod().engine.grants(&query).await?;
    let shown: Vec<serde_json::Value> = grants
        .iter()
        .map(|grant| {
            json!({
                "key": grant.key,
                "agent": grant.agent.as_str(),
                "grantedBy": grant.granted_by.id(),
                "thread": grant.thread.as_ref().and_then(ExecutionScope::conversation_id),
            })
        })
        .collect();
    Ok(Json(json!(shown)))
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|port| port.parse().ok())
        .unwrap_or(0);
    let clock = ClockOffset::new();
    let store: Arc<dyn Store> = Arc::new(MemoryStore::with_clock(clock.clone()));
    let app = Arc::new(App {
        store,
        clock,
        model: ScriptedProvider::new(),
        resolver: Arc::new(Resolver),
        pods: Mutex::new(Vec::new()),
        current: AtomicUsize::new(0),
        scenarios: Mutex::new(HashMap::new()),
        made: AtomicUsize::new(0),
    });
    for index in 0..2 {
        let pod = app.start_pod(index).await;
        app.pods.lock().unwrap().push(pod);
    }
    let router = Router::new()
        .route("/scenarios/{name}", post(scenario))
        .route("/threads/{id}/runs", post(runs))
        .route("/threads/{id}/messages", post(messages))
        .route("/threads/{id}/events", get(events))
        .route("/threads/{id}", get(history))
        .route("/threads/{id}/release", post(release))
        .route("/control/takeover/{id}", post(takeover))
        .route("/control/prune", post(prune))
        .route("/control/grants/{id}", get(grants))
        .route("/control/shutdown", post(shutdown))
        .route("/control/delete/{id}", post(delete))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("the port is free");
    println!("listening on http://{}", listener.local_addr().unwrap());
    axum::serve(listener, router).await.unwrap();
}
