//! Export StoneTread spans with an application-owned OpenTelemetry provider.
//!
//! Enable `telemetry` to use [`layer`] with an existing SDK provider, or `otlp`
//! for the HTTP exporter. No subscriber or global provider is installed by StoneTread.
//! If the application already exports all tracing spans, keep its existing layer.
//!
//! ```no_run
//! # #[cfg(feature = "otlp")]
//! # fn main() -> anyhow::Result<()> {
//! use stonetread::telemetry;
//! use tracing_subscriber::prelude::*;
//!
//! let provider = telemetry::otlp_http("assistant", "http://127.0.0.1:4318/v1/traces")?;
//! tracing_subscriber::registry().with(telemetry::layer(&provider)).try_init()?;
//! // Start the application and shut down its Runtime before flushing the exporter.
//! provider.shutdown()?;
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "otlp"))]
//! # fn main() {}
//! ```

use opentelemetry::trace::TracerProvider as _;
pub use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::Subscriber;
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};

/// Trace the framework's named spans, excluding log events and unrelated spans.
///
/// Run IDs and attempt numbers are trace attributes. The layer omits source locations
/// and thread names. Attach it to the subscriber used by all Runtime workers.
///
/// The [GenAI v0.1.0 conventions](https://github.com/open-telemetry/semantic-conventions-genai/tree/v0.1.0/docs/gen-ai)
/// are in development. Count operations by `gen_ai.operation.name`. The
/// `stonetread.tool` batch can include pending approvals, while each
/// `stonetread.tool.execute` span describes one server-side attempt.
/// Only provider-reported numeric usage goes to `gen_ai.usage.*`.
/// Choose non-sensitive IDs and names for all traced resources.
#[must_use]
pub fn layer<S>(provider: &SdkTracerProvider) -> impl Layer<S> + use<S>
where
    S: Subscriber + for<'span> LookupSpan<'span> + 'static,
{
    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("stonetread"))
        .with_location(false)
        .with_threads(false)
        .with_target(false)
        .with_tracked_inactivity(false)
        .with_filter(filter_fn(|metadata| {
            metadata.is_span()
                && metadata.name().starts_with("stonetread.")
                && matches!(
                    metadata.target().split("::").next(),
                    Some("stonetread_engine" | "stonetread")
                )
        }))
}

/// Build an OTLP HTTP/protobuf provider with the SDK's background batch processor.
///
/// Pass the full traces endpoint, including the path (usually `/v1/traces`).
/// Keep the returned provider alive. After the Runtime stops, call
/// [`SdkTracerProvider::shutdown`] from a blocking thread to flush pending spans.
#[cfg(feature = "otlp")]
pub fn otlp_http(
    service_name: impl Into<String>,
    endpoint: impl Into<String>,
) -> Result<SdkTracerProvider, opentelemetry_otlp::ExporterBuildError> {
    use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig};
    use opentelemetry_sdk::Resource;

    let exporter = SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_endpoint(endpoint)
        .build()?;
    let resource = Resource::builder()
        .with_service_name(service_name.into())
        .build();
    Ok(SdkTracerProvider::builder()
        .with_resource(resource)
        .with_batch_exporter(exporter)
        .build())
}
