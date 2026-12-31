//! examples/server.md as tests, with the handler of
//! examples/client-tools.md (lines 56–94), the answer endpoint of
//! examples/skills-and-toolsets.md (lines 512–553), and the shutdown of examples/operations.md
//! (lines 189–196).
//!
//! - S0 (lines 31–111), the one-agent server, is `mod one_agent` verbatim (its `App`, `After`,
//!   `run` and `main` are its own). Its `main` is not run; `one_agent::router` repeats its route
//!   table (lines 98–101), and the test server mounts it under `/one`.
//! - S1 (lines 141–325) sits at the root verbatim. Its `main` is not run: it needs MySQL, Qwen
//!   Cloud and port 8080. `start` below makes the same server: the page's gate (lines 293–301)
//!   and route table (lines 305–312) are repeated from `main`, which cannot be called.
//! - The page names the application's types without importing them: the `use app::{..}` line
//!   below, and `use super::{ApiError, Db, User};` in `one_agent`, are added.
//!
//! Lint allowances for the page's code: `dead_code` (`main`), `clippy::items_after_statements`;
//! for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty`.

#![allow(
    dead_code,
    clippy::items_after_statements,
    clippy::unwrap_used,
    clippy::assert_is_empty
)]

mod app;
mod support;

// Added: the application's types, which the page assumes.
use app::{ApiError, Db, Feed, Instances, User};

// ---- S1, examples/server.md lines 141–325 ----

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use stonetread::agui::{self, RunAgentInput};
use stonetread::prelude::*;
use stonetread::{
    ErrorCode, Outcome, PendingQuestion, Received, Remember, RunStatus, Subscribe, ToolCall,
    shutdown_signal, store::MysqlStore,
};

#[rustfmt::skip] // added: the page's lines stay as written
#[derive(Clone)]
struct App {
    runtime: Runtime, // 값싸게 복제되는 핸들이다
    db: Db,
}

#[rustfmt::skip] // added: the page's lines stay as written
#[derive(serde::Deserialize)]
struct After {
    after: Option<u64>, // 클라이언트가 적용한 마지막 순번
}

/// 요청을 받는다. 답할 수 없는 사람의 답이 들어 있으면 `ANSWER_NOT_ALLOWED`, 기억을 내놓지 않은 질문에
/// "계속"이나 "항상"으로 답했으면 `REMEMBER_NOT_OFFERED`가 오고, 요청의 것은 메시지까지 아무것도 저장되지 않는다.
/// 승인은 기본으로 물은 run을 시킨 사람이나 toolset 계정의 주인이 한다.
#[rustfmt::skip] // added: the page's lines stay as written
async fn receive(app: &App, thread: &ThreadId, request: &RunAgentInput, me: &User) -> Result<Received, ApiError> {
    match app.runtime.receive(thread, request, &me.author()).await {
        Ok(received) => Ok(received),
        Err(e) if matches!(e.code(), ErrorCode::AnswerNotAllowed) => {
            Err(ApiError::Forbidden("이 질문에 답할 수 없습니다"))
        }
        Err(e) if matches!(e.code(), ErrorCode::RememberNotOffered) => {
            Err(ApiError::BadRequest("이 질문은 기억하게 답할 수 없습니다"))
        }
        Err(e) => Err(e.into()),
    }
}

/// 메시지를 받고, 답할 agent의 run을 시작하고, 이어지는 이벤트를 준다.
/// 본문은 `agui::Input`으로 읽는다. 그냥 serde인 `Json`은 클라이언트가 보내는 본문 가운데
/// 라이브러리가 받는 것(`forwardedProps: null`이 적힌 것, `Content-Type`이 없는 것)을 받지 않는다.
#[rustfmt::skip] // added: the page's lines stay as written
async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;

    // 요청을 통째로 받는다. 질문의 답, 클라이언트 도구의 결과, 새 메시지를 저장하고,
    // 답과 결과로 이어 갈 run은 줄에 세운다. 어느 agent가 답할지는 정하지 않는다.
    // me.author()는 서버가 확인한 사람이다. id와 이름을 함께 갖고, 메시지에 그대로 저장된다.
    let received = receive(&app, &thread, &request, &me).await?;

    // 사람의 새 메시지에 누가 답할지는 앱이 정한다. run에는 메시지를 주지 않으므로 requested_by를 준다.
    for agent in app.db.responders(&thread, &received.messages).await? {
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(received.client_tools.clone())
                .requested_by(me.author()))
            .await?;
    }

    // 클라이언트가 가진 위치에서 시작해, 이 요청이 일으킨 일이 끝날 때까지의 이벤트.
    // 위치를 보내지 않았으면 join으로 지금 상태 전체부터 준다. 연결이 끊겨도 run은 계속된다.
    let at = match q.after {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
}

/// run이 도는 중에 사람이 보낸 메시지와 질문의 답을 받는다. SSE는 없다.
#[rustfmt::skip] // added: the page's lines stay as written
async fn post_message(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<StatusCode, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let received = receive(&app, &thread, &request, &me).await?;
    // received.answers: 질문의 답으로 읽은 메시지. 물은 agent에게 이미 갔다.
    // received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in app.db.responders(&thread, &received.messages).await? {
        // 같은 사람이 시킨 그 agent의 run이 돌고 있으면, 이 run은 그 run의 다음 단계에 합쳐진다.
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(received.client_tools.clone())
                .requested_by(me.author()))
            .await?;
    }
    Ok(StatusCode::ACCEPTED) // 뒤의 일은 이 화면에 이미 열린 스트림으로 온다
}

/// thread에 붙는다. 다른 화면이 시작한 run도 여기로 온다.
#[rustfmt::skip] // added: the page's lines stay as written
async fn events(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    headers: HeaderMap,
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;
    // ?after=가 없으면, 브라우저의 EventSource가 다시 붙을 때 싣는 Last-Event-ID를 위치로 읽는다.
    let at = match q.after.or_else(|| agui::last_event_id(&headers)) {
        Some(seq) => Subscribe::after(seq), // 끊겼다 돌아왔다
        None => Subscribe::join(),          // 처음 붙는다
    };
    // until_idle을 붙이지 않는다. 열어 두어야 다른 화면이 나중에 시작한 run도 받는다.
    Ok(agui::sse(app.runtime.subscribe(&thread, at).await?))
}

/// 화면을 처음 열 때 읽는 것.
#[rustfmt::skip] // added: the page's lines stay as written
async fn history(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
) -> Result<Json<agui::ThreadSnapshot>, ApiError> {
    app.db.require_member(&thread, &me).await?;
    Ok(Json(app.runtime.snapshot(&thread).await?))
}

#[rustfmt::skip] // added: the page's lines stay as written
async fn stop(State(app): State<App>, me: User, Path(thread): Path<ThreadId>) -> Result<(), ApiError> {
    app.db.require_member(&thread, &me).await?;
    app.runtime.cancel_thread(&thread).await?;
    Ok(())
}

/// run 하나의 지금 상태. run id만 가진 쪽(다시 연 페이지, 다른 pod의 일)이 읽는다.
#[rustfmt::skip] // added: the page's lines stay as written
async fn run_status(
    State(app): State<App>,
    me: User,
    Path((thread, run_id)): Path<(ThreadId, RunId)>,
) -> Result<Json<RunStatus>, ApiError> {
    app.db.require_member(&thread, &me).await?;
    // 이 프로세스가 시작하지 않은 run도 store에서 읽는다. 없는 run은 RUN_NOT_FOUND(404)다.
    let run = app.runtime.run_handle(&RunRef::new(thread, run_id)).await?;
    // run.status는 방금 조회한 상태다. 완료 결과는 run.wait()로 받는다.
    Ok(Json(run.status))
}

#[rustfmt::skip] // added: the page's lines stay as written
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = Db::connect(&std::env::var("DATABASE_URL")?).await?;
    let gate_db = db.clone();
    // connect는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
    let store = MysqlStore::connect(&std::env::var("DATABASE_URL")?).await?;
    store.migrate().await?;
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(qwen_cloud()?)
        .agent_resolver(Instances::new(db.clone())) // 앱이 run마다 agent를 조립한다
        .observer("feed", Feed::new(db.clone()))    // observer는 이름으로 등록한다
        .data(db.clone())
        // 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
        .gate(move |_call: ToolCall, cx: ToolContext| {
            let db = gate_db.clone();
            async move {
                match (cx.conversation_id(), cx.requested_by()) {
                    (Some(thread), Some(who)) if db.is_member(thread, who).await => PermissionDecision::Open,
                    _ => PermissionDecision::deny("이 thread의 참여자가 시킨 일이 아니다"),
                }
            }
        })
        .build()
        .await?;

    let router = Router::new()
        .route("/threads/{thread}", get(history))
        .route("/threads/{thread}/runs", post(run))
        .route("/threads/{thread}/runs/{run}", get(run_status))
        .route("/threads/{thread}/messages", post(post_message))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/stop", post(stop))
        .with_state(App { runtime: runtime.clone(), db });

    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            // prelude의 stonetread::shutdown_signal(). SIGTERM이나 Ctrl-C가 오면 끝난다. 앱이 따로 쓰지 않는다.
            shutdown_signal().await;
            // HTTP 서버가 멈추기 전에 부른다. 이 pod의 구독을 먼저 끝내서 열린 SSE 응답을 닫고,
            // 돌리던 run을 내려놓는다(다른 pod가 바로 가져간다).
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}

// ---- S0, examples/server.md lines 31–111: the one-agent server ----

#[rustfmt::skip]
mod one_agent {
    // Added: the application's types, which the page assumes.
    use super::{ApiError, Db, User};

    use axum::extract::{Path, Query, State};
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::Router;
    use stonetread::agui;
    use stonetread::prelude::*;
    use stonetread::{shutdown_signal, store::MysqlStore};

    #[derive(Clone)]
    struct App {
        runtime: Runtime, // 값싸게 복제되는 핸들이다
        db: Db,
    }

    #[derive(serde::Deserialize)]
    struct After {
        after: Option<u64>, // 클라이언트가 적용한 마지막 순번
    }

    /// 요청을 받고, assistant의 run을 시작하고, 이어지는 이벤트를 준다.
    async fn run(
        State(app): State<App>,
        me: User,
        Path(thread): Path<ThreadId>,
        Query(q): Query<After>,
        agui::Input(request): agui::Input,
    ) -> Result<agui::Sse, ApiError> {
        app.db.require_member(&thread, &me).await?;
        let events = app.runtime.respond(&thread, "assistant", &request, &me.author(), q.after).await?;
        Ok(agui::sse(events))
    }

    /// run이 도는 중에 온 메시지와 답을 받는다. 스트림을 주지 않으므로 respond가 아니라 둘을 부른다.
    async fn post_message(
        State(app): State<App>,
        me: User,
        Path(thread): Path<ThreadId>,
        agui::Input(request): agui::Input,
    ) -> Result<StatusCode, ApiError> {
        app.db.require_member(&thread, &me).await?;
        let received = app.runtime.receive(&thread, &request, &me.author()).await?;
        if !received.messages.is_empty() {
            app.runtime
                .run(RunRequest::new(&thread, "assistant")
                    .client_tools(received.client_tools)
                    .requested_by(me.author()))
                .await?;
        }
        Ok(StatusCode::ACCEPTED)
    }

    #[tokio::main]
    async fn main() -> anyhow::Result<()> {
        let db = Db::connect(&std::env::var("DATABASE_URL")?).await?;
        let store = MysqlStore::connect(&std::env::var("DATABASE_URL")?).await?;
        store.migrate().await?;
        let agent = Agent::builder("assistant")
            .model("qwen3.7-plus")
            .instructions("너는 짧고 정확하게 답하는 조수다.")
            .build()?;
        let runtime = Runtime::builder()
            .store(store)
            .model_provider(qwen_cloud()?)
            .agent(agent)
            .build()
            .await?;

        // events, history, stop, run_status는 agent를 고르지 않으므로 아래 서버의 것을 그대로 붙인다.
        let router = Router::new()
            .route("/threads/{thread}/runs", post(run))
            .route("/threads/{thread}/messages", post(post_message))
            .with_state(App { runtime: runtime.clone(), db });

        let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                shutdown_signal().await;
                runtime.shutdown().await;
            })
            .await?;
        Ok(())
    }

    /// The page's route table of `main` (lines 98–101), which cannot be called (MySQL, Qwen
    /// Cloud, port 8080), for the test server.
    pub(super) fn router(runtime: &Runtime, db: &Db) -> Router {
        Router::new()
            .route("/threads/{thread}/runs", post(run))
            .route("/threads/{thread}/messages", post(post_message))
            .with_state(App { runtime: runtime.clone(), db: db.clone() })
    }
}

// ---- C1, examples/client-tools.md lines 56–94 ----

#[rustfmt::skip]
mod client_tools {
    use super::*;

    /// The page's handler on a route of the test server (it is private to this module).
    pub(super) fn route() -> axum::routing::MethodRouter<App> {
        post(run)
    }

    /// 브라우저가 실행하는 도구 가운데 이 앱이 받는 것.
    const SCREEN_TOOLS: [&str; 2] = ["open_page", "show_message"];

    async fn run(
        State(app): State<App>,
        me: User,
        Path(thread): Path<ThreadId>,
        Query(q): Query<After>,
        agui::Input(request): agui::Input, // 본문은 HTTP 서버에 붙이기처럼 agui::Input으로 읽는다
    ) -> Result<agui::Sse, ApiError> {
        app.db.require_member(&thread, &me).await?;

        // 질문의 답, 브라우저가 실행한 도구의 결과, 새 메시지를 함께 받는다.
        // 결과가 있으면 그 도구를 부른 agent의 run이 줄에 선다(received.continued).
        // 답할 수 없는 사람의 답이면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400이다(HTTP 서버에 붙이기의 receive).
        let received = receive(&app, &thread, &request, &me).await?;

        // 화면을 움직이는 도구는 budeul과 둘이 하는 thread에만 준다(규칙 10).
        let client_tools: Vec<agui::Tool> = if app.db.is_assistant_thread(&thread, &me).await? {
            received.client_tools.iter().filter(|t| SCREEN_TOOLS.contains(&t.name.as_str())).cloned().collect()
        } else {
            Vec::new()
        };

        for agent in app.db.responders(&thread, &received.messages).await? {
            app.runtime
                .run(RunRequest::new(&thread, agent)
                    .client_tools(client_tools.clone())
                    .requested_by(me.author()))
                .await?;
        }

        // 클라이언트가 가진 위치에서 시작한다. 위치가 없으면 join이다.
        let at = match q.after {
            Some(seq) => Subscribe::after(seq),
            None => Subscribe::join(),
        };
        Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
    }
}

// ---- K5, examples/skills-and-toolsets.md lines 512–553 ----

#[rustfmt::skip]
mod answer_endpoint {
    use super::*;

    /// The page's handler on a route of the test server (it is private to this module).
    pub(super) fn route() -> axum::routing::MethodRouter<App> {
        post(answer)
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Choice {
        Once,   // 한 번
        Thread, // 이 thread에서 계속
        Always, // 항상
        Reject,
    }

    #[derive(serde::Deserialize)]
    struct AnswerBody {
        choice: Choice,
        reason: Option<String>,
    }

    /// 질문 하나에 답한다. 피드와 thread의 승인 카드가 부른다.
    async fn answer(
        State(app): State<App>,
        me: User,
        Path((thread, question_id)): Path<(ThreadId, String)>,
        Json(body): Json<AnswerBody>,
    ) -> Result<Json<RunId>, ApiError> {
        app.db.require_member(&thread, &me).await?;
        let answer = match body.choice {
            Choice::Once => Answer::approve(&question_id),
            Choice::Thread => Answer::approve(&question_id).remember(Remember::Thread),
            Choice::Always => Answer::approve(&question_id).remember(Remember::Always),
            Choice::Reject => Answer::reject(&question_id).reason(body.reason.unwrap_or_default()),
        };
        // 답해도 되는 사람인지는 runtime이 본다. toolset에 적은 계정의 주인(지영)만 승인할 수 있다.
        // 답을 받아 일을 이어 가는 노트봇의 run도 민수가 요청한 것이다.
        match app.runtime.answer(&thread, [answer], &me.author()).await {
            Ok(continued_run) => Ok(Json(continued_run.run_id)),
            Err(e) if matches!(e.code(), ErrorCode::AnswerNotAllowed) => {
                Err(ApiError::Forbidden("이 계정의 주인만 답할 수 있습니다"))
            }
            Err(e) => Err(e.into()),
        }
    }

    // 라우터에
    // .route("/threads/{thread}/questions/{question}/answer", post(answer))
}

// ---- O2, examples/operations.md lines 189–196: the server's shutdown, as a helper ----

#[rustfmt::skip]
async fn operations_block_2(
    listener: tokio::net::TcpListener,
    router: Router,
    runtime: Runtime,
) -> anyhow::Result<()> {
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            stonetread::shutdown_signal().await; // SIGTERM(Kubernetes가 보낸다)이나 Ctrl-C가 오면 끝난다
            // HTTP 서버가 멈추기 전에 부른다. 이 pod의 구독이 끝나서 HTTP 서버가 기다릴 스트림이
            // 없어진다. 끊긴 화면은 after로 다른 pod에 다시 붙는다.
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}

// ---- the test server ----

use std::time::Duration;

use axum::Extension;
use serde_json::{Value, json};
use stonetread::Store;
use stonetread::agui::{Event, InputLimit, StreamCheck};
use stonetread::testing::{Pause, Reply, ScriptedProvider, ScriptedToolset};
use support::sse::{SseFrame, SseReader, type_of};
use support::within;

/// The page's server on a free port, on a `MemoryStore` Runtime with a scripted model.
struct Server {
    base: String,
    runtime: Runtime,
    db: Db,
    /// The store, when it is a `MemoryStore` the test reads.
    store: MemoryStore,
    model: ScriptedProvider,
    mailer: app::Mailer,
    notion: ScriptedToolset,
    client: reqwest::Client,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

/// Project p1 with the instances AA, 검색봇 and budeul; thread t1 of 민수 (user:1) and AA;
/// thread t2 of 민수, 지영 (user:2), AA and 검색봇; thread t3 of 민수 and budeul.
async fn the_app() -> Db {
    let db = Db::memory();
    db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
        .await;
    db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
        .await;
    db.add_instance("search", "검색봇", "scripted:search", "찾아서 보여 준다.")
        .await;
    db.add_instance("budeul", "budeul", "scripted:budeul", "화면을 움직인다.")
        .await;
    db.add_thread("t1", "p1", ["user:1", "instance:aa"]).await;
    db.add_thread(
        "t2",
        "p1",
        ["user:1", "user:2", "instance:aa", "instance:search"],
    )
    .await;
    db.add_thread("t3", "p1", ["user:1", "instance:budeul"])
        .await;
    db
}

/// Jiyoung's (user:2) Notion account.
fn the_notion() -> ScriptedToolset {
    ScriptedToolset::new("notion")
        .tool("create_page", "Notion에 페이지를 만든다")
        .returns(
            "create_page",
            json!({ "url": "https://notion.example/p/1" }),
        )
        .account("jiyoung@example.com")
        .account_owner(Author::user("2"))
}

/// The Runtime of the page's `main` (lines 286–303) on `store` and `model`: the resolver, the
/// feed, the data and the application's gate, repeated here since `main` cannot be called.
/// Besides the instances, two fixed agents the tests need: `mailer` (tools.md's `send_mail`,
/// model script `m`) and `notes` (the Notion toolset, script `n`).
async fn the_runtime(
    store: impl Store + Clone,
    model: &ScriptedProvider,
    db: &Db,
    mailer: &app::Mailer,
    notion: &ScriptedToolset,
    shutdown_timeout: Duration,
) -> Runtime {
    let gate_db = db.clone();
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(
            Agent::builder("mailer")
                .model("scripted:m")
                .tool(app::send_mail)
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("notes")
                .model("scripted:n")
                .toolset(notion.clone())
                .build()
                .unwrap(),
        )
        // S0's one agent, scripted as `one`; `deploy` asks for approval.
        .agent(
            Agent::builder("assistant")
                .model("scripted:one")
                .tool(support::approval_tool("deploy"))
                .build()
                .unwrap(),
        )
        .agent_resolver(Instances::new(db.clone()))
        .observer("feed", Feed::new(db.clone()))
        .data(db.clone())
        .data(mailer.clone())
        .gate(move |_call: ToolCall, cx: ToolContext| {
            let db = gate_db.clone();
            async move {
                match (cx.conversation_id(), cx.requested_by()) {
                    (Some(thread), Some(who)) if db.is_member(thread, who).await => {
                        PermissionDecision::Open
                    }
                    _ => PermissionDecision::deny("이 thread의 참여자가 시킨 일이 아니다"),
                }
            }
        })
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(2),
            shutdown_timeout,
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await
        .unwrap()
}

/// The page's route table (lines 305–312), with the other pages' handlers and a route whose
/// `Input` limit is 1 MiB.
fn the_router(runtime: &Runtime, db: &Db) -> Router {
    Router::new()
        .route("/threads/{thread}", get(history))
        .route("/threads/{thread}/runs", post(run))
        .route("/threads/{thread}/runs/{run}", get(run_status))
        .route("/threads/{thread}/messages", post(post_message))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/stop", post(stop))
        .route("/client/threads/{thread}/runs", client_tools::route())
        .route(
            "/threads/{thread}/questions/{question}/answer",
            answer_endpoint::route(),
        )
        .route(
            "/small/threads/{thread}/runs",
            post(run).layer(Extension(InputLimit::mib(1))),
        )
        .with_state(App {
            runtime: runtime.clone(),
            db: db.clone(),
        })
        // The one-agent server of S0, under a path of its own: its state is its own `App`.
        .nest("/one", one_agent::router(runtime, db))
}

impl Server {
    async fn start(model: ScriptedProvider) -> Self {
        Self::start_with(model, MemoryStore::new(), Duration::from_secs(20)).await
    }

    async fn start_with(
        model: ScriptedProvider,
        store: MemoryStore,
        shutdown_timeout: Duration,
    ) -> Self {
        let db = the_app().await;
        Self::start_on(model, store.clone(), store, db, shutdown_timeout).await
    }

    /// A server on `store`; `memory` is what the test reads as `server.store`.
    async fn start_on(
        model: ScriptedProvider,
        store: impl Store + Clone,
        memory: MemoryStore,
        db: Db,
        shutdown_timeout: Duration,
    ) -> Self {
        let (mailer, notion) = (app::Mailer::fake(), the_notion());
        let runtime = the_runtime(store, &model, &db, &mailer, &notion, shutdown_timeout).await;
        let router = the_router(&runtime, &db);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        app::listen_for_sigterm();
        // The page's shutdown pattern (server.md lines 315–323; operations.md lines 189–196), as
        // written: `app::stop_server` sends this process the SIGTERM it waits for.
        let task = tokio::spawn(operations_block_2(listener, router, runtime.clone()));
        Self {
            base,
            runtime,
            db,
            store: memory,
            model,
            mailer,
            notion,
            client: reqwest::Client::new(),
            task,
        }
    }

    fn post(&self, path: &str, user: &str, body: &Value) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .header("x-user", user)
            .header("content-type", "application/json")
            .body(body.to_string())
    }

    fn get(&self, path: &str, user: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base))
            .header("x-user", user)
    }

    /// The end of the test: SIGTERM, then the server stops promptly.
    async fn stop(self) {
        app::stop_server(vec![self.task.abort_handle()]).await;
        within("the server to stop", self.task)
            .await
            .unwrap()
            .unwrap();
        self.model.assert_done();
    }
}

/// A run request body: the messages the client holds, and its `resume` entries.
#[allow(clippy::needless_pass_by_value)]
fn body(thread: &str, messages: Value, resume: Value) -> Value {
    json!({
        "threadId": thread, "runId": "client-run", "state": {}, "messages": messages,
        "tools": [], "context": [], "forwardedProps": {}, "resume": resume,
    })
}

fn user_message(id: &str, text: &str) -> Value {
    json!({ "id": id, "role": "user", "content": text })
}

/// Every frame of an SSE response, checked as both sides of the protocol check it.
async fn frames(response: reqwest::Response) -> Vec<SseFrame> {
    assert_eq!(response.status(), 200, "{response:?}");
    let frames = within("the SSE response to end", SseReader::new(response).all()).await;
    let mut check = StreamCheck::new(&[]);
    for (_, event) in &frames {
        check.observe(event).unwrap();
    }
    check.finish(false).unwrap();
    frames
}

/// The frames of an open `/events` response (the page's handler keeps it open, D2) until `stop`
/// says so; the response is then dropped, as a screen that leaves drops it.
async fn open_frames(
    response: reqwest::Response,
    stop: impl Fn(&[SseFrame]) -> bool + Send + 'static,
) -> Vec<SseFrame> {
    assert_eq!(response.status(), 200, "{response:?}");
    open_frames_from(SseReader::new(response), Vec::new(), stop).await
}

/// `open_frames` on a reader that has already given `frames`.
async fn open_frames_from(
    mut reader: SseReader,
    frames: Vec<SseFrame>,
    stop: impl Fn(&[SseFrame]) -> bool + Send + 'static,
) -> Vec<SseFrame> {
    let frames = within("the frames on the open stream", async move {
        let mut frames = frames;
        while !stop(&frames) {
            frames.push(
                reader
                    .next()
                    .await
                    .expect("the open /events response ended"),
            );
        }
        frames
    })
    .await;
    let mut check = StreamCheck::new(&[]);
    for (_, event) in &frames {
        check.observe(event).unwrap();
    }
    frames
}

/// The first frame of an SSE response, and the reader for the rest. A subscription's first frame
/// comes once its start position is taken: a test that needs a screen to be in place before the
/// run goes on waits for it.
async fn first_frame(response: reqwest::Response) -> (SseReader, SseFrame) {
    assert_eq!(response.status(), 200, "{response:?}");
    let mut reader = SseReader::new(response);
    let first = within("the stream's first frame", reader.next())
        .await
        .expect("the stream ended before its first frame");
    (reader, first)
}

/// Stops when `n` stored runs have finished: a `RUN_FINISHED` of a stored run, not of the
/// wrapping run a catch-up or a news frame gets (their wire-only ids hold a space, output.md).
fn finished(n: usize) -> impl Fn(&[SseFrame]) -> bool + Send + 'static {
    move |frames| {
        frames
            .iter()
            .filter(|(_, event)| {
                let value = serde_json::to_value(event).unwrap();
                value["type"] == "RUN_FINISHED"
                    && value["runId"]
                        .as_str()
                        .is_some_and(|run| !run.contains(' '))
            })
            .count()
            >= n
    }
}

/// Stops at the frame whose id is `last`.
fn up_to(last: u64) -> impl Fn(&[SseFrame]) -> bool + Send + 'static {
    move |frames| frames.last().is_some_and(|(id, _)| *id == Some(last))
}

/// The thread's messages as a client holds them (AG-UI messages, from the page's `GET
/// /threads/{id}`).
async fn held_messages(server: &Server, thread: &str) -> Vec<stonetread::agui::Message> {
    let snapshot: Value = server
        .get(&format!("/threads/{thread}"), "user:1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    serde_json::from_value(snapshot["messages"].clone()).unwrap()
}

fn types(frames: &[SseFrame]) -> Vec<String> {
    frames.iter().map(|(_, event)| type_of(event)).collect()
}

/// The assistants' text as the screen shows it (live, or from a catch-up's snapshot).
fn text_of(frames: &[SseFrame]) -> String {
    support::sse::shown_text(frames.iter().map(|(_, event)| event))
}

#[tokio::test]
async fn post_runs_streams_the_new_message_and_the_run_until_idle() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("안녕하세요, 민수 님.")).await;
    let response = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "안녕")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    let frames = frames(response).await;
    let types = types(&frames);
    // A `join` catch-up first (an empty thread: its snapshot), then the stored events.
    assert_eq!(frames[0].0, None, "a catch-up frame has no id");
    assert!(types.iter().any(|t| t == "RUN_STARTED"));
    assert_eq!(types.last().map(String::as_str), Some("RUN_FINISHED"));
    assert!(text_of(&frames).contains("안녕하세요, 민수 님."));
    server.stop().await;
}

/// The example uses `responders` and the run handler for a conversation with one person and
/// one instance. Replaying a request returns a stream without adding a message or run.
#[tokio::test]
async fn the_same_request_sent_twice_is_answered_once() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("안녕하세요, 민수 님.")).await;
    let request = body("t1", json!([user_message("u1", "안녕")]), json!([]));
    let first = frames(
        server
            .post("/threads/t1/runs", "user:1", &request)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(text_of(&first).contains("안녕하세요, 민수 님."));
    let again = frames(
        server
            .post("/threads/t1/runs", "user:1", &request)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(!again.is_empty());
    assert_eq!(
        support::runs(&server.store, &ThreadId::from("t1"))
            .await
            .len(),
        1
    );
    assert_eq!(server.model.requests().len(), 1, "answered once");
    server.stop().await;
}

#[tokio::test]
async fn post_runs_with_after_starts_after_that_event() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new()
            .then_text("첫 답")
            .then_text("둘째 답"),
    )
    .await;
    let first = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "하나")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    let first = frames(first).await;
    let last_id = first.iter().filter_map(|(id, _)| *id).max().unwrap();
    // What the client holds at `last_id`: the conversation as `GET /threads/{id}` gives it.
    let history = held_messages(&server, "t1").await;

    let second = server
        .post(
            &format!("/threads/t1/runs?after={last_id}"),
            "user:1",
            &body(
                "t1",
                json!([user_message("u1", "하나"), user_message("u2", "둘")]),
                json!([]),
            ),
        )
        .send()
        .await
        .unwrap();
    let second = within("the second response", SseReader::new(second).all()).await;
    // The stream after `last_id` is a valid continuation of what the client held.
    let mut check = StreamCheck::new(&history);
    for (_, event) in &second {
        check.observe(event).unwrap();
    }
    check.finish(false).unwrap();
    // No catch-up: every frame is a stored event after `last_id`, the first the wrapping run of
    // the new message.
    assert!(
        second
            .iter()
            .all(|(id, _)| id.is_some_and(|id| id > last_id)),
        "{second:?}"
    );
    assert_eq!(type_of(&second[0].1), "RUN_STARTED");
    assert!(text_of(&second).contains("둘째 답"));
    assert!(!text_of(&second).contains("첫 답"));
    server.stop().await;
}

#[tokio::test]
async fn get_events_joins_and_sees_another_screens_run() {
    let _turn = support::server_turn().await;
    let pause = Pause::new();
    let server = Server::start(
        ScriptedProvider::new()
            .then(Reply::text("다른 화면에서 시킨 답").pause_after(0, pause.clone())),
    )
    .await;
    // Screen 1 starts a run, held at the model.
    let screen_1 = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "해 줘")]), json!([])),
        )
        .send();
    let screen_1 = tokio::spawn(screen_1);
    within("the model", pause.entered()).await;
    // Screen 2 joins the thread.
    let screen_2 = server
        .get("/threads/t1/events", "user:1")
        .send()
        .await
        .unwrap();
    pause.release();
    let joined = open_frames(screen_2, finished(1)).await;
    assert!(text_of(&joined).contains("다른 화면에서 시킨 답"));
    assert_eq!(
        types(&joined).last().map(String::as_str),
        Some("RUN_FINISHED")
    );
    frames(screen_1.await.unwrap().unwrap()).await;
    server.stop().await;
}

#[tokio::test]
async fn post_messages_returns_202_and_the_open_stream_carries_the_rest() {
    let _turn = support::server_turn().await;
    let (step_1, step_2) = (Pause::new(), Pause::new());
    let server = Server::start(
        ScriptedProvider::new()
            .then(
                Reply::call("memory_read", json!({ "path": "budget.md" }))
                    .pause_after(0, step_1.clone()),
            )
            .then(Reply::text("작년 것도 찾았습니다").pause_after(0, step_2.clone())),
    )
    .await;
    let running = tokio::spawn(
        server
            .post(
                "/threads/t1/runs",
                "user:1",
                &body("t1", json!([user_message("u1", "올해 예산")]), json!([])),
            )
            .send(),
    );
    within("step 1", step_1.entered()).await;
    let watching = server
        .get("/threads/t1/events", "user:1")
        .send()
        .await
        .unwrap();

    let accepted = server
        .post(
            "/threads/t1/messages",
            "user:1",
            &body(
                "t1",
                json!([
                    user_message("u1", "올해 예산"),
                    user_message("u2", "작년 것도")
                ]),
                json!([]),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 202);
    step_1.release();
    within("step 2", step_2.entered()).await;
    let merged = support::runs(&server.store, &ThreadId::from("t1")).await;
    assert!(
        merged.iter().any(|run| run.status == RunStatus::Merged),
        "{merged:?}"
    );
    step_2.release();

    let seen = open_frames(watching, finished(1)).await;
    assert!(
        seen.iter().any(|(_, event)| matches!(event, Event::Custom(custom) if custom.name == "stonetread.message")),
        "{:?}",
        types(&seen)
    );
    assert!(text_of(&seen).contains("작년 것도 찾았습니다"));
    frames(running.await.unwrap().unwrap()).await;
    server.stop().await;
}

/// A run of `mailer` for user:1 that asks for approval of `send_mail`, interrupted; its question.
async fn approval_asked(server: &Server, thread: &str) -> PendingQuestion {
    let result = server
        .runtime
        .run(
            RunRequest::new(ThreadId::from(thread), "mailer")
                .message(Message::user("보내 줘").author("user:1")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("interrupted: {:?}", result.outcome);
    };
    asks[0].clone()
}

fn send_mail_call() -> Reply {
    Reply::call(
        "send_mail",
        json!({ "to": "team@example.com", "subject": "취소", "body": "..." }),
    )
}

#[allow(clippy::needless_pass_by_value)]
fn resume(question: &PendingQuestion, payload: Value) -> Value {
    json!([{ "interruptId": question.id.as_str(), "status": "resolved", "payload": payload }])
}

#[tokio::test]
async fn a_resume_answer_by_someone_who_may_not_is_403_and_stores_nothing() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().script("m", [send_mail_call()])).await;
    let ask = approval_asked(&server, "t2").await;
    let t2 = ThreadId::from("t2");
    let before = server.runtime.stored_messages(&t2).await.unwrap().len();

    // 지영 (user:2) is a member of t2 but did not ask for the run.
    let refused = server
        .post(
            "/threads/t2/runs",
            "user:2",
            &body(
                "t2",
                json!([user_message("u-2", "내가 승인할게")]),
                resume(&ask, json!({ "approved": true })),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        server.runtime.stored_messages(&t2).await.unwrap().len(),
        before
    );
    assert_eq!(
        server
            .runtime
            .snapshot(&t2)
            .await
            .unwrap()
            .pending_questions
            .len(),
        1
    );
    assert!(server.mailer.sent().is_empty());
    server.stop().await;
}

#[tokio::test]
async fn remember_on_a_question_that_offered_none_is_400() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().script("m", [send_mail_call()])).await;
    let ask = approval_asked(&server, "t1").await;
    let refused = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body(
                "t1",
                json!([]),
                resume(&ask, json!({ "approved": true, "remember": "thread" })),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    assert_eq!(
        server
            .runtime
            .snapshot(&ThreadId::from("t1"))
            .await
            .unwrap()
            .pending_questions
            .len(),
        1
    );
    server.stop().await;
}

#[tokio::test]
async fn a_resume_answer_and_a_new_message_in_one_request_are_both_kept() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new()
            .script("m", [send_mail_call(), Reply::text("보냈습니다")])
            .then_text("천만에요"),
    )
    .await;
    let ask = approval_asked(&server, "t1").await;
    let response = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body(
                "t1",
                json!([user_message("u-thanks", "고마워")]),
                resume(&ask, json!({ "approved": true })),
            ),
        )
        .send()
        .await
        .unwrap();
    let frames = frames(response).await;
    assert!(text_of(&frames).contains("보냈습니다"), "the carrier ran");
    assert!(
        text_of(&frames).contains("천만에요"),
        "AA answered the new message"
    );
    assert_eq!(server.mailer.sent().len(), 1);
    let stored = server
        .runtime
        .stored_messages(&ThreadId::from("t1"))
        .await
        .unwrap();
    assert!(
        stored
            .iter()
            .any(|m| m.id == "u-thanks" && m.author.as_ref().map(Author::id) == Some("user:1"))
    );
    server.stop().await;
}

#[tokio::test]
async fn a_closed_question_in_resume_is_skipped_and_the_rest_kept() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new().script("m", [send_mail_call(), Reply::text("보냈습니다")]),
    )
    .await;
    let ask = approval_asked(&server, "t1").await;
    let t1 = ThreadId::from("t1");
    server
        .runtime
        .answer(&t1, [Answer::approve(&ask.id)], &Author::user("1"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();

    // The page's `receive`, as both run routes call it.
    let app = App {
        runtime: server.runtime.clone(),
        db: server.db.clone(),
    };
    let me = User {
        id: "user:1".into(),
        name: Some("민수".into()),
    };
    let request = stonetread::agui::decode(
        body(
            "t1",
            json!([user_message("u-late", "그리고 이것도")]),
            resume(&ask, json!({ "approved": true })),
        )
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let received = receive(&app, &t1, &request, &me).await.unwrap();
    assert_eq!(received.skipped_answers, std::slice::from_ref(&ask.id));
    assert_eq!(received.messages.len(), 1);
    assert_eq!(
        received.messages[0]
            .author
            .as_ref()
            .and_then(Author::display_name),
        Some("민수")
    );
    assert!(received.continued.is_empty());
    server.stop().await;
}

#[tokio::test]
async fn get_thread_returns_the_snapshot_as_json() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().script("m", [send_mail_call()])).await;
    approval_asked(&server, "t1").await;
    let response = server.get("/threads/t1", "user:1").send().await.unwrap();
    assert_eq!(response.status(), 200);
    let snapshot: Value = response.json().await.unwrap();
    let messages = snapshot["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "보내 줘");
    assert!(
        messages.iter().any(|m| m["role"] == "assistant"),
        "{snapshot}"
    );
    // camelCase, as AG-UI's own JSON is: the top level and a pending question.
    let keys: Vec<&str> = snapshot
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(
        keys.iter()
            .all(|key| ["threadId", "messages", "pendingQuestions", "state"].contains(key)),
        "{keys:?}"
    );
    assert_eq!(snapshot["threadId"], "t1");
    let pending = snapshot["pendingQuestions"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "{snapshot}");
    for key in ["requestedBy", "runId", "toolCallId", "gatesCall"] {
        assert!(pending[0].get(key).is_some(), "{key} in {}", pending[0]);
    }
    assert!(
        pending[0]
            .as_object()
            .unwrap()
            .keys()
            .all(|key| !key.contains('_')),
        "{}",
        pending[0]
    );
    // A person who is not a member is refused.
    assert_eq!(
        server
            .get("/threads/t1", "user:9")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    server.stop().await;
}

#[tokio::test]
async fn post_stop_cancels_the_running_and_queued_runs() {
    let _turn = support::server_turn().await;
    let pause = Pause::new();
    let server = Server::start(
        ScriptedProvider::new().then(Reply::text("길게 답한다").pause_after(0, pause.clone())),
    )
    .await;
    let t2 = ThreadId::from("t2");
    let running = server
        .runtime
        .run(
            RunRequest::new(&t2, "instance:aa")
                .message(Message::user("@AA 해 줘").author("user:1")),
        )
        .await
        .unwrap();
    within("the model", pause.entered()).await;
    let queued = server
        .runtime
        .run(RunRequest::new(&t2, "instance:search").requested_by("user:1"))
        .await
        .unwrap();
    assert_eq!(queued.status, RunStatus::Queued);

    let stopped = server
        .post("/threads/t2/stop", "user:1", &json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 200);
    pause.release();
    assert!(matches!(
        running.wait().await.unwrap().outcome,
        Outcome::Cancelled
    ));
    assert!(matches!(
        queued.wait().await.unwrap().outcome,
        Outcome::Cancelled
    ));
    server.stop().await;
}

#[tokio::test]
async fn the_app_gate_refuses_a_call_asked_by_a_non_member() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new().script("m", [send_mail_call(), Reply::text("보낼 수 없습니다")]),
    )
    .await;
    let t1 = ThreadId::from("t1");
    let result = server
        .runtime
        .run(RunRequest::new(&t1, "mailer").message(Message::user("보내 줘").author("user:9")))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    assert_eq!(
        support_calls(&server).await[0].status,
        stonetread::ToolCallStatus::Denied
    );
    assert!(
        support::request_text(&server.model, 1).contains("이 thread의 참여자가 시킨 일이 아니다")
    );
    assert!(server.mailer.sent().is_empty());
    server.stop().await;
}

async fn support_calls(server: &Server) -> Vec<stonetread::store::ToolCallRecord> {
    support::calls(&server.store, &ThreadId::from("t1")).await
}

/// A request of a long thread: `turns` question-and-answer pairs the client holds, then a new
/// message.
fn long_history(turns: usize) -> Value {
    let filler = "가".repeat(1_000);
    let mut messages = Vec::new();
    for turn in 0..turns {
        messages
            .push(json!({ "id": format!("old-u{turn}"), "role": "assistant", "content": filler }));
    }
    messages.push(user_message("u-new", "이어서"));
    body("t1", Value::Array(messages), json!([]))
}

#[tokio::test]
async fn post_runs_takes_a_long_threads_request() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("이어서 답합니다")).await;
    // About 3 MB: more than axum's 2 MB default, less than `Input`'s 16 MiB.
    let long = long_history(1_000);
    assert!(long.to_string().len() > 2_900_000);
    let accepted = server
        .post("/threads/t1/runs", "user:1", &long)
        .send()
        .await
        .unwrap();
    assert!(text_of(&frames(accepted).await).contains("이어서 답합니다"));

    // The 1 MiB route answers 413 from the declared length, before it reads the body; the
    // client may still be writing it then, and see the connection reset instead of the answer.
    let runs_before = support::runs(&server.store, &ThreadId::from("t1"))
        .await
        .len();
    match server
        .post("/small/threads/t1/runs", "user:1", &long)
        .send()
        .await
    {
        Ok(refused) => assert_eq!(refused.status(), 413),
        Err(error) => assert!(error.is_request(), "{error}"),
    }
    assert_eq!(
        support::runs(&server.store, &ThreadId::from("t1"))
            .await
            .len(),
        runs_before
    );
    server.stop().await;
}

#[tokio::test]
async fn post_runs_reads_a_body_plain_serde_refuses() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("받았습니다")).await;
    // Request shape: `forwardedProps: null`, unknown fields, and no `Content-Type`.
    let r1 = json!({
        "threadId": "t1", "runId": "r-9", "protocolVersion": "1.0", "state": {}, "tools": [],
        "context": [], "forwardedProps": null, "somethingNewer": true,
        "messages": [{ "id": "u1", "role": "user", "content": "안녕", "extra": 1 }],
    });
    let started = server
        .client
        .post(format!("{}/threads/t1/runs", server.base))
        .header("x-user", "user:1")
        .body(r1.to_string())
        .send()
        .await
        .unwrap();
    assert!(text_of(&frames(started).await).contains("받았습니다"));

    let malformed = server
        .client
        .post(format!("{}/threads/t1/runs", server.base))
        .header("x-user", "user:1")
        .body("{ not json")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);
    server.stop().await;
}

#[tokio::test]
async fn a_reconnect_with_last_event_id_starts_after_it() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new()
            .then_text("첫 답")
            .then_text("둘째 답"),
    )
    .await;
    let first = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "하나")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    let between = frames(first)
        .await
        .iter()
        .filter_map(|(id, _)| *id)
        .max()
        .unwrap();
    let second = server
        .post(
            &format!("/threads/t1/runs?after={between}"),
            "user:1",
            &body(
                "t1",
                json!([user_message("u1", "하나"), user_message("u2", "둘")]),
                json!([]),
            ),
        )
        .send()
        .await
        .unwrap();
    let second = SseReader::new(second).all().await;
    let last = second.last().unwrap().0.unwrap();

    // A reconnect between two runs: the next stored event first, no catch-up.
    let again = server
        .get("/threads/t1/events", "user:1")
        .header("last-event-id", between.to_string())
        .send()
        .await
        .unwrap();
    let again = open_frames(again, up_to(last)).await;
    assert_eq!(again[0].0, Some(between + 1));
    assert!(again.iter().all(|(id, _)| id.is_some()));
    assert_eq!(again.last().unwrap().0, Some(last));

    // A reconnect inside a run: the run is opened again first (catch-up frames without an id,
    // the last carrying the position), then the next stored events.
    let inside = second[second.len() / 2].0.unwrap();
    let again = server
        .get("/threads/t1/events", "user:1")
        .header("last-event-id", inside.to_string())
        .send()
        .await
        .unwrap();
    let again = open_frames(again, up_to(last)).await;
    assert_eq!(type_of(&again[0].1), "RUN_STARTED");
    let resumed = again.iter().position(|(id, _)| id.is_some()).unwrap();
    assert_eq!(
        again[resumed].0,
        Some(inside),
        "the catch-up's last frame carries the position"
    );
    assert_eq!(again[resumed + 1].0, Some(inside + 1));
    server.stop().await;
}

#[tokio::test]
async fn shutdown_ends_open_sse_responses_before_the_server_stops() {
    let _turn = support::server_turn().await;
    let pause = Pause::new();
    let server = Server::start_with(
        ScriptedProvider::new().then(Reply::text("끝나지 않는다").pause_after(0, pause.clone())),
        MemoryStore::new(),
        Duration::from_millis(100),
    )
    .await;
    let running = tokio::spawn(
        server
            .post(
                "/threads/t1/runs",
                "user:1",
                &body("t1", json!([user_message("u1", "해 줘")]), json!([])),
            )
            .send(),
    );
    within("the model", pause.entered()).await;
    let watching = server
        .get("/threads/t1/events", "user:1")
        .send()
        .await
        .unwrap();
    let mut watching = SseReader::new(watching);
    // The join catch-up arrives; the stream stays open while the run is held.
    assert!(watching.next().await.is_some());

    let stopped_at = tokio::time::Instant::now();
    let stopping = tokio::spawn(app::stop_server(vec![server.task.abort_handle()]));
    // The open responses end first, while the run is still held (its model never goes on).
    within("the open /events response to end", async {
        while watching.next().await.is_some() {}
    })
    .await;
    let response = running.await.unwrap().unwrap();
    within(
        "the open /runs response to end",
        SseReader::new(response).all(),
    )
    .await;
    within("the server to stop", server.task)
        .await
        .unwrap()
        .unwrap();
    within("the stop's signals", stopping).await.unwrap();
    // `shutdown_timeout` is 100 ms here: far sooner than the 20 s default would let it.
    assert!(
        stopped_at.elapsed() < Duration::from_secs(10),
        "{:?}",
        stopped_at.elapsed()
    );
    server.model.assert_done();
}

// ---- examples/client-tools.md's handler ----

#[tokio::test]
async fn the_client_tools_handler_keeps_only_the_screen_tools() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new()
            .script("budeul", [Reply::text("화면을 열 수 있습니다")])
            .then_text("도구 없이 답합니다"),
    )
    .await;
    let tools = json!([
        { "name": "open_page", "description": "앱의 화면을 연다", "parameters": { "type": "object" } },
        { "name": "show_message", "description": "알림을 띄운다", "parameters": { "type": "object" } },
        { "name": "delete_everything", "description": "모두 지운다", "parameters": { "type": "object" } },
    ]);
    let mut request = body(
        "t3",
        json!([user_message("u1", "봄 행사 열어 줘")]),
        json!([]),
    );
    request["tools"] = tools.clone();
    let assistant = server
        .post("/client/threads/t3/runs", "user:1", &request)
        .send()
        .await
        .unwrap();
    frames(assistant).await;
    let names = server.model.requests_for("budeul")[0]
        .tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"open_page".to_owned()) && names.contains(&"show_message".to_owned()),
        "{names:?}"
    );
    assert!(
        !names.contains(&"delete_everything".to_owned()),
        "{names:?}"
    );

    // In a thread that is not the assistant's, no screen tool at all.
    let mut request = body("t1", json!([user_message("u2", "열어 줘")]), json!([]));
    request["tools"] = tools;
    frames(
        server
            .post("/client/threads/t1/runs", "user:1", &request)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let requests = server.model.requests();
    let last = requests.last().unwrap();
    assert!(
        !last.tool_names().contains(&"open_page"),
        "{:?}",
        last.tool_names()
    );
    server.stop().await;
}

// ---- examples/skills-and-toolsets.md's answer endpoint ----

#[tokio::test]
async fn only_the_account_owner_may_answer_through_the_endpoint() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().script(
        "n",
        [
            Reply::call("notion__create_page", json!({ "title": "회의록" })),
            Reply::text("페이지를 만들었습니다"),
        ],
    ))
    .await;
    let t2 = ThreadId::from("t2");
    let result = server
        .runtime
        .run(
            RunRequest::new(&t2, "notes").message(Message::user("회의록 올려 줘").author("user:1")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("{:?}", result.outcome)
    };
    let path = format!("/threads/t2/questions/{}/answer", asks[0].id);

    // The requester (민수) is not the account's owner.
    let refused = server
        .post(&path, "user:1", &json!({ "choice": "once" }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert!(server.notion.calls().is_empty());

    let answered = server
        .post(&path, "user:2", &json!({ "choice": "once" }))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    let run_id: String = answered.json().await.unwrap();
    let carried = server
        .runtime
        .run(RunRequest::new(&t2, "notes").run_id(run_id))
        .await
        .unwrap();
    assert_eq!(
        carried.wait().await.unwrap().text(),
        "페이지를 만들었습니다"
    );
    assert_eq!(server.notion.calls().len(), 1);
    server.stop().await;
}

// ---- [Y] two pods on one MySQL database ----

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_screen_on_another_pod_gets_the_events() {
    let Some(database) = stonetread_store::testing::TestDatabase::create("st_facade").await else {
        return;
    };
    let _turn = support::server_turn().await;
    let db = the_app().await;
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(
        Reply::text("A가 답한다")
            .in_pieces(2)
            .pause_after(2, pause.clone()),
    );
    let unused = MemoryStore::new();
    let a = Server::start_on(
        model,
        database.store(),
        unused.clone(),
        db.clone(),
        Duration::from_secs(20),
    )
    .await;
    let b = Server::start_on(
        ScriptedProvider::new(),
        database.second_store().await,
        unused,
        db,
        Duration::from_secs(20),
    )
    .await;

    // A screen on pod A starts the run; a screen on pod B joins while it runs. The page's
    // handler subscribes after it starts the run, so each screen's first frame is waited for
    // (its join has taken its position) before the model goes on: then every event stored
    // after that position reaches the screen with its id. On a slow machine A's join could
    // otherwise come after the model's text, inside A's catch-up (CI on main, 7743d85).
    let on_a = a
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "안녕")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    let (reader_a, first_on_a) = first_frame(on_a).await;
    within("the model on A", pause.entered()).await;
    let on_b = b.get("/threads/t1/events", "user:1").send().await.unwrap();
    let (reader_b, first_on_b) = first_frame(on_b).await;
    pause.release();
    let seen_on_b = open_frames_from(reader_b, vec![first_on_b], finished(1)).await;
    let mut seen_on_a = vec![first_on_a];
    seen_on_a.extend(within("A's stream to end", reader_a.all()).await);
    let mut check = StreamCheck::new(&[]);
    for (_, event) in &seen_on_a {
        check.observe(event).unwrap();
    }
    check.finish(false).unwrap();

    // B's stream starts with a `join` catch-up: frames without an id, the last one carrying the
    // position it brings the screen to. Every stored event after it is A's with the same id.
    assert_eq!(seen_on_b[0].0, None);
    let caught_up = seen_on_b.iter().position(|(id, _)| id.is_some()).unwrap();
    let stored_on_b: Vec<&SseFrame> = seen_on_b[caught_up + 1..].iter().collect();
    assert!(stored_on_b.iter().all(|(id, _)| id.is_some()));
    assert!(!stored_on_b.is_empty());
    for (id, event) in stored_on_b {
        let same = seen_on_a
            .iter()
            .find(|(other, _)| other == id)
            .unwrap_or_else(|| panic!("{id:?} not on A"));
        assert_eq!(
            serde_json::to_value(&same.1).unwrap(),
            serde_json::to_value(event).unwrap()
        );
    }
    assert_eq!(text_of(&seen_on_a), "A가 답한다");
    assert!(
        text_of(&seen_on_b).ends_with("답한다"),
        "{}",
        text_of(&seen_on_b)
    );

    app::stop_server(vec![a.task.abort_handle(), b.task.abort_handle()]).await;
    within("A to stop", a.task).await.unwrap().unwrap();
    within("B to stop", b.task).await.unwrap().unwrap();
    a.model.assert_done();
    assert_eq!(b.model.requests().len(), 0);
}

// ---- the page's table "오류를 HTTP 상태로" ----

/// After this process's `shutdown()`, a call that needs the engine is `SHUT_DOWN`, and the
/// handler answers 503 so the client sends the request to another pod.
#[tokio::test]
async fn shut_down_is_503() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new()).await;
    server.runtime.shutdown().await;
    let response = server
        .post(
            "/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "안녕")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    let stopped = server
        .post("/threads/t1/stop", "user:1", &json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), 503);
    server.stop().await;
}

/// Every row of the page's table, through the application's `ApiError`.
#[test]
fn the_error_table_of_the_page_maps_each_code() {
    use axum::response::IntoResponse;
    let status = |code: ErrorCode| {
        ApiError::from(stonetread::Error::new(code, "x"))
            .into_response()
            .status()
            .as_u16()
    };
    for (code, expected) in [
        (ErrorCode::InvalidId, 400),
        (ErrorCode::InvalidArgument, 400),
        (ErrorCode::RememberNotOffered, 400),
        (ErrorCode::AnswerNotAllowed, 403),
        (ErrorCode::ThreadNotFound, 404),
        (ErrorCode::RunNotFound, 404),
        (ErrorCode::QuestionNotPending, 409),
        (ErrorCode::ThreadArchived, 409),
        (ErrorCode::ThreadDeleted, 410),
        (ErrorCode::ShutDown, 503),
        (ErrorCode::StoreFailed, 500),
    ] {
        assert_eq!(status(code), expected, "{code:?}");
    }
}

/// The page's `run_status` (server.md "run 하나의 지금 상태"): a run's status read from the
/// store by its id; an unknown run is 404, a person outside the thread 403.
#[tokio::test]
async fn get_a_run_reads_its_status_from_the_store() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("끝")).await;
    let thread = ThreadId::parse("t1").unwrap();
    let run = server
        .runtime
        .run(RunRequest::new(&thread, "instance:search").requested_by("user:1"))
        .await
        .unwrap();
    run.wait().await.unwrap();

    let path = format!("/threads/t1/runs/{}", run.run_id.as_str());
    let response = server.get(&path, "user:1").send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.unwrap(), json!("succeeded"));
    let unknown = server
        .get("/threads/t1/runs/no-such-run", "user:1")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);
    let outsider = server.get(&path, "user:9").send().await.unwrap();
    assert_eq!(outsider.status(), 403);
    server.stop().await;
}

/// The page's `/events` keeps the stream open. A screen that opened an idle
/// thread is still there 200 ms later (with `until_idle` the stream would have ended), and gets
/// the run another screen starts after it.
#[tokio::test]
async fn the_events_stream_stays_open_while_idle() {
    let _turn = support::server_turn().await;
    let server = Server::start(ScriptedProvider::new().then_text("나중의 답")).await;
    let watching = server
        .get("/threads/t1/events", "user:1")
        .send()
        .await
        .unwrap();
    // The join's catch-up first, to its last frame (the first with an id): with `until_idle`
    // the stream would end right after it. Then it stays open.
    let (mut reader, first) = first_frame(watching).await;
    let mut caught_up = vec![first];
    while caught_up.last().unwrap().0.is_none() {
        caught_up.push(within("the catch-up", reader.next()).await.unwrap());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(200), reader.next())
            .await
            .is_err(),
        "the stream of an idle thread ended or moved"
    );
    let watching = tokio::spawn(open_frames_from(reader, caught_up, finished(1)));
    frames(
        server
            .post(
                "/threads/t1/runs",
                "user:1",
                &body("t1", json!([user_message("u1", "해 줘")]), json!([])),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    let seen = within("the watching screen", watching).await.unwrap();
    assert!(text_of(&seen).contains("나중의 답"), "{:?}", types(&seen));
    server.stop().await;
}

// ---- S0: the one-agent server, under /one ----

/// The page's one-agent handler end to end: one message, no `after`, an SSE response that ends
/// when the thread is idle, with the scripted answer.
#[tokio::test]
async fn the_one_agent_handler_streams_the_run_as_sse() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new().script("one", [Reply::text("하나뿐인 agent가 답한다")]),
    )
    .await;
    let response = server
        .post(
            "/one/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "안녕")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    let frames = frames(response).await;
    assert_eq!(
        types(&frames).last().map(String::as_str),
        Some("RUN_FINISHED")
    );
    assert_eq!(text_of(&frames), "하나뿐인 agent가 답한다");
    server.stop().await;
}

/// With `?after=` the stream starts after that event: every frame has an id above it, and the
/// stream is a valid continuation of what the client held.
#[tokio::test]
async fn the_one_agent_handler_with_after_starts_after_that_event() {
    let _turn = support::server_turn().await;
    let server = Server::start(
        ScriptedProvider::new().script("one", [Reply::text("첫 답"), Reply::text("둘째 답")]),
    )
    .await;
    let first = server
        .post(
            "/one/threads/t1/runs",
            "user:1",
            &body("t1", json!([user_message("u1", "하나")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    let first = frames(first).await;
    let last_id = first.iter().filter_map(|(id, _)| *id).max().unwrap();
    let history = held_messages(&server, "t1").await;

    let second = server
        .post(
            &format!("/one/threads/t1/runs?after={last_id}"),
            "user:1",
            &body(
                "t1",
                json!([user_message("u1", "하나"), user_message("u2", "둘")]),
                json!([]),
            ),
        )
        .send()
        .await
        .unwrap();
    let second = within("the second response", SseReader::new(second).all()).await;
    let mut check = StreamCheck::new(&history);
    for (_, event) in &second {
        check.observe(event).unwrap();
    }
    check.finish(false).unwrap();
    assert!(
        second
            .iter()
            .all(|(id, _)| id.is_some_and(|id| id > last_id)),
        "{second:?}"
    );
    assert_eq!(type_of(&second[0].1), "RUN_STARTED");
    assert_eq!(text_of(&second), "둘째 답");
    server.stop().await;
}

/// An answer by a member who did not ask: 403 through `?` and `ApiError`'s `From` alone (the
/// page's handler has no helper), and nothing of the request is stored.
#[tokio::test]
async fn the_one_agent_handler_answers_403_to_an_answer_that_is_not_allowed() {
    let _turn = support::server_turn().await;
    let server =
        Server::start(ScriptedProvider::new().script("one", [Reply::call("deploy", json!({}))]))
            .await;
    let asked = server
        .post(
            "/one/threads/t2/runs",
            "user:1",
            &body("t2", json!([user_message("u1", "배포해")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    frames(asked).await;
    let t2 = ThreadId::from("t2");
    let pending = server
        .runtime
        .snapshot(&t2)
        .await
        .unwrap()
        .pending_questions;
    assert_eq!(pending.len(), 1);
    let before = server.runtime.last_event_seq(&t2).await.unwrap();

    // user:2 is a member of t2 but did not ask.
    let refused = server
        .post(
            "/one/threads/t2/runs",
            "user:2",
            &body(
                "t2",
                json!([user_message("u1", "배포해"), user_message("u2", "내가 승인한다")]),
                json!([{ "interruptId": pending[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(server.runtime.last_event_seq(&t2).await.unwrap(), before);
    assert_eq!(support::runs(&server.store, &t2).await.len(), 1);
    server.stop().await;
}

/// The block's `post_message`: 202 with no stream, and the run it starts answers.
#[tokio::test]
async fn the_one_agent_messages_handler_stores_and_starts_a_run() {
    let _turn = support::server_turn().await;
    let server =
        Server::start(ScriptedProvider::new().script("one", [Reply::text("받았습니다")])).await;
    let accepted = server
        .post(
            "/one/threads/t1/messages",
            "user:1",
            &body("t1", json!([user_message("u1", "안녕")]), json!([])),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 202);
    let t1 = ThreadId::from("t1");
    support::wait_idle(&server.store, &t1).await;
    let runs = support::runs(&server.store, &t1).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].agent.as_str(), "assistant");
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    server.stop().await;
}
