//! Async function adapters for the three application hooks.
//!
//! Use a free `async fn` to borrow the supplied arguments across `.await`. A closure can
//! clone captured state into its future. The adapters neither spawn tasks nor copy a run's
//! messages, so cancellation and errors follow the same path as a trait implementation.

pub use futures::future::BoxFuture;

use crate::{
    Agent, AgentResolver, ContextAddition, ContextError, ContextSource, FinishedRun, ObserverError,
    ResolveError, RunObserver, RunStart, Runtime,
};

/// A function borrowing the start of a run. Implemented automatically for matching functions.
/// Each borrow has its own future type, which must be safe to move between worker threads.
pub trait StartCallback<'a, R>: Fn(&'a RunStart) -> Self::Task + Send + Sync + 'static {
    /// The future returned for this invocation.
    type Task: Future<Output = R> + Send + 'a;
}

impl<'a, F, R, Fut> StartCallback<'a, R> for F
where
    F: Fn(&'a RunStart) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'a,
{
    type Task = Fut;
}

/// A function borrowing the Runtime and the completed run during a delivery attempt.
pub trait FinishCallback<'a>:
    Fn(&'a Runtime, &'a FinishedRun) -> Self::Task + Send + Sync + 'static
{
    /// The future returned for this delivery.
    type Task: Future<Output = Result<(), ObserverError>> + Send + 'a;
}

impl<'a, F, Fut> FinishCallback<'a> for F
where
    F: Fn(&'a Runtime, &'a FinishedRun) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), ObserverError>> + Send + 'a,
{
    type Task = Fut;
}

struct Callback<F>(F);

/// Adapt `async fn(&RunStart) -> Result<Agent, ResolveError>` for
/// [`RuntimeBuilder::agent_resolver`](crate::RuntimeBuilder::agent_resolver).
pub fn agent_resolver_fn(
    function: impl for<'a> StartCallback<'a, Result<Agent, ResolveError>>,
) -> impl AgentResolver {
    Callback(function)
}

impl<F: for<'a> StartCallback<'a, Result<Agent, ResolveError>>> AgentResolver for Callback<F> {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(self.0(start))
    }
}

/// Adapt `async fn(&RunStart) -> Result<ContextAddition, ContextError>` for
/// [`AgentBuilder::context_source`](crate::AgentBuilder::context_source).
pub fn context_source_fn(
    function: impl for<'a> StartCallback<'a, Result<ContextAddition, ContextError>>,
) -> impl ContextSource {
    Callback(function)
}

impl<F: for<'a> StartCallback<'a, Result<ContextAddition, ContextError>>> ContextSource
    for Callback<F>
{
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ContextAddition, ContextError>> {
        Box::pin(self.0(start))
    }
}

/// Adapt `async fn(&Runtime, &FinishedRun) -> Result<(), ObserverError>` for
/// [`RuntimeBuilder::observer`](crate::RuntimeBuilder::observer).
/// A failed delivery can be retried, so use the run's scope and ID to deduplicate effects.
pub fn run_observer_fn(function: impl for<'a> FinishCallback<'a>) -> impl RunObserver {
    Callback(function)
}

impl<F: for<'a> FinishCallback<'a>> RunObserver for Callback<F> {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(self.0(runtime, run))
    }
}
