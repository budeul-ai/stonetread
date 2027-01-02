//! End-to-end exporter checks with a real Runtime and a local model.
#![cfg(feature = "telemetry")]
#![allow(clippy::unwrap_used)]

#[path = "telemetry/gen_ai.rs"]
mod gen_ai;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};
use stonetread::prelude::*;
use stonetread::telemetry::{self, SdkTracerProvider};
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{
    FinishedRun, ObserverError, Outcome, RunObserver,
    callbacks::BoxFuture,
    dispatch::{DispatchPlan, DispatchStatus},
};
use tracing_subscriber::prelude::*;

#[derive(Debug, Default, Clone)]
struct Collector(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Collector {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0.lock().unwrap().extend(batch);
        std::future::ready(Ok(()))
    }
}

/// Get the weekday.
#[tool]
async fn weekday() -> ToolResult<String> {
    Ok("Friday".to_owned())
}

async fn run_with_tool() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("weekday", serde_json::json!({}))
        .then_text("See you on Friday.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(weekday)
                .build()?,
        )
        .build()
        .await?;
    let request = RunRequest::new("meeting", "assistant")
        .run_id("trace-meeting")
        .message(Message::user("private-prompt-sentinel"));
    let result = runtime.run(request).await?.wait().await?;
    runtime.shutdown().await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "See you on Friday.");
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_scoped_layer_exports_only_framework_spans_and_preserves_the_trace() -> anyhow::Result<()>
{
    let collector = Collector::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(collector.clone())
        .build();
    {
        let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::info_span!("stonetread.app").in_scope(|| tracing::info!("app-only event"));
        run_with_tool().await?;
    }
    // An application owns its subscriber. Uninstalling the scoped subscriber disables export.
    let count = collector.0.lock().unwrap().len();
    run_with_tool().await?;
    provider.shutdown()?;
    let spans = collector.0.lock().unwrap();
    assert_eq!(spans.len(), count);
    assert!(spans.iter().all(|span| span.name != "stonetread.app"));
    assert!(!format!("{spans:?}").contains("private-prompt-sentinel"));
    let run = spans
        .iter()
        .find(|span| span.name == "stonetread.run")
        .unwrap();
    for (key, value) in [("run_id", "trace-meeting"), ("attempt", "1")] {
        assert!(
            run.attributes.iter().any(|attribute| {
                attribute.key.as_str() == key && attribute.value.to_string() == value
            }),
            "{key} missing from {:?}",
            run.attributes
        );
    }
    let call_ids: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "stonetread.model")
        .flat_map(|span| &span.attributes)
        .filter(|attr| attr.key.as_str() == "model_call_id")
        .map(|attr| attr.value.to_string())
        .collect();
    assert_eq!(call_ids, ["1", "2"]);
    for (name, expected) in [("stonetread.model", 2), ("stonetread.tool", 1)] {
        let children: Vec<_> = spans.iter().filter(|s| s.name == name).collect();
        assert_eq!(children.len(), expected);
        for child in children {
            assert_eq!(child.span_context.trace_id(), run.span_context.trace_id());
            assert_eq!(child.parent_span_id, run.span_context.span_id());
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_background_run_links_to_admission_without_holding_the_request_open() -> anyhow::Result<()>
{
    use opentelemetry::trace::{SpanId, TracerProvider as _};
    use stonetread::testing::Pause;
    use tracing::Instrument;

    let collector = Collector::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(collector.clone())
        .build();
    // Include the application's spans too, as when the app supplies its own layer.
    let layer = tracing_opentelemetry::layer().with_tracer(provider.tracer("app"));
    let subscriber = tracing_subscriber::registry().with(layer);
    let _guard = tracing::subscriber::set_default(subscriber);
    let hold = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("ok").pause_after(0, hold.clone()));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .build()
        .await?;
    let handle = runtime
        .run(RunRequest::new("meeting", "assistant").message(Message::user("hi")))
        .instrument(tracing::info_span!("app.request"))
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), hold.entered()).await?;
    let admission = {
        let spans = collector.0.lock().unwrap();
        let request = spans.iter().find(|s| s.name == "app.request").unwrap();
        let schedule = spans
            .iter()
            .find(|s| s.name == "stonetread.schedule")
            .unwrap();
        let origin = spans
            .iter()
            .find(|s| s.name == "stonetread.admission")
            .unwrap();
        assert_eq!(origin.parent_span_id, request.span_context.span_id());
        assert_eq!(schedule.parent_span_id, origin.span_context.span_id());
        assert!(spans.iter().all(|s| s.name != "stonetread.run"));
        schedule.span_context.clone()
    };
    hold.release();
    assert_eq!(handle.wait().await?.outcome, Outcome::Succeeded);
    runtime.shutdown().await;
    provider.shutdown()?;
    let spans = collector.0.lock().unwrap();
    let run = spans.iter().find(|s| s.name == "stonetread.run").unwrap();
    assert_eq!(run.parent_span_id, SpanId::INVALID);
    assert!(run.links.iter().any(|link| link.span_context == admission));
    Ok(())
}

#[tokio::test]
async fn an_interrupted_dispatch_traces_admission_resumption_and_delivery() -> anyhow::Result<()> {
    struct Sink;
    impl RunObserver for Sink {
        fn run_finished<'a>(
            &'a self,
            _: &'a Runtime,
            _: &'a FinishedRun,
        ) -> BoxFuture<'a, Result<(), ObserverError>> {
            Box::pin(std::future::ready(Ok(())))
        }
    }

    let collector = Collector::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(collector.clone())
        .build();
    let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
    let _guard = tracing::subscriber::set_default(subscriber);
    let model = ScriptedProvider::new()
        .then_call("weekday", serde_json::json!({}))
        .then_text("Friday")
        .then_text("Meeting Friday.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .observer("timeline", Sink)
        .agent(
            Agent::builder("search")
                .model("scripted")
                .tool(weekday().approval())
                .build()?,
        )
        .agent(Agent::builder("summary").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let author = Author::user("sam");
    let msg = Message::user("Check the meeting date")
        .id("m1")
        .author(author.clone());
    let job = runtime
        .dispatch(
            &thread,
            msg,
            DispatchPlan::start("search").then_on_success("summary"),
        )
        .await?;
    let waiting = job.wait().await?;
    assert_eq!(waiting.status, DispatchStatus::WaitingInput);
    assert!(
        !collector
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.name == "stonetread.tool.execute")
    );
    let id = waiting.steps[0].run_id.clone().unwrap();
    let handle = runtime.run_handle(&RunRef::new(&thread, id));
    let Outcome::Interrupted(asks) = handle.wait().await?.outcome else {
        panic!("expected a blocking question");
    };
    runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &author)
        .await?;
    assert_eq!(job.wait().await?.status, DispatchStatus::Succeeded);
    stonetread::testing::observers_delivered(&runtime).await?;
    runtime.shutdown().await;
    model.assert_done();
    provider.shutdown()?;

    let spans = collector.0.lock().unwrap();
    for name in [
        "stonetread.dispatch",
        "stonetread.schedule",
        "stonetread.answer",
        "stonetread.observer",
    ] {
        assert!(spans.iter().any(|s| s.name == name), "missing {name}");
    }
    assert_eq!(
        spans
            .iter()
            .filter(|s| s.name == "stonetread.tool.execute")
            .count(),
        1
    );
    for delivery in spans.iter().filter(|s| s.name == "stonetread.observer") {
        assert!(
            delivery
                .attributes
                .iter()
                .any(|attr| attr.key.as_str() == "failures" && attr.value.as_str() == "0")
        );
    }
    assert_eq!(
        spans.iter().filter(|s| s.name == "stonetread.run").count(),
        3
    );
    Ok(())
}

#[tokio::test]
async fn exporter_failure_does_not_fail_or_repeat_the_run() -> anyhow::Result<()> {
    use opentelemetry_sdk::error::OTelSdkError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct Unavailable(Arc<AtomicUsize>);

    impl SpanExporter for Unavailable {
        fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
            self.0.fetch_add(batch.len(), Ordering::Relaxed);
            std::future::ready(Err(OTelSdkError::InternalFailure(
                "collector offline".into(),
            )))
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(Unavailable(attempts.clone()))
        .build();
    let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
    let _guard = tracing::subscriber::set_default(subscriber);
    run_with_tool().await?;
    provider.shutdown()?;
    assert!(attempts.load(Ordering::Relaxed) > 0);
    Ok(())
}

#[cfg(feature = "otlp")]
#[tokio::test]
async fn sends_otlp_protobuf_to_the_configured_http_path_on_shutdown() -> anyhow::Result<()> {
    use axum::body::Bytes;
    use axum::http::{HeaderMap, header};
    use axum::{Router, routing::post};
    use opentelemetry_proto::tonic::{
        collector::trace::v1::ExportTraceServiceRequest, common::v1::any_value::Value,
    };
    use prost::Message as _;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/tenant/v1/traces", listener.local_addr()?);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/tenant/v1/traces",
        post(move |headers: HeaderMap, data: Bytes| async move {
            tx.send((headers, data)).unwrap();
            (
                [(header::CONTENT_TYPE, "application/x-protobuf")],
                Bytes::new(),
            )
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let provider = telemetry::otlp_http("meeting-service", endpoint)?;
    {
        let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
        let _guard = tracing::subscriber::set_default(subscriber);
        run_with_tool().await?;
    }
    tokio::task::spawn_blocking(move || provider.shutdown()).await??;
    server.abort();
    let mut bytes = Vec::new();
    let mut measurements = 0;
    while let Ok((headers, batch)) = rx.try_recv() {
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-protobuf");
        bytes.extend_from_slice(&batch);
        let request = ExportTraceServiceRequest::decode(batch)?;
        for span in request
            .resource_spans
            .into_iter()
            .flat_map(|r| r.scope_spans)
            .flat_map(|s| s.spans)
        {
            for attr in span.attributes {
                if attr.key == "gen_ai.usage.input_tokens" {
                    assert_eq!(span.name, "stonetread.model");
                    assert!(matches!(
                        attr.value.and_then(|v| v.value),
                        Some(Value::IntValue(_))
                    ));
                    measurements += 1;
                }
            }
        }
    }
    assert_eq!(measurements, 2);
    assert!(!String::from_utf8_lossy(&bytes).contains("private-prompt-sentinel"));
    for field in [
        "meeting-service",
        "trace-meeting",
        "stonetread.admission",
        "stonetread.admission.kind",
        "stonetread.run",
        "stonetread.model",
        "stonetread.tool",
        "stonetread.tool.execute",
        "invoke_agent",
        "chat",
        "execute_tool",
        "gen_ai.usage.input_tokens",
    ] {
        assert!(
            bytes.windows(field.len()).any(|s| s == field.as_bytes()),
            "missing {field}"
        );
    }
    Ok(())
}

async fn measure_runs() -> anyhow::Result<u128> {
    let model = ScriptedProvider::new();
    for _ in 0..200 {
        model.queue(Reply::text("OK"));
    }
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .build()
        .await?;
    let now = Instant::now();
    for _ in 0..200 {
        let request =
            RunRequest::new(ThreadId::generate(), "assistant").message(Message::user("Hello"));
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.text(), "OK");
    }
    let elapsed = now.elapsed().as_micros();
    runtime.shutdown().await;
    model.assert_done();
    Ok(elapsed)
}

#[ignore = "local performance comparison, run with --ignored --nocapture"]
#[tokio::test]
async fn tracing_cost() -> anyhow::Result<()> {
    for round in 0..7 {
        for enabled in [round % 2 == 0, round % 2 != 0] {
            let collector = Collector::default();
            let provider = SdkTracerProvider::builder()
                .with_simple_exporter(collector.clone())
                .build();
            let guard = enabled.then(|| {
                let subscriber = tracing_subscriber::registry().with(telemetry::layer(&provider));
                tracing::subscriber::set_default(subscriber)
            });
            let elapsed = measure_runs().await?;
            drop(guard);
            provider.shutdown()?;
            let spans = collector.0.lock().unwrap();
            let runs = spans.iter().filter(|s| s.name == "stonetread.run").count();
            assert_eq!(runs, if enabled { 200 } else { 0 });
            let admissions = spans
                .iter()
                .filter(|s| s.name == "stonetread.admission")
                .count();
            assert_eq!(admissions, runs);
            println!(
                "round={round} enabled={enabled} spans={} elapsed200_us={elapsed}",
                spans.len()
            );
        }
    }
    Ok(())
}
