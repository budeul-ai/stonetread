//! `NativeRuntime`, the facade `Runtime` the Python `Runtime` class wraps, and `RunHandle`
//! (phase 9 brief 2.10, 3.3). Every method converts its arguments with the GIL held, then
//! returns an awaitable of the facade's future.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use pyo3::PyTraverseError;
use pyo3::exceptions::PyTypeError;
use pyo3::gc::PyVisit;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyInt, PyList, PyString};
use stonetread::agui;
use stonetread::{
    Author, GrantQuery, NewGrant, Received, RunHandle, RunRef, RunRequest, RunSummaryQuery,
    Runtime, RuntimeBuilder, Subscribe, ThreadId,
};

use crate::agent::PyAgent;
use crate::bridge::{Hook, type_name};
use crate::convert::{self, Record};
use crate::errors::{self, Failure};
use crate::hooks::{self, ObserverAdapter, ResolverAdapter};
use crate::policy::{PyContextPolicy, PyOutputSpeed};
use crate::provider::{PyOpenAiCompatible, PyScriptedProvider};
use crate::question::PyAnswer;
use crate::store::{PyMemoryStore, PyMysqlStore};
use crate::stream::{SseChunks, SubscriptionBatches, WatchBatches};
use crate::tool::PyData;

// ---- RunHandle ----

/// A run that exists. The run goes on whether this is kept or not.
#[pyclass(frozen, module = "stonetread", name = "RunHandle")]
pub(crate) struct PyRunHandle {
    pub(crate) handle: RunHandle,
}

pub(crate) fn handle_to_py(py: Python<'_>, handle: RunHandle) -> PyResult<Bound<'_, PyAny>> {
    Ok(Bound::new(py, PyRunHandle { handle })?.into_any())
}

fn handles_to_py(py: Python<'_>, handles: Vec<RunHandle>) -> PyResult<Bound<'_, PyAny>> {
    let list = PyList::empty(py);
    for handle in handles {
        list.append(handle_to_py(py, handle)?)?;
    }
    Ok(list.into_any())
}

#[pymethods]
impl PyRunHandle {
    /// The thread.
    #[getter]
    fn thread_id(&self) -> &str {
        self.handle.thread_id.as_str()
    }

    /// The run.
    #[getter]
    fn run_id(&self) -> &str {
        self.handle.run_id.as_str()
    }

    /// The run's status when the handle was made.
    #[getter]
    fn status(&self) -> &'static str {
        convert::run_status(self.handle.status)
    }

    /// The run, by its thread and id.
    #[getter]
    fn run_ref<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::run_ref_to_py(py, &self.handle.run_ref())
    }

    /// The run's status now, read from the store (`status` is the one when the handle was made).
    fn current_status<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { handle.current_status().await.map_err(Failure::from) },
            |py, status| Ok(convert::run_status(status).into_pyobject(py)?.into_any()),
        )
    }

    /// Waits for the run to end and returns its result. A merged run is followed to the run that
    /// merged it. Cancelling the wait leaves the run going.
    fn wait<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { handle.wait().await.map_err(Failure::from) },
            |py, result| convert::run_result_to_py(py, &result),
        )
    }

    fn __repr__(&self) -> String {
        format!(
            "RunHandle(thread_id={:?}, run_id={:?}, status={:?})",
            self.handle.thread_id.as_str(),
            self.handle.run_id.as_str(),
            self.status()
        )
    }
}

// ---- start ----

enum StoreChoice {
    Memory(stonetread::MemoryStore),
    Mysql(String, Arc<tokio::sync::OnceCell<stonetread::MysqlStore>>),
}

fn count(value: &Bound<'_, PyAny>, what: &str) -> PyResult<u32> {
    if value.is_instance_of::<PyBool>() || !value.is_instance_of::<PyInt>() {
        return Err(PyTypeError::new_err(format!(
            "{what} is an int, not {}",
            type_name(value)
        )));
    }
    value.extract::<u32>().map_err(|_| {
        errors::invalid_argument(
            value.py(),
            format!("{what} is a whole number from 0 to 4294967295, not {value}"),
        )
    })
}

fn add_provider(builder: RuntimeBuilder, provider: &Bound<'_, PyAny>) -> PyResult<RuntimeBuilder> {
    if let Ok(openai) = provider.cast::<PyOpenAiCompatible>() {
        return Ok(builder.model_provider(openai.get().provider.clone()));
    }
    if let Ok(scripted) = provider.cast::<PyScriptedProvider>() {
        return Ok(builder.model_provider(scripted.get().provider.clone()));
    }
    Err(PyTypeError::new_err(format!(
        "model_providers= takes qwen_cloud(..), OpenAiCompatible(..) and ScriptedProvider(..), not {}",
        type_name(provider)
    )))
}

/// The settings of `Runtime(..)` (brief 3.3) as a facade builder. Each `None` was left out by the
/// Python class, so the facade's default holds.
// One arm per setting of brief 3.3's table.
#[allow(clippy::too_many_lines)]
fn builder_from(
    config: &Bound<'_, PyDict>,
    runtime: &Bound<'_, PyAny>,
) -> PyResult<(RuntimeBuilder, Option<StoreChoice>, Handed)> {
    let weak = Arc::new(runtime.clone().unbind());
    let mut handed = Handed::new();
    handed.objects.push(weak.clone());
    let mut builder = Runtime::builder();
    let mut store = None;
    for (key, value) in config.iter() {
        let key: String = key.extract()?;
        if value.is_none() {
            continue;
        }
        builder = match key.as_str() {
            "store" => {
                if let Ok(memory) = value.cast::<PyMemoryStore>() {
                    store = Some(StoreChoice::Memory(memory.get().store.clone()));
                } else if let Ok(mysql) = value.cast::<PyMysqlStore>() {
                    let (url, cell) = mysql.get().parts();
                    store = Some(StoreChoice::Mysql(url, cell));
                } else {
                    return Err(PyTypeError::new_err(format!(
                        "store= takes MemoryStore() or MysqlStore(url), not {}",
                        type_name(&value)
                    )));
                }
                builder
            }
            "model_providers" => {
                let mut builder = builder;
                for provider in value.try_iter()? {
                    builder = add_provider(builder, &provider?)?;
                }
                builder
            }
            "agents" => {
                let mut builder = builder;
                for agent in value.try_iter()? {
                    let agent = agent?;
                    let agent = agent.cast::<PyAgent>().map_err(|_| {
                        PyTypeError::new_err(format!(
                            "agents= takes Agent objects, not {}",
                            type_name(&agent)
                        ))
                    })?;
                    builder = builder.agent(agent.get().agent.clone());
                }
                builder
            }
            "agent_resolver" => builder.agent_resolver(ResolverAdapter {
                hook: handed.hook(Hook::method_or_callable(
                    &value,
                    "resolve",
                    "agent_resolver=",
                )?),
            }),
            "observers" => {
                let Ok(observers) = value.cast::<PyDict>() else {
                    return Err(PyTypeError::new_err(format!(
                        "observers= is a dict of name to observer, not {}",
                        type_name(&value)
                    )));
                };
                let mut builder = builder;
                for (name, observer) in observers.iter() {
                    let name = convert::name(&name, "an observer's name")?;
                    let hook = handed.hook(Hook::method_or_callable(
                        &observer,
                        "run_finished",
                        &format!("observers[{name:?}]"),
                    )?);
                    builder = builder.observer(
                        name,
                        ObserverAdapter {
                            hook,
                            runtime: weak.clone(),
                        },
                    );
                }
                builder
            }
            "data" => {
                let data = Arc::new(value.clone().unbind());
                handed.objects.push(data.clone());
                builder.data(PyData(data))
            }
            "gate" => {
                if !value.is_callable() {
                    return Err(PyTypeError::new_err(format!(
                        "gate= is a function (call, ctx) -> Gate, not {}",
                        type_name(&value)
                    )));
                }
                builder.gate(hooks::app_gate(handed.hook(Hook::new(&value)?)))
            }
            "may_answer" => {
                if !value.is_callable() {
                    return Err(PyTypeError::new_err(format!(
                        "may_answer= is a function (question, answer, by) -> bool, not {}",
                        type_name(&value)
                    )));
                }
                builder.may_answer(hooks::may_answer(handed.hook(Hook::new(&value)?)))
            }
            "context_policy" => {
                let policy = value.cast::<PyContextPolicy>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "context_policy= is a ContextPolicy, not {}",
                        type_name(&value)
                    ))
                })?;
                builder.context_policy(policy.get().value.clone())
            }
            "output_speed" => {
                let speed = value.cast::<PyOutputSpeed>().map_err(|_| {
                    PyTypeError::new_err(format!(
                        "output_speed= is an OutputSpeed, not {}",
                        type_name(&value)
                    ))
                })?;
                builder.output_speed(speed.get().value)
            }
            "lease_duration" => builder.lease_duration(convert::duration(&value, &key)?),
            "flush_interval" => builder.flush_interval(convert::duration(&value, &key)?),
            "client_tool_timeout" => builder.client_tool_timeout(convert::duration(&value, &key)?),
            "question_timeout" => builder.question_timeout(convert::duration(&value, &key)?),
            "shutdown_timeout" => builder.shutdown_timeout(convert::duration(&value, &key)?),
            "worker_name" => builder.worker_name(convert::name(&value, "worker_name")?),
            "max_concurrent_runs" => builder.max_concurrent_runs(count(&value, &key)?),
            "max_attempts" => builder.max_attempts(count(&value, &key)?),
            other => {
                return Err(PyTypeError::new_err(format!(
                    "Runtime() got an unexpected setting {other:?}"
                )));
            }
        };
    }
    Ok((builder, store, handed))
}

/// Builds the facade `Runtime` from the settings (`MysqlStore` connects here) and returns the
/// native runtime. `runtime` is a `weakref.ref` to the Python `Runtime`, for the observers.
#[pyfunction]
fn start<'py>(
    py: Python<'py>,
    config: &Bound<'py, PyDict>,
    runtime: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let (builder, store, handed) = builder_from(config, runtime)?;
    errors::awaitable(
        py,
        async move {
            let builder = match store {
                Some(StoreChoice::Memory(store)) => builder.store(store),
                Some(StoreChoice::Mysql(url, cell)) => {
                    builder.store(PyMysqlStore::connected(&url, &cell).await?)
                }
                // The facade's `build()` names the missing store.
                None => builder,
            };
            Ok((builder.build().await?, handed))
        },
        |py, (runtime, handed)| Ok(Bound::new(py, NativeRuntime::new(runtime, handed))?.into_any()),
    )
}

// ---- NativeRuntime ----

type ShutdownTask = Shared<BoxFuture<'static, ()>>;

/// The Python objects a native runtime handed to the facade, and the flag its hooks read before
/// they call Python (brief 2.10, "Cycles through Rust").
struct Handed {
    /// One reference each, made here and shared with the facade's adapters as the same `Arc`:
    /// so `__traverse__` visits each exactly once and the collector sees a cycle through a hook.
    /// The agents' tools are not here: an `Agent` and its `Tool`s may serve several Runtimes, and
    /// a reference two owners visit would let the collector clear what another one still calls.
    objects: Vec<Arc<Py<PyAny>>>,
    closed: Arc<AtomicBool>,
}

impl Handed {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A hook handed to the facade: kept for the collector, and not called once closed.
    fn hook(&mut self, hook: Hook) -> Hook {
        self.objects.push(hook.callable());
        hook.closing_with(&self.closed)
    }
}

/// The facade `Runtime`, shared by a native runtime and its streams until `_close_now()` takes it
/// out: then nothing of this process holds it, and the facade's `Drop` stops the engine.
pub(crate) struct Facade(Mutex<Option<Runtime>>);

impl Facade {
    /// The runtime, or `SHUT_DOWN` once it was closed.
    pub(crate) fn get(&self) -> stonetread::Result<Runtime> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(stonetread::Error::shut_down)
    }

    fn take(&self) -> Option<Runtime> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The facade `Runtime` (`stonetread.Runtime` holds one once started).
#[pyclass(frozen, module = "stonetread", name = "NativeRuntime")]
pub(crate) struct NativeRuntime {
    facade: Arc<Facade>,
    /// The one shutdown of this runtime, shared by a signal, `shutdown()` and `__aexit__`
    /// (brief 2.10).
    shutdown: Mutex<Option<ShutdownTask>>,
    handed: Mutex<Vec<Arc<Py<PyAny>>>>,
    closed: Arc<AtomicBool>,
}

impl NativeRuntime {
    fn new(runtime: Runtime, handed: Handed) -> Self {
        Self {
            facade: Arc::new(Facade(Mutex::new(Some(runtime)))),
            shutdown: Mutex::new(None),
            handed: Mutex::new(handed.objects),
            closed: handed.closed,
        }
    }

    /// The facade runtime, or `ShutDownError` once closed.
    pub(crate) fn rt(&self, py: Python<'_>) -> PyResult<Runtime> {
        self.facade.get().map_err(|error| errors::to_py(py, &error))
    }

    fn shutdown_task(&self) -> ShutdownTask {
        let mut task = self.shutdown.lock().unwrap_or_else(PoisonError::into_inner);
        task.get_or_insert_with(|| {
            let runtime = self.facade.get().ok();
            let spawned = pyo3_async_runtimes::tokio::get_runtime().spawn(async move {
                if let Some(runtime) = runtime {
                    runtime.shutdown().await;
                }
            });
            async move {
                let _ = spawned.await;
            }
            .boxed()
            .shared()
        })
        .clone()
    }

    /// Drops the facade runtime: its `Drop` stops the engine at once, without waiting, and the
    /// Python tasks of its hooks are cancelled as their futures are dropped (brief 2.10).
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(runtime) = self.facade.take() {
            // The engine lets go of its runs on tokio.
            let _tokio = pyo3_async_runtimes::tokio::get_runtime().enter();
            drop(runtime);
        }
    }
}

fn thread_id(thread: &str) -> ThreadId {
    ThreadId::from(thread)
}

fn author(value: &Bound<'_, PyAny>, what: &str) -> PyResult<Author> {
    convert::author(value, what)
}

/// A request body as an AG-UI request: a `dict` written as JSON, or the body as `bytes` or `str`
/// (brief 3.3, ruling 7.25).
fn decode(py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<agui::RunAgentInput> {
    let body: Vec<u8> = if let Ok(bytes) = request.cast::<PyBytes>() {
        bytes.as_bytes().to_vec()
    } else if let Ok(text) = request.cast::<PyString>() {
        text.to_str()?.as_bytes().to_vec()
    } else if request.is_instance_of::<PyDict>() {
        let value = convert::to_json(request, "request")?;
        serde_json::to_vec(&value)
            .map_err(|error| errors::invalid_argument(py, error.to_string()))?
    } else {
        return Err(PyTypeError::new_err(format!(
            "request is the AG-UI request as a dict, or the body as bytes or str, not {}",
            type_name(request)
        )));
    };
    py.detach(|| agui::decode(&body))
        .map_err(|error| errors::to_py(py, &error))
}

fn received_to_py(py: Python<'_>, received: Received) -> PyResult<Bound<'_, PyAny>> {
    let client_tools = PyList::empty(py);
    for tool in &received.client_tools {
        client_tools.append(convert::serialized(py, tool)?)?;
    }
    let skipped: Vec<&str> = received
        .skipped_answers
        .iter()
        .map(stonetread::QuestionId::as_str)
        .collect();
    Record::new(py)
        .set("messages", convert::messages_to_py(py, &received.messages)?)?
        .set("answers", convert::messages_to_py(py, &received.answers)?)?
        .set("client_tools", client_tools)?
        .set("continued", handles_to_py(py, received.continued)?)?
        .set("skipped_answers", skipped)?
        .build("Received")
}

/// `client_tools=`: dicts `{"name", "description", "parameters"}` as core's `ToolSpec`.
fn client_tools_from(py: Python<'_>, tools: &Bound<'_, PyAny>) -> PyResult<Vec<agui::Tool>> {
    let mut specs = Vec::new();
    for (i, tool) in tools.try_iter()?.enumerate() {
        let tool = tool?;
        let value = convert::to_json(&tool, &format!("client_tools[{i}]"))?;
        let spec = serde_json::from_value(value).map_err(|error| {
            errors::invalid_argument(
                py,
                format!(
                    "client_tools[{i}] is a dict with \"name\", \"description\" and \"parameters\": {error}"
                ),
            )
        })?;
        specs.push(spec);
    }
    Ok(specs)
}

fn run_ref_of(run: &Bound<'_, PyAny>) -> PyResult<RunRef> {
    if let Ok(handle) = run.cast::<PyRunHandle>() {
        return Ok(handle.get().handle.run_ref());
    }
    if run.is_instance(&convert::record_class(run.py(), "RunRef")?)? {
        return convert::run_ref_from_py(run);
    }
    Err(PyTypeError::new_err(format!(
        "run is a RunHandle or a RunRef(thread_id, run_id), not {}",
        type_name(run)
    )))
}

/// Where a subscription starts (`after` and `beginning` are checked by the Python class).
pub(crate) fn subscribe_at(after: Option<u64>, beginning: bool, until_idle: bool) -> Subscribe {
    let at = match (after, beginning) {
        (Some(seq), _) => Subscribe::after(seq),
        (None, true) => Subscribe::beginning(),
        (None, false) => Subscribe::join(),
    };
    if until_idle { at.until_idle() } else { at }
}

#[pymethods]
impl NativeRuntime {
    /// Stops the engine at once, without waiting for its runs (a Runtime collected without
    /// `shutdown()`, brief 2.10). Nothing awaits.
    #[pyo3(name = "_close_now")]
    fn close_now(&self) {
        self.close();
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        // Never waits: a lock held elsewhere only hides these from this collection.
        if let Ok(handed) = self.handed.try_lock() {
            for object in handed.iter() {
                visit.call(&**object)?;
            }
        }
        Ok(())
    }

    fn __clear__(&self) {
        self.close();
        let handed =
            std::mem::take(&mut *self.handed.lock().unwrap_or_else(PoisonError::into_inner));
        drop(handed);
    }

    /// Starts the shutdown on tokio and returns at once (the signal handler's).
    #[pyo3(name = "_begin_shutdown")]
    fn begin_shutdown(&self) {
        // The task is spawned; the shared future that would wait for it is not needed here.
        drop(self.shutdown_task());
    }

    fn shutdown<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.shutdown_task();
        errors::awaitable(
            py,
            async move {
                task.await;
                Ok(())
            },
            errors::none,
        )
    }

    fn receive<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.receive(&thread, &input, &by).await?) },
            received_to_py,
        )
    }

    #[pyo3(signature = (thread, agent, *, messages, client_tools, requested_by, run_id, starts_after, skills, output_speed))]
    #[allow(clippy::too_many_arguments)]
    fn run<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: &str,
        messages: &Bound<'py, PyAny>,
        client_tools: Option<&Bound<'py, PyAny>>,
        requested_by: Option<&Bound<'py, PyAny>>,
        run_id: Option<String>,
        starts_after: Option<String>,
        skills: &Bound<'py, PyAny>,
        output_speed: Option<&PyOutputSpeed>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let mut request = RunRequest::new(&thread, agent)
            .messages(convert::messages_from_py(messages, "messages")?);
        // Not given: the run takes the client tools of the run it continues; a list, even an
        // empty one, is what it offers.
        if let Some(tools) = client_tools.filter(|tools| !tools.is_none()) {
            request = request.client_tools(client_tools_from(py, tools)?);
        }
        if let Some(by) = convert::opt_author(requested_by, "requested_by")? {
            request = request.requested_by(by);
        }
        if let Some(run_id) = run_id {
            request = request.run_id(run_id);
        }
        if let Some(after) = starts_after {
            request = request.starts_after(after);
        }
        for skill in convert::strings(skills, "skills")? {
            request = request.skill(skill);
        }
        if let Some(speed) = output_speed {
            request = request.output_speed(speed.value);
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.run(request).await?) },
            handle_to_py,
        )
    }

    fn append<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        messages: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let messages = convert::messages_from_py(messages, "messages")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.append(&thread, messages).await?) },
            |py, seq: u64| Ok(seq.into_pyobject(py)?.into_any()),
        )
    }

    fn answer<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        answers: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let mut list = Vec::new();
        for answer in answers.try_iter()? {
            let answer = answer?;
            let answer = answer.cast::<PyAnswer>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "answers is a list of Answer (Answer.approve(..), .reject(..), .reply(..)), not {}",
                    type_name(&answer)
                ))
            })?;
            list.push(answer.get().value.clone());
        }
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.answer(&thread, list, &by).await?) },
            handle_to_py,
        )
    }

    fn submit_tool_results<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        results: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let mut list = Vec::new();
        for result in results.try_iter()? {
            list.push(convert::client_tool_result_from_py(&result?)?);
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.submit_tool_results(&thread, list).await?) },
            handles_to_py,
        )
    }

    fn cancel<'py>(&self, py: Python<'py>, run: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let run = run_ref_of(run)?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.cancel(&run).await?) },
            errors::none,
        )
    }

    fn run_handle<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        run_id: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let run = RunRef {
            thread_id: thread_id(thread),
            run_id: run_id.into(),
        };
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.run_handle(&run).await?) },
            handle_to_py,
        )
    }

    fn cancel_thread<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.cancel_thread(&thread).await?) },
            errors::none,
        )
    }

    fn subscribe(
        &self,
        thread: &str,
        after: Option<u64>,
        beginning: bool,
        until_idle: bool,
    ) -> PyResult<SubscriptionBatches> {
        SubscriptionBatches::new(
            self.facade.clone(),
            thread,
            subscribe_at(after, beginning, until_idle),
        )
    }

    fn sse(
        &self,
        thread: &str,
        after: Option<u64>,
        beginning: bool,
        until_idle: bool,
    ) -> PyResult<SseChunks> {
        SseChunks::new(
            self.facade.clone(),
            thread,
            subscribe_at(after, beginning, until_idle),
        )
    }

    fn watch(&self, threads: &Bound<'_, PyAny>) -> PyResult<WatchBatches> {
        WatchBatches::new(self.facade.clone(), &convert::strings(threads, "threads")?)
    }

    fn snapshot<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.snapshot(&thread).await?) },
            |py, snapshot| convert::serialized(py, &snapshot),
        )
    }

    fn stored_messages<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.stored_messages(&thread).await?) },
            |py, messages| {
                let list = PyList::empty(py);
                for message in &messages {
                    list.append(convert::stored_message_to_py(py, message)?)?;
                }
                Ok(list.into_any())
            },
        )
    }

    fn last_event_seq<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.last_event_seq(&thread).await?) },
            |py, seq: u64| Ok(seq.into_pyobject(py)?.into_any()),
        )
    }

    #[pyo3(signature = (*, agent, threads, limit))]
    fn run_summaries<'py>(
        &self,
        py: Python<'py>,
        agent: Option<String>,
        threads: Option<&Bound<'py, PyAny>>,
        limit: Option<u32>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut query = RunSummaryQuery::new();
        if let Some(threads) = threads.filter(|threads| !threads.is_none()) {
            query = query.threads(convert::strings(threads, "threads")?);
        }
        if let Some(agent) = agent {
            query = query.agent(agent);
        }
        if let Some(limit) = limit {
            query = query.limit(limit);
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.run_summaries(query).await?) },
            |py, summaries| {
                let list = PyList::empty(py);
                for summary in &summaries {
                    list.append(convert::run_summary_to_py(py, summary)?)?;
                }
                Ok(list.into_any())
            },
        )
    }

    #[pyo3(signature = (*, granted_by, agent, thread, include_revoked))]
    fn grants<'py>(
        &self,
        py: Python<'py>,
        granted_by: Option<&Bound<'py, PyAny>>,
        agent: Option<String>,
        thread: Option<String>,
        include_revoked: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut query = GrantQuery::new();
        if let Some(by) = convert::opt_author(granted_by, "granted_by")? {
            query = query.granted_by(by);
        }
        if let Some(agent) = agent {
            query = query.agent(agent);
        }
        if let Some(thread) = thread {
            query = query.thread(&thread_id(&thread));
        }
        if include_revoked {
            query = query.include_revoked();
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.grants(query).await?) },
            |py, grants| {
                let list = PyList::empty(py);
                for grant in &grants {
                    list.append(convert::grant_to_py(py, grant)?)?;
                }
                Ok(list.into_any())
            },
        )
    }

    #[pyo3(signature = (agent, key, *, granted_by, account, requested_by, any_requester, thread, every_thread, expires_in))]
    #[allow(clippy::too_many_arguments)]
    fn grant<'py>(
        &self,
        py: Python<'py>,
        agent: String,
        key: String,
        granted_by: &Bound<'py, PyAny>,
        account: Option<String>,
        requested_by: Option<&Bound<'py, PyAny>>,
        any_requester: bool,
        thread: Option<String>,
        every_thread: bool,
        expires_in: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut grant = NewGrant::new(agent, key).granted_by(author(granted_by, "granted_by")?);
        if let Some(account) = account {
            grant = grant.account(account);
        }
        if let Some(by) = convert::opt_author(requested_by, "requested_by")? {
            grant = grant.requested_by(by);
        }
        if any_requester {
            grant = grant.any_requester();
        }
        if let Some(thread) = thread {
            grant = grant.thread(&thread_id(&thread));
        }
        if every_thread {
            grant = grant.every_thread();
        }
        if let Some(d) = convert::opt_duration(expires_in, "expires_in")? {
            grant = grant.expires_in(d);
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.grant(grant).await?) },
            |py, grant| convert::grant_to_py(py, &grant),
        )
    }

    fn revoke_grant<'py>(
        &self,
        py: Python<'py>,
        grant_id: u64,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                Ok(runtime
                    .revoke_grant(stonetread::GrantId(grant_id), &by)
                    .await?)
            },
            errors::none,
        )
    }

    fn archive_thread<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.archive_thread(&thread).await?) },
            errors::none,
        )
    }

    fn delete_thread<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.delete_thread(&thread).await?) },
            errors::none,
        )
    }

    fn __repr__(&self) -> String {
        match self.facade.get() {
            Ok(runtime) => format!("{runtime:?}"),
            Err(_) => "NativeRuntime(closed)".to_owned(),
        }
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyRunHandle>()?;
    m.add_class::<NativeRuntime>()?;
    m.add_function(wrap_pyfunction!(start, m)?)?;
    Ok(())
}
