//! `GenAI` span fields shared by the agent loop, compaction and tools.
//! Only record identifiers and bounded outcomes. In particular, provider errors
//! may contain the response body, and a tool error may echo its arguments.

use stonetread_core::{ResolvedModel, RunStatus, Usage, UsageSource};
use tracing::{Span, field::Empty};

use crate::body::RunEnd;

/// Reject URLs, arbitrary descriptions and oversized labels in new name fields.
pub(crate) fn identifier(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 256
        && !value.contains("://")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.:/".contains(&c)))
    .then_some(value)
}

pub(crate) fn agent(name: &str) {
    let span = Span::current();
    if span
        .metadata()
        .is_some_and(|m| m.name() == "stonetread.run")
    {
        span.record("gen_ai.operation.name", "invoke_agent");
        span.record("gen_ai.agent.name", identifier(name));
    }
}

pub(crate) fn run_end(end: &RunEnd) {
    let state = match end {
        RunEnd::Finished(result) => result.status.as_str(),
        RunEnd::Released => "released",
        RunEnd::Lost => "lost",
    };
    let failed = matches!(end, RunEnd::Finished(result) if result.status == RunStatus::Failed);
    outcome(&Span::current(), state, failed);
}

pub(crate) fn outcome(span: &Span, state: &'static str, failed: bool) {
    span.record("stonetread.outcome", state);
    if failed {
        span.record("error.type", state);
        span.record("otel.status_code", "ERROR");
    }
}

pub(crate) fn model(id: u64, model: &ResolvedModel, purpose: &'static str) -> Span {
    tracing::info_span!(
        "stonetread.model",
        model_call_id = id,
        otel.kind = "client",
        stonetread.model.purpose = purpose,
        stonetread.model.retries = Empty,
        gen_ai.operation.name = Empty,
        gen_ai.provider.name = identifier(model.provider.name()),
        gen_ai.request.model = identifier(&model.model),
        gen_ai.response.model = Empty,
        gen_ai.usage.input_tokens = Empty,
        gen_ai.usage.output_tokens = Empty,
        gen_ai.usage.cache_read.input_tokens = Empty,
        gen_ai.usage.cache_write.input_tokens = Empty,
        stonetread.usage.source = Empty,
        stonetread.usage.estimated.input_tokens = Empty,
        stonetread.usage.estimated.output_tokens = Empty,
        stonetread.outcome = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    )
}

/// Mark a logical inference only once the provider is actually called.
pub(crate) fn dispatched(model: &ResolvedModel) {
    let span = Span::current();
    if span
        .metadata()
        .is_some_and(|m| m.name() == "stonetread.model")
    {
        span.record(
            "gen_ai.operation.name",
            identifier(model.provider.inference_operation()),
        );
    }
}

/// OTLP integers are signed. tracing-opentelemetry formats u64 as strings.
/// Omit an unrepresentable value rather than silently clamping it.
pub(crate) fn usage(span: &Span, usage: Usage) {
    if span.is_disabled() {
        return;
    }
    let source = match usage.source {
        UsageSource::Provider => "provider",
        UsageSource::Estimated => "estimated",
        UsageSource::Mixed => "mixed",
        _ => "unknown",
    };
    span.record("stonetread.usage.source", source);
    let count = |name, value| {
        if let Ok(value) = i64::try_from(value) {
            span.record(name, value);
        }
    };
    match usage.source {
        UsageSource::Provider => {
            count("gen_ai.usage.input_tokens", usage.input_tokens);
            count("gen_ai.usage.output_tokens", usage.output_tokens);
            if let Some(tokens) = usage.cache_read() {
                count("gen_ai.usage.cache_read.input_tokens", tokens);
            }
            if let Some(tokens) = usage.cache_write() {
                count("gen_ai.usage.cache_write.input_tokens", tokens);
            }
        }
        UsageSource::Estimated => {
            count(
                "stonetread.usage.estimated.input_tokens",
                usage.input_tokens,
            );
            count(
                "stonetread.usage.estimated.output_tokens",
                usage.output_tokens,
            );
        }
        _ => {}
    }
}
