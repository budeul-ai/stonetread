//! `RunObserver`, and its wrapping into core's `RunFinishedHandler` (api.md "앱이 끼어드는
//! 자리"; overview.md "부분 사이의 trait"; phase 7 brief 2.4).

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
/// failed delivery: it is tried again after 1, 2, 4, .. seconds and given up after eight
/// failures, as an `Err` is.
///
/// The future may borrow `self`, the Runtime and the run (`BoxFuture<'a, ..>`), so nothing has
/// to be cloned. Three ways to write it:
///
/// ```no_run
/// use std::sync::atomic::{AtomicUsize, Ordering};
/// use stonetread::prelude::*;
///
/// // 1. Decides at once: a ready future.
/// struct Count(AtomicUsize);
/// impl RunObserver for Count {
///     fn run_finished<'a>(&'a self, _runtime: &'a Runtime, _run: &'a FinishedRun)
///         -> BoxFuture<'a, Result<(), ObserverError>> {
///         self.0.fetch_add(1, Ordering::Relaxed);
///         Box::pin(std::future::ready(Ok(())))
///     }
/// }
///
/// // 2. An `async move` block that borrows what it is given.
/// struct Next;
/// impl RunObserver for Next {
///     fn run_finished<'a>(&'a self, runtime: &'a Runtime, run: &'a FinishedRun)
///         -> BoxFuture<'a, Result<(), ObserverError>> {
///         Box::pin(async move {
///             runtime.run(RunRequest::new(&run.thread_id, "reviewer")).await?;
///             Ok(())
///         })
///     }
/// }
///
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
    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        Box::pin(async move {
            // A delivery can start while `build()` is still running, from a row an earlier
            // process left: it waits for the Runtime to exist (brief 6.26).
            let weak = self.cell.runtime.wait().await;
            let Some(inner) = weak.upgrade() else {
                // The engine's outbox keeps the row for another process (storage.md "observer").
                return Err(ObserverError::new("the Runtime was dropped"));
            };
            let runtime = Runtime::from_inner(inner.clone());
            // A panic is a failed delivery like an error (the engine tries it again); it is
            // caught here so `testing::observers_delivered` can name it.
            let delivered = AssertUnwindSafe(self.observer.run_finished(&runtime, run))
                .catch_unwind()
                .await
                .unwrap_or_else(|panic| {
                    Err(ObserverError::new(format!(
                        "the observer panicked: {}",
                        panic_text(panic.as_ref())
                    )))
                });
            match &delivered {
                Ok(()) => inner.observer_delivered(&self.name),
                Err(error) => inner.observer_failed(&self.name, error.message()),
            }
            delivered
        })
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
