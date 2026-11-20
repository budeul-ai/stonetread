//! Connects the engine's Tokio runtime to the application's asyncio loop. Async hooks use
//! `call_python`. Synchronous gates use `call_python_now`. Dropping bridge work cancels it.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyTuple, PyType};
use tokio_util::sync::CancellationToken;

use crate::errors::{self, Failure};

static SCHEDULE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static IS_ASYNC: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// A Python callable given as a hook, and whether calling it gives an awaitable (decided once,
/// when the hook is given: `_invoke.is_async`).
#[derive(Clone)]
pub(crate) struct Hook {
    callable: Weak<Py<PyAny>>,
    // Shared agent hooks own their callable. Runtime-level hooks move that ownership
    // into NativeRuntime so shutdown can release it while completed handles survive.
    owner: Option<Arc<Py<PyAny>>>,
    claim: Option<LoopClaim>,
    is_async: bool,
}

impl Hook {
    pub(crate) fn new(callable: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = callable.py();
        let is_async = IS_ASYNC
            .import(py, "stonetread._invoke", "is_async")?
            .call1((callable,))?
            .is_truthy()?;
        let owner = Arc::new(callable.clone().unbind());
        Ok(Self {
            callable: Arc::downgrade(&owner),
            owner: Some(owner),
            claim: None,
            is_async,
        })
    }

    pub(crate) fn bind(&mut self, claim: LoopClaim, owners: &mut Vec<Arc<Py<PyAny>>>) {
        self.claim = Some(claim);
        owners.extend(self.owner.take());
    }

    /// An object's method named `method`, or the object itself when it has no such method and
    /// is callable. `what` names the keyword in the `TypeError`.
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
    pub(crate) fn callable(&self) -> Option<Arc<Py<PyAny>>> {
        self.callable.upgrade()
    }
}

/// The name of an object's type, as a `TypeError` says it.
pub(crate) fn type_name(obj: &Bound<'_, PyAny>) -> String {
    obj.get_type()
        .name()
        .map_or_else(|_| "object".to_owned(), |name| name.to_string())
}

// ---- the home loop ----

/// The loop callbacks are sent to, and the context they run in (a copy of it per call).
pub(crate) struct HomeLoop {
    event_loop: Py<PyAny>,
    context: Py<PyAny>,
    runtime: Option<Py<PyAny>>,
    generation: u64,
    retired: Arc<AtomicBool>,
    facade: Mutex<Weak<crate::runtime::Facade>>,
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
            runtime: None,
            generation: 0,
            retired: Arc::new(AtomicBool::new(false)),
            facade: Mutex::new(Weak::new()),
        })
    }
}

impl HomeLoop {
    fn running(&self, py: Python<'_>) -> PyResult<bool> {
        self.event_loop
            .bind(py)
            .call_method0("is_running")?
            .is_truthy()
    }

    fn abandon(&self, py: Python<'_>) {
        if self.retired.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = self
            .facade
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade();
        if let Some(engine) = engine {
            engine.close();
        }
        if let Some(runtime) = &self.runtime
            && let Ok(owner) = runtime.bind(py).call0()
            && !owner.is_none()
            && let Err(error) = owner.call_method1("_owner_lost", (self.generation,))
        {
            error.write_unraisable(py, Some(&owner));
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LoopClaim(pub(crate) u64);
impl LoopClaim {
    pub(crate) fn attach(self, facade: &Arc<crate::runtime::Facade>) -> PyResult<Arc<AtomicBool>> {
        if let Some(home) = homes().get(&self.0) {
            let mut engine = home.facade.lock().unwrap_or_else(PoisonError::into_inner);
            if !home.retired.load(Ordering::Acquire) {
                *engine = Arc::downgrade(facade);
                return Ok(home.retired.clone());
            }
        }
        Err(PyRuntimeError::new_err(
            "the Runtime's event loop stopped during startup",
        ))
    }
}

type Homes = BTreeMap<u64, Arc<HomeLoop>>;
static HOME: LazyLock<Mutex<Homes>> = LazyLock::new(|| Mutex::new(Homes::new()));
static NEXT_CLAIM: AtomicU64 = AtomicU64::new(0);

tokio::task_local! {
    pub(crate) static CALLER_LOOP: Arc<HomeLoop>;
}

fn homes() -> MutexGuard<'static, Homes> {
    HOME.lock().unwrap_or_else(PoisonError::into_inner)
}

fn current_loop(bound: Option<LoopClaim>) -> Option<Arc<HomeLoop>> {
    if let Ok(caller) = CALLER_LOOP.try_with(Arc::clone) {
        return Some(caller);
    }
    let claim = bound.or_else(|| stonetread::current_run_data()?.get::<LoopClaim>().copied())?;
    homes().get(&claim.0).cloned()
}

#[pyfunction]
#[pyo3(name = "_claim_home_loop", signature = (context, runtime=None))]
pub(crate) fn claim_home_loop(
    py: Python<'_>,
    context: &Bound<'_, PyAny>,
    runtime: Option<Py<PyAny>>,
) -> PyResult<u64> {
    let tokio = crate::rt::handle()?;
    let event_loop = crate::rt::running_loop(py)?;
    let claim = NEXT_CLAIM.fetch_add(1, Ordering::Relaxed);
    let home = Arc::new(HomeLoop {
        event_loop: event_loop.clone().unbind(),
        context: context.clone().unbind(),
        runtime,
        generation: claim,
        retired: Arc::new(AtomicBool::new(false)),
        facade: Mutex::new(Weak::new()),
    });
    loop {
        // Python calls and decrefs happen outside the registry lock.
        let seen = homes()
            .first_key_value()
            .map(|(key, home)| (*key, home.clone()));
        let replace = if let Some((_, old)) = &seen
            && !old.event_loop.bind(py).is(&event_loop)
        {
            if old.running(py)? {
                return Err(PyRuntimeError::new_err(
                    "a Runtime is already running on another event loop",
                ));
            }
            true
        } else {
            false
        };
        let mut active = homes();
        if active.keys().next().copied() != seen.as_ref().map(|(key, _)| *key) {
            continue;
        }
        let old = if replace {
            std::mem::take(&mut *active)
        } else {
            BTreeMap::new()
        };
        active.insert(claim, home.clone());
        drop(active);
        for retired in old.into_values() {
            retired.abandon(py);
        }
        break;
    }
    if home.runtime.is_some() {
        let weak = Arc::downgrade(&home);
        // A stopped loop may retain a pending task indefinitely. Check the owner even
        // when no further work or loop registration arrives.
        tokio.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let Some(home) = weak.upgrade() else { break };
                let stopped = tokio::task::spawn_blocking(move || {
                    crate::rt::with_python(|py| {
                        let stopped = !home.running(py).unwrap_or(false);
                        if stopped {
                            home.abandon(py);
                        }
                        stopped
                    })
                    .unwrap_or(true)
                })
                .await
                .unwrap_or(true);
                if stopped {
                    break;
                }
            }
        });
    }
    Ok(claim)
}

#[pyfunction]
#[pyo3(name = "_release_home_loop")]
pub(crate) fn release_home_loop(claim: u64) -> PyResult<()> {
    crate::rt::check_process()?;
    let removed = homes().remove(&claim);
    if let Some(home) = removed {
        // A monitor may already be checking this loop on another thread. After
        // graceful shutdown its delayed result must leave the read facade usable.
        *home.facade.lock().unwrap_or_else(PoisonError::into_inner) = Weak::new();
    }
    Ok(())
}

#[pyfunction]
#[pyo3(name = "_live_runtimes")]
pub(crate) fn live_runtimes() -> PyResult<usize> {
    crate::rt::check_process()?;
    Ok(homes().len())
}

// ---- calling Python from tokio ----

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
    /// The program is exiting: nothing enters Python any more.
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
/// loop thread, attached to the interpreter.
#[pyclass(frozen, module = "stonetread")]
struct Done {
    deliver: Mutex<Option<Deliver>>,
    cancellation: CancellationToken,
    retired: Arc<AtomicBool>,
}

#[pymethods]
impl Done {
    fn cancelled(&self) -> bool {
        self.cancellation.is_cancelled() || self.retired.load(Ordering::Acquire)
    }

    fn __call__(&self, task: &Bound<'_, PyAny>) {
        let result = task.call_method0("result");
        let deliver = self
            .deliver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if !self.cancelled()
            && let Some(deliver) = deliver
        {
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
        // While Python exits, the loop owns the task until it ends. Release the reference
        // without entering Python.
        if crate::rt::finalizing() {
            return;
        }
        let run = move || {
            crate::rt::with_python(|py| {
                // A closed loop raises here; the task is gone with it.
                let _ = cancel.bind(py).call0();
            });
        };
        // No `Python::attach` on a tokio worker thread.
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(tokio::task::spawn_blocking(run));
        } else {
            run();
        }
    }
}

/// Runs a coroutine on the home loop or a synchronous hook in the daemon worker pool.
/// Waits for its result. `args` builds the arguments with the
/// interpreter attached; `take` turns the outcome into a Rust value on the loop thread. Dropping the returned future cancels the Python task.
pub(crate) async fn call_python<T, A, K>(hook: &Hook, args: A, take: K) -> Result<T, BridgeError>
where
    T: Send + 'static,
    A: for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyTuple>> + Send + 'static,
    K: for<'py> FnOnce(Python<'py>, PyResult<Bound<'py, PyAny>>) -> T + Send + 'static,
{
    let home = current_loop(hook.claim).ok_or(BridgeError::NoLoop)?;
    if home.retired.load(Ordering::Acquire) {
        return std::future::pending().await;
    }
    let owner = home.clone();
    let (tx, rx) = tokio::sync::oneshot::channel::<T>();
    let callable = hook.callable().ok_or(BridgeError::Closed)?;
    let is_async = hook.is_async;

    // Own admission before spawning the scheduling job. Dropping the Rust future
    // may precede the job, the first Python task poll, or admission by a sync worker.
    let cancellation = CancellationToken::new();
    let _admission = cancellation.clone().drop_guard();
    let guard = tokio::task::spawn_blocking(move || {
        crate::rt::with_python(|py| -> Result<CancelOnDrop, BridgeError> {
            // Take an owned Python reference before admitting the call. Close rejects later
            // admissions, and an admitted call keeps its callable alive through GC.
            let callable = callable.bind(py).clone();
            if !home.running(py).unwrap_or(false) {
                home.abandon(py);
                return Err(BridgeError::LoopClosed);
            }
            let args = match args(py) {
                Ok(args) => args,
                Err(error) => {
                    // The arguments could not be made: the hook's own error path says why.
                    let _ = tx.send(take(py, Err(error)));
                    return Ok(CancelOnDrop(None));
                }
            };
            let deliver: Deliver = Box::new(move |py, result| {
                let _ = tx.send(take(py, result));
            });
            let done = Bound::new(
                py,
                Done {
                    deliver: Mutex::new(Some(deliver)),
                    retired: home.retired.clone(),
                    cancellation,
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
                Ok(cancel) => Ok(CancelOnDrop(Some(cancel.unbind()))),
                Err(error) => {
                    let closed = home
                        .event_loop
                        .bind(py)
                        .call_method0("is_closed")
                        .and_then(|closed| closed.is_truthy())
                        .unwrap_or(false);
                    if closed {
                        home.abandon(py);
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
    .map_err(|error| BridgeError::Scheduling(error.to_string()))?;
    let mut guard = match guard {
        Err(BridgeError::LoopClosed) if owner.runtime.is_some() => {
            return std::future::pending().await;
        }
        other => other?,
    };
    // The scheduling job itself returns the armed guard: dropping the join handle during
    // scheduling also cancels the task once the job returns.
    let value = rx.await;
    guard.disarm();
    // The done callback was dropped without being called: the loop closed with the task in it.
    if owner.retired.load(Ordering::Acquire) || (value.is_err() && owner.runtime.is_some()) {
        return std::future::pending().await; // The loop monitor hands this run over.
    }
    value.map_err(|_| BridgeError::LoopClosed)
}

/// Calls a synchronous gate at once, on the calling thread: the only place besides
/// `CancelOnDrop` where a Tokio worker attaches to Python. Returns `None` during finalization.
pub(crate) fn call_python_now<T>(
    callable: &Py<PyAny>,
    args: impl for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyTuple>>,
    take: impl for<'py> FnOnce(Python<'py>, PyResult<Bound<'py, PyAny>>) -> T,
) -> Option<T> {
    crate::rt::with_python(|py| {
        let result = args(py).and_then(|args| {
            let home = current_loop(None)
                .ok_or_else(|| PyRuntimeError::new_err("the Runtime has closed"))?;
            let context = home.context.bind(py).call_method0("copy")?;
            let invoke = py.import("stonetread._invoke")?.getattr("invoke_gate")?;
            context.call_method1("run", (invoke, callable.bind(py), args))
        });
        take(py, result)
    })
}

// ---- the binding's own test hook ----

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
    crate::rt::handle()?;
    let mut hook = Hook::new(f)?;
    hook.claim = homes().keys().next().copied().map(LoopClaim);
    let arg = Arc::new(arg.unbind());
    let task = crate::rt::handle()?.spawn(async move {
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
