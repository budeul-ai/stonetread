//! The bridge between the tokio runtime that runs the engine and the application's asyncio event
//! loop (phase 9 brief 2.3 to 2.5): the home loop, `call_python` for hooks awaited from tokio
//! tasks, `call_python_now` for the two synchronous gates, and cancel on drop.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyTuple, PyType};

use crate::errors::{self, Failure};

static SCHEDULE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static IS_ASYNC: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// A Python callable given as a hook, and whether calling it gives an awaitable (decided once,
/// when the hook is given: `_invoke.is_async`, brief 2.5).
pub(crate) struct Hook {
    callable: Arc<Py<PyAny>>,
    is_async: bool,
    /// Set by `_close_now()` for the hooks a native runtime handed to the facade: once it is
    /// set, the collector may have cleared the callable, so it is not called (brief 2.10).
    closed: Option<Arc<AtomicBool>>,
}

impl Hook {
    /// A hook that is the callable itself.
    pub(crate) fn new(callable: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = callable.py();
        let is_async = IS_ASYNC
            .import(py, "stonetread._invoke", "is_async")?
            .call1((callable,))?
            .is_truthy()?;
        Ok(Self {
            callable: Arc::new(callable.clone().unbind()),
            is_async,
            closed: None,
        })
    }

    /// The same hook, not called any more once `closed` is set.
    pub(crate) fn closing_with(mut self, closed: &Arc<AtomicBool>) -> Self {
        self.closed = Some(closed.clone());
        self
    }

    /// An object's method named `method`, or the object itself when it has no such method and
    /// is callable (brief 3.6, ruling 7.30). `what` names the keyword in the `TypeError`.
    pub(crate) fn method_or_callable(
        obj: &Bound<'_, PyAny>,
        method: &str,
        what: &str,
    ) -> PyResult<Self> {
        if obj.is_instance_of::<PyType>() {
            let name = obj.getattr("__name__").map_or_default(|n| n.to_string());
            return Err(PyTypeError::new_err(format!(
                "{what} takes an object or a function, not a class: write {name}() to pass an instance"
            )));
        }
        if let Some(bound) = obj.getattr_opt(method)? {
            return Self::new(&bound);
        }
        if obj.is_callable() {
            return Self::new(obj);
        }
        Err(PyTypeError::new_err(format!(
            "{what} takes an object with a {method}(..) method or a callable, not {}",
            type_name(obj)
        )))
    }

    /// Whether calling it gives an awaitable.
    pub(crate) fn is_async(&self) -> bool {
        self.is_async
    }

    /// The callable, shared.
    pub(crate) fn callable(&self) -> Arc<Py<PyAny>> {
        self.callable.clone()
    }
}

impl Clone for Hook {
    fn clone(&self) -> Self {
        Self {
            callable: self.callable.clone(),
            is_async: self.is_async,
            closed: self.closed.clone(),
        }
    }
}

/// The name of an object's type, as a `TypeError` says it.
pub(crate) fn type_name(obj: &Bound<'_, PyAny>) -> String {
    obj.get_type()
        .name()
        .map_or_else(|_| "object".to_owned(), |name| name.to_string())
}

// ---- the home loop (brief 2.4) ----

/// The loop callbacks are sent to, and the context they run in (a copy of it per call).
pub(crate) struct HomeLoop {
    event_loop: Py<PyAny>,
    context: Py<PyAny>,
}

impl HomeLoop {
    /// The running loop and a copy of the current context.
    pub(crate) fn current(py: Python<'_>) -> PyResult<Self> {
        let event_loop = crate::rt::running_loop(py)?.into_any().unbind();
        let context = py
            .import("contextvars")?
            .call_method0("copy_context")?
            .unbind();
        Ok(Self {
            event_loop,
            context,
        })
    }
}

struct Claimed {
    home: Arc<HomeLoop>,
    live: usize,
    generation: u64,
}

static HOME: Mutex<Option<Claimed>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

tokio::task_local! {
    /// The caller's loop for a tool called directly (`await tool.call(ctx, arguments)`).
    pub(crate) static CALLER_LOOP: Arc<HomeLoop>;
}

fn home() -> MutexGuard<'static, Option<Claimed>> {
    // Nothing panics while the lock is held.
    HOME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The loop a callback goes to: the caller's for a direct tool call, else the home loop.
fn current_loop() -> Option<Arc<HomeLoop>> {
    CALLER_LOOP
        .try_with(Arc::clone)
        .ok()
        .or_else(|| home().as_ref().map(|home| home.home.clone()))
}

/// `Runtime.start()`: makes the running loop the home loop, or counts one more live Runtime on
/// it. Returns the claim's generation, which `release_home_loop` takes back.
#[pyfunction]
#[pyo3(name = "_claim_home_loop")]
pub(crate) fn claim_home_loop(py: Python<'_>, context: &Bound<'_, PyAny>) -> PyResult<u64> {
    let event_loop = crate::rt::running_loop(py)?;
    loop {
        // No Python is called while the lock is held: a call may let another thread take the
        // GIL, and that thread may be waiting for this lock.
        let seen = home()
            .as_ref()
            .map(|home| (home.home.clone(), home.generation));
        let replace = match &seen {
            None => true,
            Some((current, _)) if current.event_loop.bind(py).is(&event_loop) => false,
            Some((current, _)) => {
                let closed = current
                    .event_loop
                    .bind(py)
                    .call_method0("is_closed")?
                    .is_truthy()?;
                if !closed {
                    return Err(PyRuntimeError::new_err(
                        "a Runtime is already running on another event loop",
                    ));
                }
                // A closed home loop counts as gone (brief 2.4).
                true
            }
        };
        let mut guard = home();
        if guard.as_ref().map(|home| home.generation) != seen.as_ref().map(|seen| seen.1) {
            // Another claim or release came in between: look again.
            continue;
        }
        if replace {
            let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
            let old = guard.replace(Claimed {
                home: Arc::new(HomeLoop {
                    event_loop: event_loop.clone().unbind(),
                    context: context.clone().unbind(),
                }),
                live: 1,
                generation,
            });
            drop(guard);
            drop(old);
            return Ok(generation);
        }
        let Some(current) = guard.as_mut() else {
            continue;
        };
        current.live += 1;
        return Ok(current.generation);
    }
}

/// `Runtime.shutdown()`: one live Runtime fewer; the last one releases the home loop. A claim of
/// a home loop that was replaced since (it was closed) is ignored.
#[pyfunction]
#[pyo3(name = "_release_home_loop")]
pub(crate) fn release_home_loop(generation: u64) {
    let mut guard = home();
    let released = match guard.as_mut() {
        Some(current) if current.generation == generation => {
            current.live = current.live.saturating_sub(1);
            if current.live == 0 {
                guard.take()
            } else {
                None
            }
        }
        _ => None,
    };
    drop(guard);
    drop(released);
}

/// How many Runtimes are live on the home loop (the tests' fixture checks it is 0 after a test).
#[pyfunction]
#[pyo3(name = "_live_runtimes")]
pub(crate) fn live_runtimes() -> usize {
    home().as_ref().map_or(0, |home| home.live)
}

// ---- calling Python from tokio (brief 2.3) ----

/// Why a callback could not be called at all. Each hook turns it into its own error.
#[derive(Debug)]
pub(crate) enum BridgeError {
    /// No Runtime was started, so there is no loop to send the callback to.
    NoLoop,
    /// The loop is closed.
    LoopClosed,
    /// Scheduling the call raised.
    Scheduling(String),
    /// The Runtime the hook belongs to was closed without `shutdown()`.
    Closed,
    /// The program is exiting: nothing enters Python any more (ruling P2).
    Exiting,
}

impl BridgeError {
    /// The text of the hook's error.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NoLoop => {
                "no Python event loop to run this callback on: start a Runtime first".to_owned()
            }
            Self::LoopClosed => "the Python event loop of the Runtime is closed".to_owned(),
            Self::Scheduling(text) => text.clone(),
            Self::Closed => "the Runtime was closed without shutdown()".to_owned(),
            Self::Exiting => "the program is exiting".to_owned(),
        }
    }
}

type Deliver = Box<dyn for<'py> FnOnce(Python<'py>, PyResult<Bound<'py, PyAny>>) + Send>;

/// The done callback of a hook's task: hands what the task returned or raised to `take`, on the
/// loop thread, with the GIL held.
#[pyclass(frozen, module = "stonetread")]
struct Done {
    deliver: Mutex<Option<Deliver>>,
}

#[pymethods]
impl Done {
    fn __call__(&self, task: &Bound<'_, PyAny>) {
        let result = task.call_method0("result");
        let deliver = self
            .deliver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(deliver) = deliver {
            deliver(task.py(), result);
        }
    }
}

/// Cancels the hook's task when the future awaiting it is dropped before it ended.
struct CancelOnDrop(Option<Py<PyAny>>);

impl CancelOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let Some(cancel) = self.0.take() else {
            return;
        };
        // While the program exits the task is left to the loop's end: nothing enters Python
        // (ruling P2), and the reference is let go without the GIL.
        if crate::rt::finalizing() {
            return;
        }
        let run = move || {
            crate::rt::with_python(|py| {
                // A closed loop raises here; the task is gone with it.
                let _ = cancel.bind(py).call0();
            });
        };
        // No `Python::attach` on a tokio worker thread (brief 2.9 rule 2).
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(tokio::task::spawn_blocking(run));
        } else {
            run();
        }
    }
}

/// Runs a hook as brief 2.5 says (an async one on the home loop, a plain one in a worker thread
/// of the home loop's default executor) and waits for it. `args` builds the arguments with the
/// GIL held; `take` turns what the call returned or raised into a Rust value, on the loop
/// thread, with the GIL held. Dropping the returned future cancels the Python task.
pub(crate) async fn call_python<T, A, K>(hook: &Hook, args: A, take: K) -> Result<T, BridgeError>
where
    T: Send + 'static,
    A: for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyTuple>> + Send + 'static,
    K: for<'py> FnOnce(Python<'py>, PyResult<Bound<'py, PyAny>>) -> T + Send + 'static,
{
    let home = current_loop().ok_or(BridgeError::NoLoop)?;
    let (tx, rx) = tokio::sync::oneshot::channel::<T>();
    let callable = hook.callable.clone();
    let is_async = hook.is_async;
    let closed = hook.closed.clone();
    let scheduled = tokio::task::spawn_blocking(move || {
        crate::rt::with_python(|py| -> Result<Option<Py<PyAny>>, BridgeError> {
            // Checked with the GIL held, and the callable is taken as a reference of this call
            // at once, with nothing allocated in between: the collector, which needs the GIL,
            // cannot clear it from here on (brief 2.10, "Cycles through Rust").
            if closed
                .as_ref()
                .is_some_and(|closed| closed.load(Ordering::SeqCst))
            {
                return Err(BridgeError::Closed);
            }
            let callable = callable.bind(py).clone();
            let args = match args(py) {
                Ok(args) => args,
                Err(error) => {
                    // The arguments could not be made: the hook's own error path says why.
                    let _ = tx.send(take(py, Err(error)));
                    return Ok(None);
                }
            };
            let deliver: Deliver = Box::new(move |py, result| {
                let _ = tx.send(take(py, result));
            });
            let done = Bound::new(
                py,
                Done {
                    deliver: Mutex::new(Some(deliver)),
                },
            )
            .map_err(|error| BridgeError::Scheduling(errors::describe(py, &error)))?;
            let schedule = SCHEDULE
                .import(py, "stonetread._invoke", "schedule")
                .map_err(|error| BridgeError::Scheduling(errors::describe(py, &error)))?;
            match schedule.call1((
                home.event_loop.bind(py),
                home.context.bind(py),
                callable,
                is_async,
                args,
                done,
            )) {
                Ok(cancel) => Ok(Some(cancel.unbind())),
                Err(error) => {
                    let closed = home
                        .event_loop
                        .bind(py)
                        .call_method0("is_closed")
                        .and_then(|closed| closed.is_truthy())
                        .unwrap_or(false);
                    if closed {
                        Err(BridgeError::LoopClosed)
                    } else {
                        Err(BridgeError::Scheduling(errors::describe(py, &error)))
                    }
                }
            }
        })
        .unwrap_or(Err(BridgeError::Exiting))
    })
    .await
    .map_err(|error| BridgeError::Scheduling(error.to_string()))??;
    // Dropped before the value arrives (the engine let go of the call): the task is cancelled.
    // A future dropped while the call was still being scheduled leaves the task to run to its
    // end; its result goes nowhere.
    let mut guard = CancelOnDrop(scheduled);
    let value = rx.await;
    guard.disarm();
    // The done callback was dropped without being called: the loop closed with the task in it.
    value.map_err(|_| BridgeError::LoopClosed)
}

/// Calls a synchronous gate at once, on the calling thread (brief 2.5): the only place besides
/// `CancelOnDrop` where a tokio worker takes the GIL. `None` once the program is exiting
/// (ruling P2): the gate is not called.
pub(crate) fn call_python_now<T>(
    callable: &Py<PyAny>,
    args: impl for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyTuple>>,
    take: impl for<'py> FnOnce(Python<'py>, PyResult<Bound<'py, PyAny>>) -> T,
) -> Option<T> {
    crate::rt::with_python(|py| {
        let result = args(py).and_then(|args| callable.bind(py).call1(args));
        take(py, result)
    })
}

// ---- the binding's own test hook (brief section 6, step 1) ----

/// Calls `f(arg)` through `call_python` from a tokio task of its own, as the engine's are, and
/// returns `"ok:<str(result)>"`, `"err:<Type>:<message>"`, `"bridge:<message>"` or
/// `"timed-out"` when `timeout` seconds passed first (which drops the call).
#[pyfunction]
#[pyo3(name = "_call_soon", signature = (f, arg, timeout=None))]
pub(crate) fn call_soon<'py>(
    py: Python<'py>,
    f: &Bound<'py, PyAny>,
    arg: Bound<'py, PyAny>,
    timeout: Option<f64>,
) -> PyResult<Bound<'py, PyAny>> {
    let hook = Hook::new(f)?;
    let arg = Arc::new(arg.unbind());
    let task = crate::rt::handle().spawn(async move {
        let call = call_python(
            &hook,
            move |py| PyTuple::new(py, [arg.bind(py)]),
            |py, result| match result {
                Ok(value) => format!("ok:{}", value.str().map_or_default(|s| s.to_string())),
                Err(error) => {
                    let value = error.value(py);
                    format!(
                        "err:{}:{}",
                        type_name(value.as_any()),
                        value.str().map_or_default(|s| s.to_string())
                    )
                }
            },
        );
        let outcome = match timeout {
            Some(secs) => match tokio::time::timeout(Duration::from_secs_f64(secs), call).await {
                Ok(outcome) => outcome,
                Err(_) => return "timed-out".to_owned(),
            },
            None => call.await,
        };
        outcome.unwrap_or_else(|error| format!("bridge:{}", error.message()))
    });
    errors::awaitable(
        py,
        async move {
            task.await
                .map_err(|error| Failure::runtime_error(error.to_string()))
        },
        |py, text: String| Ok(text.into_pyobject(py)?.into_any()),
    )
}
