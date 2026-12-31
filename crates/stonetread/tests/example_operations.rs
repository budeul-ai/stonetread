//! examples/operations.md as tests.
//!
//! | block | lines | placed |
//! | --- | --- | --- |
//! | O1 | 31–64 | `operations_block_1(db)`, not run (MySQL, Qwen); the tests run lines 38–64 on a store they give, with line 49 replaced |
//! | O1b | 148–161 | `operations_block_store_choice()`, the store chosen at run time (memory without `DATABASE_URL`) |
//! | O2 | 189–196 | `tests/example_server.rs`, the server's shutdown |
//! | O3 | 308–315 | `tests/app/operations.rs` |
//! | O4 | 354–359 | `operations_block_4(start, thread)`, each expression as `let _ =..;` (a fragment) |
//! | O5 | 416–423 | `operations_block_5(start)`, `let _ =..;` (a fragment) |
//!
//! Lint allowances for the page's code: `dead_code` (O1 is not run).
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(dead_code, clippy::unwrap_used, clippy::assert_is_empty)]

mod app;
mod support;

use std::time::Duration;
use stonetread::agui;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread::ToolCallStatus;
use stonetread::model::{ModelError, ModelRequest, ModelStream};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, ModelProvider, OpenAiCompatible, Store};
use stonetread::{
    Compaction, ContextPolicy, ErrorCode, ModelSpec, Outcome, OutputSpeed, QuestionKind, RunStart,
    SummaryPolicy, agui::Subscribe, store::MysqlStore,
};
use support::{calls, questions, runs, wait_until, within};

use app::{Db, Feed, Instances};

// ---- O1, lines 31–64; not run ----

#[rustfmt::skip]
#[allow(unused_variables)]
async fn operations_block_1(db: Db) -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::{Compaction, ContextPolicy, ModelSpec, OutputSpeed, SummaryPolicy, store::MysqlStore};

    let url = std::env::var("DATABASE_URL")?;
    // 모든 pod가 같은 데이터베이스를 쓴다. connect는 스키마를 올리지 않는다. 배포할 때 migrate가 올린다.
    let store = MysqlStore::connect(&url).await?;
    store.migrate().await?; // 아직 올리지 않은 것만 올린다. 여러 pod가 함께 불러도 차례로 돈다
    let runtime = Runtime::builder()
        .store(store)
        // run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
        .worker(stonetread::WorkerSettings {
            name: std::env::var("POD_NAME").unwrap_or_else(|_| "local".into()),
            max_concurrent_runs: 200,
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            operation_max_model_calls: Some(12),
            operation_timeout: Some(Duration::from_secs(180)),
            ..stonetread::ExecutionLimits::default()
        })
        .model_provider(
            qwen_cloud()?
                // 이 예제는 모델 창을 131,072토큰으로 가정한다. 모델 사양을 생략하면 기본값은 32,000이다.
                .model("qwen3.7-plus", ModelSpec::new().context_window(131_072).output_speed(OutputSpeed::chars_per_sec(60)))
                .model("qwen3.6-flash", ModelSpec::new().context_window(131_072)),
        )
        .output_speed(OutputSpeed::Unlimited)
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"))
                .run_summary(SummaryPolicy::cut().request_chars(400).response_chars(800)),
        )
        .agent_resolver(Instances::new(db.clone()))
        .observer("feed", Feed::new(db.clone()))
        .data(db.clone())
        .build()
        .await?;
    Ok(())
}

// ---- O1b, lines 148–161: the store chosen at run time ----

#[rustfmt::skip]
#[allow(unused_variables)]
async fn operations_block_store_choice() -> anyhow::Result<()> {
    use std::sync::Arc;
    use stonetread::prelude::*;
    use stonetread::store::MysqlStore;
    use stonetread::Store;

    // DATABASE_URL이 있으면 MySQL, 없으면 메모리. 메모리의 것은 프로세스가 끝나면 없어진다.
    let store: Arc<dyn Store> = match std::env::var("DATABASE_URL") {
        Ok(url) => {
            let store = MysqlStore::connect(&url).await?;
            store.migrate().await?;
            Arc::new(store)
        }
        Err(_) => Arc::new(MemoryStore::new()),
    };
    let runtime = Runtime::builder().store(store) /* 나머지 설정은 위와 같다 */;
    Ok(())
}

#[tokio::test]
async fn the_store_is_chosen_at_run_time() {
    if std::env::var("DATABASE_URL").is_err() {
        operations_block_store_choice().await.unwrap();
    }
}

// ---- O4, lines 354–359 ----

#[rustfmt::skip]
#[allow(clippy::needless_pass_by_value)] // the page writes `&thread` of a `ThreadId`
fn operations_block_4(start: &RunStart, thread: ThreadId) {
    // agent: Instances가 budeul을 조립할 때(나머지 설정은 줄였다). 화면에서 읽히는 속도로 쓴다.
    let _ = Agent::builder(start.agent().clone()) // changed: `let _ =` (a fragment, 7.L5)
        .output_speed(OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2)));

    // run: 위젯의 버튼이 시작한 run. 사람이 글자가 나오는 것을 지켜보지 않는다.
    let _ = RunRequest::new(&thread, "instance:budeul").output_speed(OutputSpeed::Unlimited); // changed: `let _ =` and `;` (a fragment, 7.L5)
}

// ---- O5, lines 416–423 ----

#[rustfmt::skip]
fn operations_block_5(start: &RunStart) {
    // 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
    let _ = Agent::builder(start.agent().clone()) // changed: `let _ =` (a fragment, 7.L6)
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::Off)
                .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(300)),
        )
        // ...
        ; // changed: the fragment ends here (7.L6)
}

// ---- O1 as the tests run it ----

/// O1's lines 38–64 on `store`, with line 49 (`qwen_cloud()?`) replaced by an OpenAI-compatible
/// provider at an address nothing listens on (only built, never asked: `ScriptedProvider` has
/// no `.model(name, spec)`, which lines 51–52 call). Lines 34–37 are the caller's: the store is
/// given, and line 39 reads it as written.
#[rustfmt::skip]
async fn the_settings_of_the_page(store: impl Store, db: Db) -> anyhow::Result<Runtime> {
    let runtime = Runtime::builder()
        .store(store)
        // run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
        .worker(stonetread::WorkerSettings {
            name: std::env::var("POD_NAME").unwrap_or_else(|_| "local".into()),
            max_concurrent_runs: 200,
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            operation_max_model_calls: Some(12),
            operation_timeout: Some(Duration::from_secs(180)),
            ..stonetread::ExecutionLimits::default()
        })
        .model_provider(
            OpenAiCompatible::new("qwen", "http://127.0.0.1:9/v1", "not-a-key")? // changed: line 49
                // 이 예제는 모델 창을 131,072토큰으로 가정한다. 모델 사양을 생략하면 기본값은 32,000이다.
                .model("qwen3.7-plus", ModelSpec::new().context_window(131_072).output_speed(OutputSpeed::chars_per_sec(60)))
                .model("qwen3.6-flash", ModelSpec::new().context_window(131_072)),
        )
        .output_speed(OutputSpeed::Unlimited)
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"))
                .run_summary(SummaryPolicy::cut().request_chars(400).response_chars(800)),
        )
        .agent_resolver(Instances::new(db.clone()))
        .observer("feed", Feed::new(db.clone()))
        .data(db.clone())
        .build()
        .await?;
    Ok(runtime)
}

#[tokio::test]
async fn the_settings_of_the_page_build_on_memory() -> anyhow::Result<()> {
    let runtime = the_settings_of_the_page(MemoryStore::new(), Db::memory()).await?;
    assert!(format!("{runtime:?}").contains("local"), "{runtime:?}");
    runtime.shutdown().await;
    Ok(())
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn the_settings_of_the_page_build_on_mysql() -> anyhow::Result<()> {
    let Some(database) = stonetread_store::testing::TestDatabase::create("st_facade").await else {
        return Ok(());
    };
    // Lines 34–37 with the test database's URL: connect, then migrate (a database that has the
    // schema already gets nothing).
    let url = database.url();
    let store = MysqlStore::connect(&url).await?;
    store.migrate().await?;
    let runtime = the_settings_of_the_page(store, Db::memory()).await?;
    runtime.shutdown().await;
    Ok(())
}

// ---- tests ----

#[tokio::test]
async fn settings_out_of_range_are_invalid_argument() {
    let builder = || {
        Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(ScriptedProvider::new())
            .agent(
                Agent::builder("assistant")
                    .model("scripted")
                    .build()
                    .unwrap(),
            )
    };
    for (setting, wrong) in [
        (
            "worker.lease_duration",
            builder().worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(100),
                lease_duration: Duration::from_millis(250),
                ..stonetread::WorkerSettings::default()
            }),
        ),
        (
            "worker.max_attempts",
            builder().worker(stonetread::WorkerSettings {
                max_attempts: 0,
                ..stonetread::WorkerSettings::default()
            }),
        ),
        (
            "worker.name",
            builder().worker(stonetread::WorkerSettings {
                name: String::new(),
                ..stonetread::WorkerSettings::default()
            }),
        ),
        (
            "worker.max_concurrent_runs",
            builder().worker(stonetread::WorkerSettings {
                max_concurrent_runs: 0,
                ..stonetread::WorkerSettings::default()
            }),
        ),
        (
            "worker.flush_interval",
            builder().worker(stonetread::WorkerSettings {
                flush_interval: Duration::ZERO,
                ..stonetread::WorkerSettings::default()
            }),
        ),
    ] {
        let error = wrong.build().await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{setting}");
        assert!(
            error.message().contains(setting),
            "{setting}: {}",
            error.message()
        );
    }
}

/// A tool that waits at the hold.
fn held_tool() -> Tool {
    Tool::builder("wait")
        .description("Waits.")
        .input_schema(json!({ "type": "object" }))
        .function(|cx, _| async move {
            cx.data::<app::Hold>().wait().await;
            Ok::<_, ToolError>("done")
        })
}

#[tokio::test]
async fn shutdown_ends_subscriptions_first_then_releases_runs() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let hold = app::Hold::new();
    let provider = ScriptedProvider::new().then_call("wait", json!({}));
    let runtime = support::builder(&store, &provider)
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(held_tool())
                .build()?,
        )
        .data(hold.clone())
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(300),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(
            RunRequest::new(&thread, "assistant").message(Message::user("기다려").author("user:1")),
        )
        .await?;
    within("the tool", hold.entered()).await;
    let mut watching = agui::subscribe(&runtime, &thread, Subscribe::join()).await?;

    let shutting = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.shutdown().await }
    });
    // The subscription ends while shutdown still waits for the held tool.
    within("the subscription to end", async {
        while let Some(frame) = watching.next().await {
            frame.expect("shutdown closes the subscription cleanly");
        }
    })
    .await;
    assert!(!shutting.is_finished(), "shutdown waits for the tool");
    within("shutdown", shutting).await.unwrap();

    // Let go: the lease ends now, so another process takes the run at once (storage.md
    // "담당"; the owner's name stays on the row).
    let record = store.run(&run.run_ref()).await?.unwrap();
    assert!(
        record.lease_until.unwrap() <= store.now().await?,
        "{record:?}"
    );
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn shutdown_twice_is_fine() -> stonetread::Result<()> {
    let runtime = support::builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .build()
        .await?;
    runtime.shutdown().await;
    within("the second shutdown", runtime.shutdown()).await;
    within("a clone's shutdown", runtime.clone().shutdown()).await;
    Ok(())
}

/// Two processes on one store and one clock, with manual ticks.
async fn pod(
    store: impl Store,
    clock: &ClockOffset,
    provider: &ScriptedProvider,
    tools: Vec<Tool>,
    mailer: &app::Mailer,
) -> Runtime {
    Runtime::builder()
        .store(store)
        .model_provider(provider.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tools(tools)
                .build()
                .unwrap(),
        )
        .data(mailer.clone())
        .worker(crate::support::test_worker())
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await
        .unwrap()
}

/// How far past A's lease B looks (15 s and the 1 s takeover grace).
const PAST_THE_LEASE: Duration = Duration::from_secs(17);

async fn a_dead_pods_run_is_taken_over(
    a_store: impl Store,
    b_store: impl Store,
    c_store: impl Store + Clone,
    clock: ClockOffset,
) -> stonetread::Result<()> {
    let pause = Pause::new();
    let provider = ScriptedProvider::new()
        .then(
            Reply::text("가나다라마바사아자차")
                .in_pieces(3)
                .pause_after(2, pause.clone()),
        )
        .then_text("다시 씁니다");
    let mailer = app::Mailer::fake();
    let a = pod(a_store, &clock, &provider, vec![], &mailer).await;
    let thread = ThreadId::generate();
    let on_a = a
        .run(RunRequest::new(&thread, "assistant").message(Message::user("써 줘").author("user:1")))
        .await?;
    // A streams two pieces and writes them, then dies.
    within("the model", pause.entered()).await;
    a.test_control().tick_flush().await;
    a.test_control().kill().await;
    pause.release();

    let b = pod(b_store, &clock, &provider, vec![], &mailer).await;
    clock.advance(PAST_THE_LEASE);
    b.test_control().tick_sweep().await;
    // wait() on A's handle returns B's result.
    let result = within("the run on B", on_a.wait()).await?;
    assert_eq!(result.text(), "다시 씁니다");

    // The cut message is kept, marked incomplete.
    let stored = b.stored_messages(&thread).await?;
    let cut = stored
        .iter()
        .find(|m| m.text().starts_with("가나다"))
        .expect("the cut message");
    assert!(cut.incomplete);
    assert_eq!(cut.text(), "가나다라마바");
    b.shutdown().await;

    // A subscriber from the beginning sees the cut message closed and a new one opened.
    let c = Runtime::builder()
        .store(c_store)
        .model_provider(ScriptedProvider::new())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .build()
                .unwrap(),
        )
        .worker(crate::support::test_worker())
        .build()
        .await?;
    let mut frames = agui::subscribe(&c, &thread, Subscribe::beginning().until_idle()).await?;
    let mut events = Vec::new();
    within("the whole stream", async {
        while let Some(frame) = frames.next().await {
            events.push(support::sse::type_of(&frame.unwrap().known_event()));
        }
    })
    .await;
    let starts = events.iter().filter(|e| *e == "TEXT_MESSAGE_START").count();
    let ends = events.iter().filter(|e| *e == "TEXT_MESSAGE_END").count();
    assert!(starts >= 2 && starts == ends, "{events:?}");
    c.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_dead_pods_run_is_taken_over_by_the_other_runtime() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    a_dead_pods_run_is_taken_over(store.clone(), store.clone(), store, clock).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_dead_pods_run_is_taken_over_by_the_other_runtime_on_mysql() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let Some(database) =
        stonetread_store::testing::TestDatabase::create_with_clock("st_facade", clock.clone())
            .await
    else {
        return Ok(());
    };
    let (b, c) = (database.second_store().await, database.second_store().await);
    a_dead_pods_run_is_taken_over(database.store(), b, c, clock).await
}

/// `send_mail` (of tools.md or operations.md) approved on A, held in the mailer when A dies;
/// B takes the run over.
async fn send_mail_killed(
    tool: Tool,
    after: Vec<Reply>,
) -> (
    Runtime,
    MemoryStore,
    ThreadId,
    app::Mailer,
    ScriptedProvider,
) {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let hold = app::Hold::new();
    let mailer = app::Mailer::fake().holding(hold.clone());
    let mut script = vec![Reply::call(
        "send_mail",
        json!({ "to": "team@example.com", "subject": "취소", "body": "..." }),
    )];
    script.extend(after);
    let provider = script
        .into_iter()
        .fold(ScriptedProvider::new(), ScriptedProvider::then);
    let a = pod(
        store.clone(),
        &clock,
        &provider,
        vec![tool.clone()],
        &mailer,
    )
    .await;
    let thread = ThreadId::generate();
    let asked = a
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("보내 줘").author("user:1")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = &asked.outcome else {
        panic!("{:?}", asked.outcome)
    };
    a.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await
        .unwrap();
    within("send_mail", hold.entered()).await;
    a.test_control().kill().await;
    hold.release();
    let b = pod(store.clone(), &clock, &provider, vec![tool], &mailer).await;
    clock.advance(PAST_THE_LEASE);
    b.test_control().tick_sweep().await;
    (b, store, thread, mailer, provider)
}

#[tokio::test]
async fn an_unknown_send_mail_asks_whether_to_run_again() -> stonetread::Result<()> {
    let tool = app::send_mail();
    let (b, store, thread, mailer, provider) = send_mail_killed(tool, vec![]).await;
    wait_until("the retry question", || async {
        questions(&store, &thread).await.iter().any(|q| {
            q.kind == QuestionKind::Retry && q.status == stonetread::QuestionStatus::Pending
        })
    })
    .await;
    // storage.md "상태의 길": unknown → awaiting_approval while the retry question is open.
    let call = calls(&store, &thread).await.remove(0);
    assert_eq!(call.status, ToolCallStatus::AwaitingApproval, "{call:?}");
    assert_eq!(call.retries, 0);
    assert!(mailer.sent().is_empty());
    b.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_idempotent_send_mail_is_run_again_after_a_takeover() -> stonetread::Result<()> {
    let (b, store, thread, mailer, provider) = send_mail_killed(
        app::operations::send_mail_tool(),
        vec![Reply::text("보냈습니다")],
    )
    .await;
    wait_until("the run to end", || async { provider.remaining() == 0 }).await;
    support::wait_idle(&store, &thread).await;
    let call = calls(&store, &thread).await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(call.retries, 1);
    assert!(
        questions(&store, &thread)
            .await
            .iter()
            .all(|q| q.kind != QuestionKind::Retry)
    );
    assert_eq!(mailer.sent().len(), 1, "sent once");
    b.shutdown().await;
    assert_eq!(provider.overdrawn(), 0);
    Ok(())
}

/// The scripted model with a spec for one model name: 60 characters a second for
/// `qwen3.7-plus`, nothing for the others (the page's lines 51–52).
#[derive(Clone)]
struct Specs(ScriptedProvider);

impl ModelProvider for Specs {
    fn name(&self) -> &'static str {
        "qwen"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.0.stream(request)
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        (model == "qwen3.7-plus")
            .then(|| ModelSpec::new().output_speed(OutputSpeed::chars_per_sec(60)))
    }
}

#[tokio::test]
async fn the_speed_is_found_in_run_agent_model_runtime_order() -> stonetread::Result<()> {
    let text = "가".repeat(24);
    let provider = ScriptedProvider::new()
        .script(
            "qwen3.7-plus",
            [Reply::text(&text), Reply::text(&text), Reply::text(&text)],
        )
        .script("qwen3.6-flash", [Reply::text(&text)]);
    let store = MemoryStore::new();
    let budeul = Agent::builder("budeul")
        .model("qwen3.7-plus")
        .output_speed(OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2)))
        .build()?;
    let search = Agent::builder("search").model("qwen3.7-plus").build()?;
    let flash = Agent::builder("flash").model("qwen3.6-flash").build()?;
    let runtime = Runtime::builder()
        .store(store.clone())
        .model_provider(Specs(provider.clone()))
        .agent(budeul)
        .agent(search)
        .agent(flash)
        .output_speed(OutputSpeed::Unlimited)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(100),
            ..stonetread::WorkerSettings::default()
        })
        .manual_ticks()
        .build()
        .await?;
    let control = runtime.test_control();

    // Each row of the page's table: the run, and the characters each written delta holds.
    let rows: [(RunRequest, usize); 4] = [
        (RunRequest::new(ThreadId::generate(), "budeul"), 4),
        (RunRequest::new(ThreadId::generate(), "search"), 6),
        (RunRequest::new(ThreadId::generate(), "flash"), 24),
        (
            RunRequest::new(ThreadId::generate(), "budeul").output_speed(OutputSpeed::Unlimited),
            24,
        ),
    ];
    for (request, chars) in rows {
        let scope = request.scope.clone();
        let agent = request.agent.clone();
        let run = runtime
            .run(request.message(Message::user("써 줘").author("user:1")))
            .await?;
        within("the run", async {
            loop {
                control.tick_flush().await;
                if store
                    .run(&run.run_ref())
                    .await
                    .unwrap()
                    .unwrap()
                    .status
                    .is_finished()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        // The deltas as written, one per write cycle.
        let deltas: Vec<usize> = store
            .events(&scope, 0, None, 1_000)
            .await?
            .into_iter()
            .filter(|event| event.payload["type"] == "TEXT_MESSAGE_CONTENT")
            .map(|event| event.payload["delta"].as_str().unwrap().chars().count())
            .collect();
        let record = store.run(&run.run_ref()).await.unwrap().unwrap();
        assert_eq!(
            deltas.iter().sum::<usize>(),
            24,
            "{agent}: {deltas:?} {record:?}"
        );
        assert!(
            deltas.iter().all(|size| *size == chars),
            "{agent}: {deltas:?}"
        );
    }
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_policy_of_the_page_is_kept_in_the_agent_snapshot() -> stonetread::Result<()> {
    let thread = ThreadId::generate();
    let start = stonetread::testing::run_start("instance:budeul", &thread);
    operations_block_4(&start, thread.clone());
    operations_block_5(&start);

    // O5's agent, built.
    let agent = Agent::builder(start.agent().clone())
        .model("scripted")
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::Off)
                .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(300)),
        )
        .build()?;
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new().then_text("길게 답한다");
    let runtime = support::builder(&store, &provider)
        .agent(agent)
        .build()
        .await?;
    let run = runtime
        .run(
            RunRequest::new(&thread, "instance:budeul")
                .message(Message::user("답해").author("user:1")),
        )
        .await?;
    run.wait().await?;
    let snapshot = store
        .run(&run.run_ref())
        .await?
        .unwrap()
        .agent_snapshot
        .unwrap();
    assert_eq!(snapshot.context_policy.compaction, Compaction::Off);
    assert_eq!(
        snapshot.context_policy.run_summary,
        SummaryPolicy::cut().request_chars(200).response_chars(300)
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_after_position_that_was_pruned_becomes_join() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let provider = ScriptedProvider::new().then_text("오래된 답");
    let runtime = support::builder(&store, &provider)
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?
        .wait()
        .await?;
    let head = runtime.last_event_seq(&thread).await?;

    clock.advance(Duration::from_hours(25));
    runtime.test_control().tick_sweep().await;
    let mut frames = agui::subscribe(&runtime, &thread, Subscribe::after(1)).await?;
    let first = within("the first frame", frames.next()).await.unwrap()?;
    assert_eq!(first.seq, None, "a catch-up, as for join");
    assert!(matches!(
        first.known_event(),
        stonetread::agui::Event::RunStarted(_)
    ));
    assert_eq!(runs(&store, &thread).await.len(), 1);
    assert!(head > 1);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}
