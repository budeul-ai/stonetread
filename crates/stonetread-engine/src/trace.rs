//! Admission spans and optional causal links between spans with independent lifetimes.
//! Never retain an open span, parent context, trace state or baggage.

use futures::FutureExt;
use serde::{Deserialize, Serialize};
use stonetread_core::{Error, ErrorCode, Result};
use tracing::{Instrument, field::Empty};

/// The private task revision keeps these IDs even on workers without telemetry.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) struct Link([u8; 16], [u8; 8]);

#[cfg(feature = "telemetry")]
mod enabled {
    use super::Link;
    use indexmap::IndexMap;
    use opentelemetry::trace::{
        SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState,
    };
    use std::sync::{Mutex, PoisonError};
    use stonetread_core::{RunRecord, RunRef};
    use time::UtcDateTime;
    use tracing::Span;
    use tracing_opentelemetry::OpenTelemetrySpanExt;

    impl Link {
        pub(crate) fn current() -> Option<Self> {
            let context = Span::current().context();
            let span = context.span();
            let source = span.span_context();
            (source.is_valid() && source.is_sampled())
                .then(|| Self(source.trace_id().to_bytes(), source.span_id().to_bytes()))
        }

        pub(crate) fn attach(self, span: &Span) {
            span.add_link(SpanContext::new(
                TraceId::from_bytes(self.0),
                SpanId::from_bytes(self.1),
                TraceFlags::SAMPLED,
                false,
                TraceState::default(),
            ));
        }
    }

    /// Conversation runs have no private task revision. Keep a bounded hint
    /// until local start. Eviction and handover cannot affect scheduling.
    #[derive(Default)]
    pub(crate) struct PendingLinks(Mutex<IndexMap<RunRef, (UtcDateTime, Link)>>);

    impl PendingLinks {
        pub(crate) fn remember(&self, run: &RunRecord) {
            const CAPACITY: usize = 4096;
            let Some(link) = Link::current() else { return };
            let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.len() == CAPACITY {
                pending.shift_remove_index(0);
            }
            pending
                .entry(run.run_ref())
                .or_insert((run.created_at, link));
        }

        pub(crate) fn take(&self, run: &RunRef, created: UtcDateTime) -> Option<Link> {
            let (at, link) = self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .swap_remove(run)?;
            (at == created).then_some(link)
        }

        pub(crate) fn forget(&self, runs: &[RunRef]) {
            let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            for run in runs {
                pending.swap_remove(run);
            }
        }
    }
}

#[cfg(feature = "telemetry")]
pub(crate) use enabled::PendingLinks;

/// Observe a single host submission, including validation before a run exists.
/// Whether the store reattached an existing request is supplied by the write,
/// never inferred from the returned run's current state or an extra read.
pub(crate) fn admission<T>(
    kind: &'static str,
    submit: impl Future<Output = Result<(T, bool)>>,
) -> impl Future<Output = Result<T>> {
    let span = tracing::info_span!(
        "stonetread.admission",
        stonetread.admission.kind = kind,
        stonetread.outcome = Empty,
        stonetread.admission.reason = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    );
    submit
        .instrument(span.clone())
        .map(move |result| match result {
            Ok((value, replayed)) => {
                let outcome = if replayed { "replayed" } else { "accepted" };
                span.record("stonetread.outcome", outcome);
                Ok(value)
            }
            Err(error) => {
                let (outcome, reason) = classify(&error);
                span.record("stonetread.admission.reason", reason);
                span.record("error.type", reason);
                span.record("otel.status_code", "ERROR");
                span.record("stonetread.outcome", outcome);
                Err(error)
            }
        })
}

// A failed call does not prove that nothing was stored. Never export the
// message or source: validation errors can quote IDs and submitted values.
fn classify(error: &Error) -> (&'static str, &'static str) {
    match error.code() {
        ErrorCode::InvalidArgument if error.is_instance_binding_conflict() => {
            ("rejected", "instance_binding_conflict")
        }
        ErrorCode::InvalidId
        | ErrorCode::InvalidArgument
        | ErrorCode::AgentNotFound
        | ErrorCode::SkillNotFound
        | ErrorCode::QuestionNotPending => ("rejected", "invalid_input"),
        ErrorCode::AnswerNotAllowed | ErrorCode::ToolsetUnauthorized => {
            ("rejected", "permission_denied")
        }
        ErrorCode::ThreadArchived | ErrorCode::ThreadDeleted | ErrorCode::ThreadNotFound => {
            ("rejected", "thread_unavailable")
        }
        ErrorCode::StoreFailed => ("failed", "store_unavailable"),
        ErrorCode::ShutDown => ("failed", "runtime_unavailable"),
        _ => ("failed", "other"),
    }
}
