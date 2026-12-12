//! The binding's tokio runtime, the awaitables it hands to Python, and
//! the end of the process: once the interpreter begins to exit, no thread of this
//! runtime enters Python.
//!
//! Every entry into Python from a thread of the runtime goes through [`with_python`], which
//! counts itself and checks the process-wide flag that [`finalize`] sets. `finalize` runs from
//! the `atexit` hook of `stonetread._runtime`, while the interpreter is still whole: it sets the
//! flag, lets the threads already inside Python leave (bounded), and shuts the runtime down
//! (bounded), so that nothing is left to enter Python while the interpreter is torn down.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use pyo3::exceptions::PyRuntimeError;
use pyo3::panic::PanicException;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3_async_runtimes::{TaskLocals, generic};
use tokio::runtime::{Handle, Runtime};

use crate::errors::{self, Convert, Failure};

/// The runtime, taken by [`finalize`] to shut it down.
static RUNTIME: Mutex<Option<Runtime>> = Mutex::new(None);
/// Its handle, for spawning and entering; it outlives the runtime (a spawn after the shutdown
/// is dropped at once).
static HANDLE: OnceLock<Handle> = OnceLock::new();
/// Set once the interpreter begins to exit: nothing enters Python from a thread of the runtime.
static FINALIZING: AtomicBool = AtomicBool::new(false);
/// The threads of the runtime inside [`with_python`] now.
static IN_PYTHON: AtomicUsize = AtomicUsize::new(0);

/// How long the exit waits, in all, for the threads inside Python to leave and for the runtime
/// to stop. A hook still running then is left behind; the process ends anyway.
const EXIT_BOUND: Duration = Duration::from_secs(1);

static COMPLETION_LOOP: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

// Claim the process before taking any lock: a fork while the first thread builds Tokio
// must never leave the child waiting for that vanished thread.
static PID: AtomicU32 = AtomicU32::new(0);

pub(crate) fn forked() -> bool {
    let pid = PID.load(Ordering::Acquire);
    pid != 0 && pid != std::process::id()
}

#[pyfunction(name = "_check_process")]
pub(crate) fn check_process() -> PyResult<()> {
    if forked() {
        Err(PyRuntimeError::new_err(
            "stonetread: the framework's runtime was started before this process was forked; create stores, providers and Runtimes after the fork, for example in the worker's startup, and do not preload them",
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn handle() -> PyResult<&'static Handle> {
    let pid = std::process::id();
    let _ = PID.compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire);
    check_process()?;
    if let Some(handle) = HANDLE.get() {
        return Ok(handle);
    }
    let mut slot = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(handle) = HANDLE.get() {
        return Ok(handle);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("stonetread")
        .build()
        .map_err(|error| {
            PyRuntimeError::new_err(format!("the tokio runtime could not start: {error}"))
        })?;
    let handle = HANDLE.get_or_init(|| runtime.handle().clone());
    *slot = Some(runtime);
    Ok(handle)
}

/// Whether the interpreter has begun to exit.
pub(crate) fn finalizing() -> bool {
    FINALIZING.load(Ordering::SeqCst)
}

/// Runs `f` attached to the interpreter, from any thread not yet attached (a thread of the
/// runtime, a drop on one), unless the interpreter has begun to exit: then `None`, and Python is
/// not touched.
pub(crate) fn with_python<R>(f: impl for<'py> FnOnce(Python<'py>) -> R) -> Option<R> {
    /// Counts the thread out on every way out, a panic included.
    struct Inside;
    impl Drop for Inside {
        fn drop(&mut self) {
            IN_PYTHON.fetch_sub(1, Ordering::SeqCst);
        }
    }

    IN_PYTHON.fetch_add(1, Ordering::SeqCst);
    let _inside = Inside;
    // Counted first, checked second: `finalize` sets the flag first and counts second, so either
    // this thread sees the flag or `finalize` sees this thread and waits for it.
    if finalizing() {
        return None;
    }
    Python::try_attach(f)
}

/// The `ShutDownError` of a call made while the program exits.
fn exiting(py: Python<'_>) -> PyErr {
    errors::to_py(
        py,
        &stonetread::Error::new(
            stonetread::ErrorCode::ShutDown,
            "the program is exiting: the runtime of the bindings has stopped",
        ),
    )
}

pub(crate) use pyo3_async_runtimes::get_running_loop as running_loop;

/// The generic converter uses StoneTread's runtime instead of opening a second
/// one. Its completion jobs must pass the same interpreter shutdown barrier as
/// callbacks. The initial spawn is inside `handle().enter()` in `awaitable`.
struct BindingRuntime;

impl generic::Runtime for BindingRuntime {
    type JoinError = tokio::task::JoinError;
    type JoinHandle = tokio::task::JoinHandle<()>;

    fn spawn<F>(fut: F) -> Self::JoinHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        tokio::spawn(fut)
    }

    fn spawn_blocking<F>(job: F) -> Self::JoinHandle
    where
        F: FnOnce() + Send + 'static,
    {
        tokio::task::spawn_blocking(move || {
            with_python(|_| job());
        })
    }
}

tokio::task_local! {
    static LOCALS: TaskLocals;
}

impl generic::ContextExt for BindingRuntime {
    fn scope<F, R>(locals: TaskLocals, fut: F) -> Pin<Box<dyn Future<Output = R> + Send>>
    where
        F: Future<Output = R> + Send + 'static,
    {
        Box::pin(LOCALS.scope(locals, fut))
    }

    fn get_task_locals() -> Option<TaskLocals> {
        LOCALS.try_with(Clone::clone).ok()
    }
}

/// Defer record construction and error mapping until the blocking task has
/// acquired the interpreter. A single completion type and a boxed future
/// avoid compiling a separate copy of the converter for every native method.
type Settle = Box<dyn for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyAny>> + Send>;
struct Completion(Settle);

impl<'py> IntoPyObject<'py> for Completion {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        (self.0)(py)
    }
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    let text = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("a panic without a message");
    format!("the bindings' Rust code panicked: {text}")
}

/// An `asyncio.Future` of the running loop that resolves to `fut`'s value, converted by
/// `convert` while attached to Python on a blocking thread. Cancelling it drops `fut`. While the program exits it is `ShutDownError` at once,
/// since nothing would resolve it.
pub(crate) fn awaitable<T, F>(
    py: Python<'_>,
    fut: F,
    convert: Convert<T>,
) -> PyResult<Bound<'_, PyAny>>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Failure>> + Send + 'static,
{
    if finalizing() {
        return Err(exiting(py));
    }
    let runtime = handle()?;
    let event_loop = running_loop(py)?;
    let delivery = COMPLETION_LOOP
        .import(py, "stonetread._invoke", "CompletionLoop")?
        .call1((event_loop,))?;
    let locals = TaskLocals::new(delivery);
    let pending = async move {
        let outcome = AssertUnwindSafe(fut)
            .catch_unwind()
            .await
            .map_err(|panic| PanicException::new_err(panic_text(&*panic)))?;
        Ok(Completion(Box::new(move |py| {
            errors::settle(py, outcome, convert)
        })))
    };
    let _entered = runtime.enter();
    // Python awaits the loop's original Future. Only the converter sees the
    // proxy that defers its cross-thread cancellation check to loop delivery.
    generic::future_into_py_with_locals::<BindingRuntime, _, _>(py, locals, pending.boxed())?
        .getattr(pyo3::intern!(py, "future"))
}

/// Stops the runtime before the interpreter is torn down: sets the flag, waits for
/// the threads inside Python to leave and shuts the runtime down, both within [`EXIT_BOUND`],
/// with the GIL released so that the threads waiting for it can finish. The `atexit` hook of
/// `stonetread._runtime` calls it after it stopped every live Runtime's engine.
#[pyfunction]
#[pyo3(name = "_finalize")]
pub(crate) fn finalize(py: Python<'_>) {
    if forked() || PID.load(Ordering::Acquire) == 0 {
        return;
    }
    FINALIZING.store(true, Ordering::SeqCst);
    let runtime = RUNTIME
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    py.detach(|| {
        let deadline = Instant::now() + EXIT_BOUND;
        while IN_PYTHON.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if let Some(runtime) = runtime {
            runtime.shutdown_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    });
}
