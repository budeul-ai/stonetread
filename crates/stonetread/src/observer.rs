//! Adapt run and task observers to the engine, sharing the runtime lifetime and error handling.

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Weak};

use futures::FutureExt;
use futures::future::BoxFuture;
use stonetread_core::{FinishedRun, ObserverError, RunFinishedHandler};
use tokio::sync::SetOnce;

use crate::runtime::{Inner, Runtime};

/// What the application does with a finished run: called at least once per run and
/// observer, after the run finished (api.md "앱이 끼어드는 자리"). It gets the [`Runtime`], so
/// it can start the next run without holding one of its own.
///
/// An observer must not call [`Runtime::shutdown`]: the shutdown waits for the deliveries in
/// flight, its own among them, until `shutdown_timeout`. A panic in the observer counts as a
/// failed delivery. Retries use the same backoff and
/// [retry period](crate::WorkerSettings::observer_retry_for) as a returned error.
///
/// The future may borrow `self`, the Runtime and the run (`BoxFuture<'a, ..>`), so nothing has
/// to be cloned. Three ways to write it:
///
/// ```no_run
/// use std::sync::atomic::{AtomicUsize, Ordering};
/// use stonetread::prelude::*;
/// use stonetread::{FinishedRun, ObserverError, RunObserver, callbacks::BoxFuture};
/// ///
/// // 1. Decides at once: a ready future.
/// struct Count(AtomicUsize);
/// impl RunObserver for Count {
///     fn run_finished<'a>(&'a self, _runtime: &'a Runtime, _run: &'a FinishedRun)
///         -> BoxFuture<'a, Result<(), ObserverError>> {
///         self.0.fetch_add(1, Ordering::Relaxed);
///         Box::pin(std::future::ready(Ok(())))
///     }
/// }
/// ///
/// // 2. An `async move` block that borrows what it is given.
/// struct Next;
/// impl RunObserver for Next {
///     fn run_finished<'a>(&'a self, runtime: &'a Runtime, run: &'a FinishedRun)
///         -> BoxFuture<'a, Result<(), ObserverError>> {
///         Box::pin(async move {
///             runtime.run(RunRequest::new(&run.scope, "reviewer")).await?;
///             Ok(())
///         })
///     }
/// }
/// ///
/// // 3. An `async fn` method, boxed (examples/memory.md's `Feed`).
/// struct Feed;
/// impl Feed {
///     async fn write(&self, run: &FinishedRun) -> Result<(), ObserverError> {
///         println!("{}: {}", run.agent, run.text());
///         Ok(())
///     }
/// }
/// impl RunObserver for Feed {
///     fn run_finished<'a>(&'a self, _runtime: &'a Runtime, run: &'a FinishedRun)
///         -> BoxFuture<'a, Result<(), ObserverError>> {
///         Box::pin(self.write(run))
///     }
/// }
/// ```
pub trait RunObserver: Send + Sync + 'static {
    /// Also receive explicit stops before a run starts or while it waits on a
    /// blocking question. The cancellation has no messages and may arrive before
    /// the interruption notification. Deduplicate by run and outcome. Opt-in
    /// observer names, including the reserved `stonetread.stop.` prefix, must fit
    /// the store's 64-byte observer name limit. Requires a store that supports
    /// transactional cancellation delivery.
    fn observe_stops(&self) -> bool {
        false
    }

    /// After the run finished. An error is tried again later (storage.md "observer").
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>>;
}

/// The Runtime an observer is handed, set once `build()` has made it. A `Weak`: the engine
/// holds the observers and the Runtime holds the engine.
#[derive(Clone)]
pub(crate) struct RuntimeCell {
    runtime: Arc<SetOnce<Weak<Inner>>>,
}

impl RuntimeCell {
    pub(crate) fn new() -> Self {
        Self {
            runtime: Arc::new(SetOnce::new()),
        }
    }

    pub(crate) fn set(&self, inner: &Arc<Inner>) {
        // Set once, by the `build()` that made this cell.
        let _ = self.runtime.set(Arc::downgrade(inner));
    }
}

/// An application's observer as the engine calls it.
pub(crate) struct ObserverAdapter {
    name: String,
    observer: Arc<dyn RunObserver>,
    cell: RuntimeCell,
}

impl ObserverAdapter {
    pub(crate) fn new(name: String, observer: Arc<dyn RunObserver>, cell: RuntimeCell) -> Self {
        Self {
            name,
            observer,
            cell,
        }
    }
}

impl RunFinishedHandler for ObserverAdapter {
    fn observe_stops(&self) -> bool {
        self.observer.observe_stops()
    }

    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        Box::pin(self.cell.invoke(Some(&self.name), async move |runtime| {
            self.observer.run_finished(&runtime, run).await
        }))
    }
}

/// A panic's message, when it has one.
fn panic_text(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

/// Observe durable task state. Register with [`crate::RuntimeBuilder::task_observer`].
/// The observer is trusted server code. Recheck access before releasing results.
/// Never shut down the Runtime from a callback. Keep each attempt under 30 seconds.
pub trait TaskObserver: Send + Sync + 'static {
    /// Called after the root and all its turns have settled. Deliveries may
    /// repeat, including after a restart. Deduplicate by thread and root ID.
    /// Returning an error retries with the run observer backoff and retry period.
    fn task_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        event: &'a crate::FinishedTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>>;

    /// Optional, repeatable prompt to inspect an input wait. This is a level,
    /// not a log of transitions. A short wait may already have ended. Active
    /// workers revisit ongoing waits after restart and on
    /// [`Runtime::recheck_waiting_tasks`]. Recheck the task and question first.
    fn task_waiting_input<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _event: &'a crate::WaitingTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async { Ok(()) })
    }
}

impl RuntimeCell {
    // A delivery can start before build() returns. Wait for that Runtime,
    // keeping only a weak reference between deliveries. Convert a panic to
    // an observer error so testing::observers_delivered can report its name.
    async fn invoke(
        &self,
        name: Option<&str>,
        callback: impl AsyncFnOnce(Runtime) -> Result<(), ObserverError>,
    ) -> Result<(), ObserverError> {
        let inner = self
            .runtime
            .wait()
            .await
            .upgrade()
            .ok_or_else(|| ObserverError::new("the Runtime was dropped"))?;
        let runtime = Runtime::from_inner(inner.clone());
        let result = AssertUnwindSafe(async { callback(runtime).await })
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| {
                Err(ObserverError::new(format!(
                    "the observer panicked: {}",
                    panic_text(panic.as_ref())
                )))
            });
        if let Some(name) = name {
            match &result {
                Ok(()) => inner.observer_delivered(name),
                Err(error) => inner.observer_failed(name, error.message()),
            }
        }
        result
    }

    pub(crate) fn task_handler(
        &self,
        name: String,
        observer: Arc<dyn TaskObserver>,
    ) -> Arc<stonetread_engine::TaskObserverFn> {
        use stonetread_engine::TaskNotice;
        let cell = self.clone();
        Arc::new(move |notice| {
            let (cell, observer, name) = (cell.clone(), observer.clone(), name.clone());
            Box::pin(async move {
                let track = matches!(notice, TaskNotice::Finished(_)).then_some(name.as_str());
                cell.invoke(track, async move |runtime| match &notice {
                    TaskNotice::Finished(event) => observer.task_finished(&runtime, event).await,
                    TaskNotice::Waiting(event) => {
                        observer.task_waiting_input(&runtime, event).await
                    }
                })
                .await
            })
        })
    }
}
