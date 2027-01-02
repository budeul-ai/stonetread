//! Consume exported attributes, including their OTLP value types.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use stonetread::agui;
use stonetread::agui::Subscribe;

use opentelemetry::Value;
use serde_json::json;
use stonetread::testing::Pause;
use stonetread::{ClockOffset, Usage};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const OP: &str = "gen_ai.operation.name";
const INPUT: &str = "gen_ai.usage.input_tokens";
const OUTPUT: &str = "gen_ai.usage.output_tokens";
const READ: &str = "gen_ai.usage.cache_read.input_tokens";
const WRITE: &str = "gen_ai.usage.cache_write.input_tokens";
const SOURCE: &str = "stonetread.usage.source";
const OUTCOME: &str = "stonetread.outcome";

async fn capture(run: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<Vec<SpanData>> {
    let collector = Collector::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(collector.clone())
        .build();
    {
        let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
        let _guard = tracing::subscriber::set_default(subscriber);
        timeout(LIMIT, run).await??;
    }
    provider.shutdown()?;
    let spans = std::mem::take(&mut *collector.0.lock().unwrap());
    assert!(!format!("{spans:?}").contains("PRIVATE-"));
    Ok(spans)
}

fn attr<'a>(span: &'a SpanData, name: &str) -> Option<&'a Value> {
    let mut matching = span.attributes.iter().filter(|a| a.key.as_str() == name);
    let value = matching.next().map(|a| &a.value);
    assert!(matching.next().is_none(), "duplicate {name}");
    value
}

fn text<'a>(span: &'a SpanData, name: &str) -> &'a str {
    match attr(span, name) {
        Some(Value::String(value)) => value.as_str(),
        _ => panic!("missing string {name} in {:?}", span.name),
    }
}

fn named<'a>(spans: &'a [SpanData], name: &str) -> Vec<&'a SpanData> {
    spans.iter().filter(|s| s.name == name).collect()
}

fn request(thread: &ThreadId) -> RunRequest {
    RunRequest::new(thread, "assistant").message(Message::user("PRIVATE-prompt").author("user:1"))
}

/// A pair of calls can complete only when both are running.
#[tool]
async fn together(cx: &ToolContext, argument: String) -> ToolResult<String> {
    cx.data::<Arc<tokio::sync::Barrier>>().wait().await;
    Ok(format!("PRIVATE-result-{argument}"))
}

#[tokio::test]
async fn parallel_calls_keep_the_batch_and_replay_cannot_repeat_usage() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new()
            .then(
                Reply::call("together", json!({"argument":"PRIVATE-first"}))
                    .and_call("together", json!({"argument":"PRIVATE-second"}))
                    .reasoning("PRIVATE-reasoning")
                    .usage(Usage::new(100, 12).cached_tokens(60).cache_write_tokens(10)),
            )
            .then(
                Reply::text("PRIVATE-output")
                    .in_pieces(1)
                    .usage(Usage::new(120, 9).cached_tokens(0)),
            );
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .data(Arc::new(tokio::sync::Barrier::new(2)))
            .model_provider(model.clone())
            .agent(
                Agent::builder("assistant")
                    .model("scripted:local-model")
                    .tool(together)
                    .build()?,
            )
            .build()
            .await?;
        let thread = ThreadId::generate();
        let handle = runtime.run(request(&thread)).await?;
        assert_eq!(handle.wait().await?.outcome, Outcome::Succeeded);
        for _ in 0..2 {
            let mut events =
                agui::subscribe(&runtime, &thread, Subscribe::beginning().until_idle()).await?;
            let mut any = false;
            while let Some(frame) = events.next().await {
                frame?;
                any = true;
            }
            assert!(any);
        }
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let run = named(&spans, "stonetread.run")[0];
    assert_eq!(text(run, OP), "invoke_agent");
    assert_eq!(text(run, "gen_ai.agent.name"), "assistant");
    assert_eq!(text(run, OUTCOME), "succeeded");
    let models = named(&spans, "stonetread.model");
    assert_eq!(models.len(), 2);
    for model in &models {
        assert_eq!(text(model, OP), "chat");
        assert_eq!(text(model, SOURCE), "provider");
        assert_eq!(text(model, "gen_ai.provider.name"), "scripted");
        assert_eq!(text(model, "gen_ai.request.model"), "local-model");
        assert_eq!(model.parent_span_id, run.span_context.span_id());
        assert!(attr(model, "gen_ai.response.model").is_none());
    }
    for (name, n) in [(INPUT, 100), (OUTPUT, 12), (READ, 60), (WRITE, 10)] {
        assert_eq!(attr(models[0], name), Some(&Value::I64(n)));
    }
    assert_eq!(attr(models[1], READ), Some(&Value::I64(0)));
    assert!(attr(models[1], WRITE).is_none());
    let batch = named(&spans, "stonetread.tool")[0];
    assert!(attr(batch, OP).is_none());
    let tools = named(&spans, "stonetread.tool.execute");
    assert_eq!(tools.len(), 2);
    for tool in &tools {
        assert_eq!(text(tool, OP), "execute_tool");
        assert_eq!(text(tool, "gen_ai.tool.name"), "together");
        assert_eq!(text(tool, OUTCOME), "succeeded");
        assert_eq!(tool.parent_span_id, batch.span_context.span_id());
        assert_eq!(tool.span_context.trace_id(), run.span_context.trace_id());
        assert!(models[0].end_time <= tool.start_time && tool.end_time <= models[1].start_time);
    }
    let id = "gen_ai.tool.call.id";
    assert_ne!(text(tools[0], id), text(tools[1], id));
    Ok(())
}

#[tokio::test]
async fn rejecting_a_question_never_executes_the_tool() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new()
            .then_call("weekday", json!({}))
            .then_text("rejected");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(
                Agent::builder("assistant")
                    .model("scripted")
                    .tool(weekday().approval())
                    .build()?,
            )
            .build()
            .await?;
        let thread = ThreadId::generate();
        let result = runtime.run(request(&thread)).await?.wait().await?;
        let Outcome::Interrupted(asks) = result.outcome else {
            panic!("expected approval")
        };
        let next = runtime
            .answer(&thread, [Answer::reject(&asks[0].id)], &Author::user("1"))
            .await?;
        assert_eq!(next.wait().await?.outcome, Outcome::Succeeded);
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    assert_eq!(named(&spans, "stonetread.tool.execute").len(), 0);
    assert_eq!(
        text(named(&spans, "stonetread.run")[0], OUTCOME),
        "interrupted"
    );
    Ok(())
}

/// The first dispatch had no answer. The second one is safe to repeat.
#[tool]
async fn uncertain(cx: &ToolContext) -> ToolResult<String> {
    if cx.data::<Arc<AtomicUsize>>().fetch_add(1, Ordering::SeqCst) == 0 {
        Err(ToolError::unknown("PRIVATE-error"))
    } else {
        Ok("PRIVATE-result".to_owned())
    }
}

#[tokio::test]
async fn a_tool_retry_keeps_the_id_and_records_both_outcomes() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new()
            .then_call("uncertain", json!({}))
            .then_text("ok");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .data(Arc::new(AtomicUsize::new(0)))
            .agent(
                Agent::builder("assistant")
                    .model("scripted")
                    .tool(uncertain().idempotent())
                    .build()?,
            )
            .build()
            .await?;
        assert_eq!(
            runtime
                .run(request(&ThreadId::generate()))
                .await?
                .wait()
                .await?
                .outcome,
            Outcome::Succeeded
        );
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let tools = named(&spans, "stonetread.tool.execute");
    assert_eq!(tools.len(), 2);
    let id = "gen_ai.tool.call.id";
    assert_eq!(text(tools[0], id), text(tools[1], id));
    assert_eq!(attr(tools[0], "retry"), Some(&Value::I64(0)));
    assert_eq!(attr(tools[1], "retry"), Some(&Value::I64(1)));
    assert_eq!(text(tools[0], OUTCOME), "unknown");
    assert_eq!(text(tools[1], OUTCOME), "succeeded");
    Ok(())
}

#[tokio::test]
async fn cancelling_partial_output_distinguishes_estimates_and_reported_usage() -> anyhow::Result<()>
{
    let spans = capture(Box::pin(async {
        for events in [1, 2] {
            let pause = Pause::new();
            let model = ScriptedProvider::new().then(
                Reply::text("PRIVATE-partial")
                    .usage(Usage::new(12, 7).cache_write_tokens(0))
                    .pause_after(events, pause.clone()),
            );
            let runtime = Runtime::builder()
                .store(MemoryStore::new())
                .model_provider(model.clone())
                .agent(Agent::builder("assistant").model("scripted").build()?)
                .build()
                .await?;
            let handle = runtime.run(request(&ThreadId::generate())).await?;
            pause.entered().await;
            handle.cancel().await?;
            assert_eq!(handle.wait().await?.outcome, Outcome::Cancelled);
            pause.release();
            runtime.shutdown().await;
            model.assert_done();
        }
        Ok(())
    }))
    .await?;
    let models = named(&spans, "stonetread.model");
    assert_eq!(models.len(), 2);
    assert!(models.iter().all(|m| text(m, OUTCOME) == "cancelled"));
    assert_eq!(text(models[0], SOURCE), "estimated");
    assert!(attr(models[0], "stonetread.usage.estimated.input_tokens").is_some());
    for key in [INPUT, OUTPUT, READ, WRITE] {
        assert!(attr(models[0], key).is_none());
    }
    assert_eq!(text(models[1], SOURCE), "provider");
    assert_eq!(attr(models[1], WRITE), Some(&Value::I64(0)));
    assert!(attr(models[1], READ).is_none());
    Ok(())
}

#[tokio::test]
async fn a_takeover_links_a_second_attempt_without_another_agent_invocation() -> anyhow::Result<()>
{
    let spans = capture(Box::pin(async {
        let clock = ClockOffset::new();
        let store = MemoryStore::with_clock(clock.clone());
        let pause = Pause::new();
        let model = ScriptedProvider::new()
            .then(Reply::text("PRIVATE-cut").pause_after(1, pause.clone()))
            .then(Reply::text("recovered").usage(Usage::new(6, 3)));
        let worker = || {
            Runtime::builder()
                .store(store.clone())
                .clock(clock.clone())
                .manual_ticks()
                .model_provider(model.clone())
                .agent(
                    Agent::builder("assistant")
                        .model("scripted")
                        .build()
                        .unwrap(),
                )
                .build()
        };
        let a = worker().await?;
        let run = a.run(request(&ThreadId::generate())).await?;
        pause.entered().await;
        a.test_control().tick_flush().await;
        a.test_control().kill().await;
        pause.release();
        let b = worker().await?;
        clock.advance(Duration::from_secs(17));
        b.test_control().tick_sweep().await;
        assert_eq!(run.wait().await?.text(), "recovered");
        b.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let runs = named(&spans, "stonetread.run");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs.iter().filter(|r| attr(r, OP).is_some()).count(), 1);
    let resumed = runs.iter().find(|r| text(r, "attempt") == "2").unwrap();
    let takeover = named(&spans, "stonetread.takeover");
    assert!(
        resumed
            .links
            .iter()
            .any(|l| takeover.iter().any(|s| s.span_context == l.span_context))
    );
    let models = named(&spans, "stonetread.model");
    assert_eq!(models.len(), 2);
    assert_eq!(
        models.iter().filter(|s| attr(s, INPUT).is_some()).count(),
        1
    );
    assert_eq!(models[1].parent_span_id, resumed.span_context.span_id());
    Ok(())
}

#[tokio::test]
async fn a_retry_before_output_has_one_generation_with_the_reported_model() -> anyhow::Result<()> {
    use axum::{
        Router,
        http::{StatusCode, header},
        routing::post,
    };
    let sends = Arc::new(AtomicUsize::default());
    let seen = sends.clone();
    let route = post(move || async move {
        if seen.fetch_add(1, Ordering::Relaxed) == 0 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "0")],
                "PRIVATE-error".to_owned(),
            );
        }
        let output = json!({"model":"served-2026","choices":[{"delta":{"content":"PRIVATE-answer"},"finish_reason":"stop"}]});
        let usage = json!({"usage":{"prompt_tokens":100,"completion_tokens":12,"prompt_tokens_details":{"cached_tokens":60,"cache_write_tokens":10}}});
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {output}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
        )
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route("/chat/completions", route);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let spans = capture(Box::pin(async {
        let model =
            stonetread::OpenAiCompatible::new("fixture", url, "PRIVATE-key")?.max_retries(1);
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model)
            .agent(Agent::builder("assistant").model("fixture:alias").build()?)
            .build()
            .await?;
        assert_eq!(
            runtime
                .run(request(&ThreadId::generate()))
                .await?
                .wait()
                .await?
                .outcome,
            Outcome::Succeeded
        );
        runtime.shutdown().await;
        Ok(())
    }))
    .await?;
    server.abort();
    assert_eq!(sends.load(Ordering::Relaxed), 2);
    let models = named(&spans, "stonetread.model");
    assert_eq!(models.len(), 1);
    let model = models[0];
    assert_eq!(text(model, "gen_ai.request.model"), "alias");
    assert_eq!(text(model, "gen_ai.response.model"), "served-2026");
    assert_eq!(
        attr(model, "stonetread.model.retries"),
        Some(&Value::I64(1))
    );
    assert_eq!(attr(model, INPUT), Some(&Value::I64(100)));
    assert_eq!(attr(model, WRITE), Some(&Value::I64(10)));
    Ok(())
}
/// The response model and token counters survive the buffered path. Error
/// details and an endpoint echoing an application header are not attributes.
#[tokio::test]
async fn chat_json_observes_usage_without_recording_transport_data() -> anyhow::Result<()> {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use stonetread::{ChatOptions, OpenAiCompatible};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let handler = post(
        |headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
            let tag = headers["x-catalog"].to_str().unwrap();
            assert_eq!(tag, "PRIVATE-route");
            assert_eq!(body["stream"], false);
            if body["model"] == "busy" {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error":{"message":tag,"code":"PRIVATE-code"}})),
                );
            }
            let model = if body["model"] == "mirror" {
                tag
            } else {
                "served-local"
            };
            (
                StatusCode::OK,
                Json(json!({
                    "model":model,"choices":[{"index":0,"message":{"role":"assistant","content":"PRIVATE-response"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":15,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4,"cache_write_tokens":2}}
                })),
            )
        },
    );
    let app = Router::new().route("/chat/completions", handler);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let spans = capture(Box::pin(async {
        let options = ChatOptions::new()
            .header("x-catalog", "PRIVATE-route")?
            .json_model("normal")
            .json_model("mirror")
            .json_model("busy");
        let model = OpenAiCompatible::new("fixture", url, "PRIVATE-key")?.chat_options(options)?;
        let mut builder = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model);
        for variant in ["normal", "mirror", "busy"] {
            builder = builder.agent(
                Agent::builder(variant)
                    .model(format!("fixture:{variant}"))
                    .build()?,
            );
        }
        let rt = builder.build().await?;
        for variant in ["normal", "mirror", "busy"] {
            let run = RunRequest::new(ThreadId::generate(), variant)
                .message(Message::user("PRIVATE-ticket"));
            let outcome = rt.run(run).await?.wait().await?.outcome;
            if variant == "busy" {
                assert!(matches!(outcome, Outcome::Failed(_)));
            } else {
                assert_eq!(outcome, Outcome::Succeeded);
            }
        }
        rt.shutdown().await;
        Ok(())
    }))
    .await?;
    server.abort();
    let calls = named(&spans, "stonetread.model");
    assert_eq!(calls.len(), 3);
    for call in calls {
        let requested = text(call, "gen_ai.request.model");
        if requested == "normal" {
            assert_eq!(text(call, "gen_ai.response.model"), "served-local");
        } else {
            assert!(attr(call, "gen_ai.response.model").is_none());
        }
        if requested != "busy" {
            for (key, value) in [(INPUT, 15), (OUTPUT, 3), (READ, 4), (WRITE, 2)] {
                assert_eq!(attr(call, key), Some(&Value::I64(value)));
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn admission_classifies_pre_run_refusals_without_exporting_input() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new().then_text("ok");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(Agent::builder("desk").model("scripted").build()?)
            .build()
            .await?;
        let submit = RunRequest::new("PRIVATE-room", "desk")
            .run_id("first")
            .message(Message::user("PRIVATE-content").id("PRIVATE-message"));
        runtime.run(submit.clone()).await?.wait().await?;
        runtime.run(submit.clone()).await?.wait().await?;
        let changed = submit
            .clone()
            .run_id("second")
            .agent_instance("PRIVATE-owner");
        assert!(
            runtime
                .run(changed)
                .await
                .unwrap_err()
                .is_instance_binding_conflict()
        );
        assert!(
            runtime
                .run(submit.clone().run_id("PRIVATE-id invalid"))
                .await
                .is_err()
        );
        runtime.shutdown().await;
        assert!(runtime.run(submit).await.is_err());
        model.assert_done();
        Ok(())
    }))
    .await?;

    let admissions = named(&spans, "stonetread.admission");
    assert_eq!(named(&spans, "stonetread.run").len(), 1);
    assert_eq!(named(&spans, "stonetread.model").len(), 1);
    let expected = [
        ("accepted", None),
        ("replayed", None),
        ("rejected", Some("instance_binding_conflict")),
        ("rejected", Some("invalid_input")),
        ("failed", Some("runtime_unavailable")),
    ];
    assert_eq!(admissions.len(), expected.len());
    for (span, (outcome, reason)) in admissions.iter().zip(expected) {
        assert_eq!(text(span, "stonetread.admission.kind"), "run");
        assert_eq!(text(span, OUTCOME), outcome);
        assert!(attr(span, OP).is_none() && attr(span, "run_id").is_none());
        let reason_key = "stonetread.admission.reason";
        match reason {
            Some(reason) => {
                assert_eq!(text(span, reason_key), reason);
                assert_eq!(text(span, "error.type"), reason);
                assert!(matches!(
                    span.status,
                    opentelemetry::trace::Status::Error { .. }
                ));
            }
            None => assert!(attr(span, reason_key).is_none()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn admission_counts_one_span_per_submission_including_replays() -> anyhow::Result<()> {
    use stonetread::{ExternalMessage, ToolInvocation};

    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new().then_text("ok").then_text("done");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(
                Agent::builder("desk")
                    .model("scripted")
                    .collaboration(Collaboration::new())
                    .tool(weekday)
                    .build()?,
            )
            .build()
            .await?;
        let thread = ThreadId::generate();
        let by = Author::user("PRIVATE-user");
        for _ in 0..2 {
            runtime
                .accept_message(
                    &thread,
                    "desk",
                    &by,
                    ExternalMessage::new("mail", "m", "PRIVATE-message"),
                )
                .await?
                .run
                .wait()
                .await?;
            runtime
                .start_task(TaskRequest::new(
                    &thread,
                    "desk",
                    &by,
                    "task",
                    "PRIVATE-task",
                ))
                .await?
                .wait()
                .await?;
            let call = ToolInvocation::new("tool", "desk", by.clone(), "weekday", json!({}))?;
            runtime.invoke_tool(call).await?.wait().await?;
        }
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let admissions: Vec<_> = named(&spans, "stonetread.admission")
        .into_iter()
        .map(|s| (text(s, "stonetread.admission.kind"), text(s, OUTCOME)))
        .collect();
    assert_eq!(
        admissions,
        [
            ("external_message", "accepted"),
            ("task", "accepted"),
            ("tool_invocation", "accepted"),
            ("external_message", "replayed"),
            ("task", "replayed"),
            ("tool_invocation", "replayed"),
        ]
    );
    Ok(())
}

fn linked(run: &SpanData, origin: &SpanData) -> bool {
    run.links
        .iter()
        .any(|link| link.span_context == origin.span_context)
}

#[tokio::test]
async fn a_local_queue_links_the_original_admission_not_the_replay() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let paused = Pause::new();
        let model = ScriptedProvider::new()
            .then(Reply::text("first").pause_after(0, paused.clone()))
            .then_text("second");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(Agent::builder("assistant").model("scripted").build()?)
            .build()
            .await?;
        let thread = ThreadId::generate();
        let first = runtime.run(request(&thread).run_id("first")).await?;
        paused.entered().await;
        let second = request(&thread).run_id("second");
        let queued = runtime.run(second.clone()).await?;
        let retry = runtime.run(second).await?;
        assert_eq!(queued.run_ref(), retry.run_ref());
        paused.release();
        assert_eq!(first.wait().await?.text(), "first");
        assert_eq!(queued.wait().await?.text(), "second");
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let admissions = named(&spans, "stonetread.admission");
    assert_eq!(admissions.len(), 3);
    assert_eq!(text(admissions[2], OUTCOME), "replayed");
    let runs = named(&spans, "stonetread.run");
    let second = runs
        .into_iter()
        .find(|run| text(run, "run_id") == "second")
        .unwrap();
    assert!(linked(second, admissions[1]));
    assert!(!linked(second, admissions[2]));
    assert!(!linked(second, admissions[0]));
    Ok(())
}

#[tokio::test]
async fn background_work_links_each_root_and_child_run_to_its_own_source() -> anyhow::Result<()> {
    let spans = capture(Box::pin(async {
        let model = ScriptedProvider::new()
            .script(
                "chat",
                [
                    Reply::call("start_task", json!({"instruction":"PRIVATE-check stock"})),
                    Reply::text("Working on it."),
                ],
            )
            .script(
                "lead",
                [
                    Reply::call(
                        "spawn_agent",
                        json!({"agent":"stock", "task":"PRIVATE-count crates"}),
                    ),
                    Reply::call(
                        "wait_agent",
                        json!({"tasks":[], "mode":"all", "timeout_ms":30_000}),
                    ),
                    Reply::text("Two left."),
                ],
            )
            .script("stock", [Reply::text("PRIVATE-two")]);
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(
                Agent::builder("chat")
                    .model("scripted:chat")
                    .background_agent("lead")
                    .build()?,
            )
            .agent(
                Agent::builder("lead")
                    .model("scripted:lead")
                    .collaboration(Collaboration::new())
                    .subagent(Subagent::new("stock").description("Count crates."))
                    .build()?,
            )
            .agent(Agent::builder("stock").model("scripted:stock").build()?)
            .build()
            .await?;
        let thread = ThreadId::generate();
        let chat = RunRequest::new(&thread, "chat")
            .message(Message::user("PRIVATE-quantity?").author("user:1"));
        assert_eq!(
            runtime.run(chat).await?.wait().await?.text(),
            "Working on it."
        );
        let root = runtime
            .tasks(&thread)
            .await?
            .into_iter()
            .find(|task| task.parent_id.is_none())
            .unwrap();
        let task = runtime.task_handle(&thread, &root.id).await?;
        let done = task.wait().await?;
        assert_eq!(done.result.as_deref(), Some("Two left."), "{done:?}");
        runtime.shutdown().await;
        model.assert_done();
        Ok(())
    }))
    .await?;
    let runs = named(&spans, "stonetread.run");
    let tools = named(&spans, "stonetread.tool.execute");
    let tool = |name| {
        *tools
            .iter()
            .find(|t| text(t, "gen_ai.tool.name") == name)
            .unwrap()
    };
    let admission = named(&spans, "stonetread.admission")
        .into_iter()
        .find(|a| text(a, "stonetread.admission.kind") == "task")
        .unwrap();
    assert_eq!(
        admission.parent_span_id,
        tool("start_task").span_context.span_id()
    );
    let spawn = tool("spawn_agent");
    let lead = runs
        .iter()
        .find(|r| r.span_context.trace_id() == spawn.span_context.trace_id())
        .unwrap();
    assert_eq!(text(lead, "agent"), "lead");
    assert!(linked(lead, admission));
    let stock = runs.iter().find(|r| text(r, "agent") == "stock").unwrap();
    assert_ne!(stock.span_context.trace_id(), spawn.span_context.trace_id());
    assert!(linked(stock, spawn));
    assert!(!linked(stock, admission));
    Ok(())
}
