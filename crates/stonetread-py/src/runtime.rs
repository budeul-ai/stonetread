//! Native runtime and run handles used by the Python facade. Each asynchronous method converts
//! its Python arguments before awaiting the Rust runtime.

use std::collections::BTreeMap;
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
    Author, GrantQuery, NewGrant, RunHandle, RunRequest, RunSummaryQuery, Runtime, RuntimeBuilder,
    TaskRequest, ThreadId, agui::Received, agui::Subscribe,
};

use crate::agent::PyAgent;
use crate::bridge::{Hook, LoopClaim, type_name};
use crate::convert::{self, Record};
use crate::errors::{self, Failure};
use crate::hooks::{self, ObserverAdapter, ResolverAdapter};
use crate::policy::{PyContextPolicy, PyOutputSpeed};
use crate::provider::{PyGemini, PyOpenAiCompatible, PyScriptedProvider};
use crate::question::PyAnswer;
use crate::store::{PyMemoryStore, PyMysqlStore};
use crate::stream::{
    Opening, ResponseSubscription, RunTextSubscription, TaskSubscription, WatchSubscription,
};
use crate::tasks::background;
use crate::tool::PyData;

// ---- durable plans ----

#[pyclass(frozen, module = "stonetread.dispatch", name = "DispatchHandle")]
struct PyDispatchHandle {
    inner: stonetread::dispatch::DispatchHandle,
}

fn dispatch_handle_to_py(
    py: Python<'_>,
    inner: stonetread::dispatch::DispatchHandle,
) -> PyResult<Bound<'_, PyAny>> {
    Ok(Bound::new(py, PyDispatchHandle { inner })?.into_any())
}

fn snapshot_to_py(
    py: Python<'_>,
    snapshot: stonetread::dispatch::DispatchSnapshot,
) -> PyResult<Bound<'_, PyAny>> {
    let steps = PyList::empty(py);
    for step in snapshot.steps {
        let status = serde_json::to_value(step.status).expect("step status is a string");
        steps.append(
            Record::new(py)
                .set("agent", step.agent.as_str())?
                .set("status", convert::to_py(py, &status)?)?
                .set(
                    "first_run_id",
                    step.first_run_id.as_ref().map(stonetread::RunId::as_str),
                )?
                .set(
                    "run_id",
                    step.run_id.as_ref().map(stonetread::RunId::as_str),
                )?
                .set("reason", step.reason)?
                .build("DispatchStep")?,
        )?;
    }
    let status = serde_json::to_value(snapshot.status).expect("dispatch status is a string");
    Record::new(py)
        .set("thread_id", snapshot.thread_id.as_str())?
        .set("message_id", snapshot.message_id.as_str())?
        .set("message_seq", snapshot.message_seq)?
        .set("status", convert::to_py(py, &status)?)?
        .set("steps", steps.to_tuple())?
        .set(
            "final_message",
            snapshot
                .final_message
                .as_ref()
                .map(|m| convert::message_to_py(py, m))
                .transpose()?,
        )?
        .build("DispatchSnapshot")
}

fn dispatch_plan(
    py: Python<'_>,
    plan: &Bound<'_, PyAny>,
) -> PyResult<stonetread::dispatch::DispatchPlan> {
    let agents: Vec<String> = plan.getattr("agents")?.extract()?;
    let offers = plan.getattr("offers")?;
    let mut result = None;
    for (index, agent) in agents.into_iter().enumerate() {
        let mut step = match result {
            None => stonetread::dispatch::DispatchPlan::start(agent),
            Some(previous) => stonetread::dispatch::DispatchPlan::then_on_success(previous, agent),
        };
        if index < offers.len()? {
            let offer = offers.get_item(index)?;
            if !offer.is_none() {
                step = step.client_tools(client_tools_from(py, &offer)?);
            }
        }
        result = Some(step);
    }
    result.ok_or_else(|| PyTypeError::new_err("plan needs at least one agent"))
}

#[pymethods]
impl PyDispatchHandle {
    #[getter]
    fn thread_id(&self) -> &str {
        self.inner.thread_id().as_str()
    }
    #[getter]
    fn message_id(&self) -> &str {
        self.inner.message_id().as_str()
    }
    #[getter]
    fn replayed(&self) -> bool {
        self.inner.replayed
    }
    fn wait<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let job = self.inner.clone();
        errors::coroutine(py, async move { Ok(job.wait().await?) }, snapshot_to_py)
    }
    fn snapshot<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let job = self.inner.clone();
        errors::coroutine(py, async move { Ok(job.snapshot().await?) }, snapshot_to_py)
    }
    fn cancel<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let job = self.inner.clone();
        errors::coroutine(py, async move { Ok(job.cancel().await?) }, errors::none)
    }
}

// ---- RunHandle ----

/// A run address. A reattached handle defers its first read until use.
#[pyclass(frozen, module = "stonetread", name = "RunHandle")]
pub(crate) struct PyRunHandle {
    pub(crate) handle: RunHandle,
}

pub(crate) fn handle_to_py(py: Python<'_>, handle: RunHandle) -> PyResult<Bound<'_, PyAny>> {
    Ok(Bound::new(py, PyRunHandle { handle })?.into_any())
}

fn progress_to_py(py: Python<'_>, progress: stonetread::RunProgress) -> PyResult<Bound<'_, PyAny>> {
    Record::new(py)
        .set("origin", convert::run_ref_to_py(py, &progress.origin)?)?
        .set("agent", progress.agent.as_str())?
        .set("current", handle_to_py(py, progress.current)?)?
        .set("usage", convert::usage_to_py(py, &progress.usage)?)?
        .build("RunProgress")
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
    /// The conversation id, or None for an independent run.
    #[getter]
    fn thread_id(&self) -> Option<&str> {
        convert::conversation_id(&self.handle.scope)
    }

    /// The run.
    #[getter]
    fn run_id(&self) -> &str {
        self.handle.run_id.as_str()
    }

    /// Status at admission or progress lookup. A handle built from a reference has no snapshot.
    #[getter]
    fn status(&self) -> Option<&'static str> {
        self.handle.status.map(convert::run_status)
    }

    /// The run, by its thread and id.
    #[getter]
    fn run_ref<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::run_ref_to_py(py, &self.handle.run_ref())
    }

    /// Read the caller's private roots launched from this run into this thread.
    #[pyo3(signature = (thread, *, by))]
    fn launched_tasks<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(handle.launched_tasks(&thread, &by).await?) },
            |py, tasks| {
                let list = PyList::empty(py);
                for task in tasks {
                    list.append(crate::tasks::handle_to_py(py, task)?)?;
                }
                Ok(list.into_any())
            },
        )
    }

    /// Read the caller's effective run, current continuation and committed usage.
    #[pyo3(signature = (*, by))]
    fn progress<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let by = author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(handle.progress(&by).await?) },
            progress_to_py,
        )
    }

    /// Answer only questions belonging to this exact run and scope.
    #[pyo3(signature = (answers, *, by))]
    fn answer<'py>(
        &self,
        py: Python<'py>,
        answers: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let answers = answer_batch(answers)?;
        let by = author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(handle.answer(answers, &by).await?) },
            handle_to_py,
        )
    }

    /// Submit a decision once, preserving the original caller, run and question.
    #[pyo3(signature = (answers, *, by, request_id))]
    fn answer_once<'py>(
        &self,
        py: Python<'py>,
        answers: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        request_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let answers = answer_batch(answers)?;
        let by = author(by, "by")?;
        errors::coroutine(
            py,
            async move {
                handle.answer_once(&request_id, answers, &by).await?;
                Ok(())
            },
            errors::none,
        )
    }

    /// Stop this run and close pending questions and tool calls.
    fn cancel<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(py, async move { Ok(handle.cancel().await?) }, errors::none)
    }

    /// Read this standalone journal, including private input and tool outputs.
    fn messages<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { Ok(handle.messages().await?) },
            stored_messages_to_py,
        )
    }

    /// Return the plan owning this run or its continuation, if any.
    fn dispatch<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { Ok(handle.dispatch().await?) },
            |py, job| match job {
                Some(inner) => dispatch_handle_to_py(py, inner),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Load the continuation and dispatch graph for this authorized scope.
    fn relations<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { Ok(handle.relations().await?) },
            |py, value| Ok(Bound::new(py, crate::results::PyRunRelations(value))?.into_any()),
        )
    }

    /// Metadata for an original call without arguments or results.
    fn tool_call<'py>(&self, py: Python<'py>, tool_call_id: String) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        errors::coroutine(
            py,
            async move { Ok(handle.tool_call(&tool_call_id.into()).await?) },
            |py, value| match value {
                Some(meta) => crate::results::call_to_py(py, &meta),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Authorized calls in this request and its continuations. Results stay private.
    #[pyo3(signature = (*, by))]
    fn tool_results<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let by = author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(handle.tool_results(&by).await?) },
            crate::results::results_to_py,
        )
    }

    /// Resolve a successful call by ID or an exact saved revision.
    #[pyo3(signature=(call, *, by=None))]
    fn tool_result<'py>(
        &self,
        py: Python<'py>,
        call: &Bound<'py, PyAny>,
        by: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let handle = self.handle.clone();
        let by = convert::opt_author(by, "by")?;
        if let Some(pointer) = crate::results::reference(call)? {
            return errors::coroutine(
                py,
                async move { Ok(pointer.resolve(&handle, by.as_ref()).await?) },
                crate::results::optional_result,
            );
        }
        let id = convert::text_arg(call)?.into();
        errors::coroutine(
            py,
            async move { Ok(handle.tool_result(&id, by.as_ref()).await?) },
            crate::results::optional_result,
        )
    }

    /// Read the exact stored run's status, without following continuations.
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

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "RunHandle(thread_id={}, run_id={}, status={})",
            self.thread_id().into_pyobject(py)?.repr()?,
            PyString::new(py, self.handle.run_id.as_str()).repr()?,
            self.status().into_pyobject(py)?.repr()?
        ))
    }
}

// ---- start ----

enum StoreChoice {
    Memory(stonetread::MemoryStore),
    Mysql(
        String,
        Arc<tokio::sync::OnceCell<stonetread::store::MysqlStore>>,
    ),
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
    if let Ok(gemini) = provider.cast::<PyGemini>() {
        return Ok(builder.model_provider(gemini.get().provider.clone()));
    }
    if let Ok(scripted) = provider.cast::<PyScriptedProvider>() {
        return Ok(builder.model_provider(scripted.get().provider.clone()));
    }
    Err(PyTypeError::new_err(format!(
        "model_providers= takes openai(..), openai_responses(..), qwen_cloud(..), gemini(..), Gemini(..), OpenAiCompatible(..) and ScriptedProvider(..), not {}",
        type_name(provider)
    )))
}

fn store_choice(value: &Bound<'_, PyAny>) -> PyResult<StoreChoice> {
    if let Ok(memory) = value.cast::<PyMemoryStore>() {
        return Ok(StoreChoice::Memory(memory.get().store.clone()));
    }
    if let Ok(mysql) = value.cast::<PyMysqlStore>() {
        let (url, cell) = mysql.get().parts();
        return Ok(StoreChoice::Mysql(url, cell));
    }
    Err(PyTypeError::new_err(format!(
        "store= takes MemoryStore() or MysqlStore(url), not {}",
        type_name(value)
    )))
}

/// Omitted fields keep the Rust defaults. Conversion preserves explicit zero.
fn worker_settings(value: &Bound<'_, PyAny>) -> PyResult<stonetread::WorkerSettings> {
    let mut settings = stonetread::WorkerSettings::default();
    let name = value.getattr("name")?;
    if !name.is_none() {
        settings.name = convert::name(&name, "worker.name")?;
    }
    for (key, field) in [
        ("lease_duration", &mut settings.lease_duration),
        ("flush_interval", &mut settings.flush_interval),
        ("store_write_timeout", &mut settings.store_write_timeout),
        ("shutdown_timeout", &mut settings.shutdown_timeout),
        ("observer_retry_for", &mut settings.observer_retry_for),
    ] {
        let v = value.getattr(key)?;
        if !v.is_none() {
            *field = convert::duration(&v, &format!("worker.{key}"))?;
        }
    }
    let retry = value.getattr("store_retry_for")?;
    if !retry.is_none() {
        settings.store_retry_for = Some(convert::duration(&retry, "worker.store_retry_for")?);
    }
    for (key, field) in [
        ("max_concurrent_runs", &mut settings.max_concurrent_runs),
        ("max_attempts", &mut settings.max_attempts),
    ] {
        let v = value.getattr(key)?;
        if !v.is_none() {
            *field = count(&v, &format!("worker.{key}"))?;
        }
    }
    Ok(settings)
}

fn execution_limits(value: &Bound<'_, PyAny>) -> PyResult<stonetread::ExecutionLimits> {
    let mut limits = stonetread::ExecutionLimits::default();
    for (key, field) in [
        ("hook_timeout", &mut limits.hook_timeout),
        ("tool_timeout", &mut limits.tool_timeout),
        ("operation_timeout", &mut limits.operation_timeout),
        ("question_timeout", &mut limits.question_timeout),
    ] {
        let v = value.getattr(key)?;
        if !v.is_none() {
            *field = Some(convert::duration(&v, &format!("limits.{key}"))?);
        }
    }
    for (key, field) in [
        ("client_tool_timeout", &mut limits.client_tool_timeout),
        ("subagent_timeout", &mut limits.subagent_timeout),
    ] {
        let v = value.getattr(key)?;
        if !v.is_none() {
            *field = convert::duration(&v, &format!("limits.{key}"))?;
        }
    }
    let tools = value.getattr("max_parallel_tools")?;
    if !tools.is_none() {
        limits.max_parallel_tools = Some(count(&tools, "limits.max_parallel_tools")? as usize);
    }
    let tasks = value.getattr("max_subagents_per_step")?;
    if !tasks.is_none() {
        limits.max_subagents_per_step = count(&tasks, "limits.max_subagents_per_step")? as usize;
    }
    let calls = value.getattr("operation_max_model_calls")?;
    if !calls.is_none() {
        limits.operation_max_model_calls = Some(count(&calls, "limits.operation_max_model_calls")?);
    }
    let tokens = value.getattr("operation_max_tokens")?;
    if !tokens.is_none() {
        if tokens.is_instance_of::<PyBool>() || !tokens.is_instance_of::<PyInt>() {
            return Err(PyTypeError::new_err(
                "limits.operation_max_tokens expects an integer",
            ));
        }
        limits.operation_max_tokens = Some(tokens.extract::<u64>().map_err(|_| {
            errors::invalid_argument(tokens.py(), "limits.operation_max_tokens must fit u64")
        })?);
    }
    Ok(limits)
}

/// Apply a setting that needs no Python references after startup.
fn apply_setting(
    mut builder: RuntimeBuilder,
    key: &str,
    value: &Bound<'_, PyAny>,
) -> PyResult<RuntimeBuilder> {
    Ok(match key {
        "context_policy" => {
            let policy = value.cast::<PyContextPolicy>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "context_policy= is a ContextPolicy, not {}",
                    type_name(value)
                ))
            })?;
            builder.context_policy(policy.get().value.clone())
        }
        "output_speed" => {
            let speed = value.cast::<PyOutputSpeed>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "output_speed= is an OutputSpeed, not {}",
                    type_name(value)
                ))
            })?;
            builder.output_speed(speed.get().value)
        }
        "worker" => builder.worker(worker_settings(value)?),
        "limits" => builder.limits(execution_limits(value)?),
        "delegated_approvals" => builder.delegated_approvals(value.extract()?),
        "allow_threadless_tasks" => builder.allow_threadless_tasks(value.extract()?),
        "require_declared_permissions" => {
            if value.extract::<bool>()? {
                builder.require_declared_permissions()
            } else {
                builder
            }
        }
        "retired_observers" => {
            for name in convert::strings(value, key)? {
                builder = builder.retire_observer(name);
            }
            builder
        }
        other => {
            return Err(PyTypeError::new_err(format!(
                "Runtime() got an unexpected setting {other:?}"
            )));
        }
    })
}

fn task_leads(
    mut builder: RuntimeBuilder,
    key: &str,
    value: &Bound<'_, PyAny>,
    handed: &mut Handed,
) -> PyResult<RuntimeBuilder> {
    if key == "background_task_policy" {
        let hook = handed.policy_hook(
            value,
            key,
            "(request) -> BackgroundStart, BackgroundAccess or None",
        )?;
        return Ok(builder
            .background_task_policy(move |request| background::authorize(hook.clone(), request)));
    }
    if key == "task_lead_policy" {
        let hook =
            handed.policy_hook(value, key, "(thread, agent, by) -> Collaboration or None")?;
        return Ok(builder.task_lead_policy(move |thread, agent, by| {
            hooks::task_lead_policy(hook.clone(), thread, agent, by)
        }));
    }
    let leads = value.cast::<PyDict>().map_err(|_| {
        PyTypeError::new_err("task_leads must map agent keys to Collaboration settings")
    })?;
    for (key, policy) in leads.copy()?.iter() {
        let key = convert::name(&key, "task lead")?;
        let policy = policy
            .cast::<crate::tasks::PyCollaboration>()
            .map_err(|_| PyTypeError::new_err("each task lead requires Collaboration settings"))?;
        builder = builder.task_lead(key, policy.get().value.clone());
    }
    Ok(builder)
}

fn observers(
    mut builder: RuntimeBuilder,
    key: &str,
    value: &Bound<'_, PyAny>,
    handed: &mut Handed,
    weak: &Arc<Py<PyAny>>,
) -> PyResult<RuntimeBuilder> {
    let Ok(observers) = value.cast::<PyDict>() else {
        return Err(PyTypeError::new_err(format!(
            "{key}= is a dict of name to observer, not {}",
            type_name(value)
        )));
    };
    for (name, observer) in observers.copy()?.iter() {
        let name = convert::name(&name, "an observer's name")?;
        let task = key == "task_observers";
        let hook = handed.hook(Hook::method_or_callable(
            &observer,
            if task {
                "task_finished"
            } else {
                "run_finished"
            },
            &format!("{key}[{name:?}]"),
        )?);
        let observe_stops = !task
            && match observer.getattr_opt("observe_stops")? {
                None => false,
                Some(value) if value.is_instance_of::<PyBool>() => value.extract::<bool>()?,
                Some(_) => {
                    return Err(PyTypeError::new_err(format!(
                        "observers[{name:?}].observe_stops must be a bool"
                    )));
                }
            };
        let adapter = ObserverAdapter {
            observe_stops,
            hook,
            runtime: weak.clone(),
        };
        builder = if task {
            let waiting = observer
                .getattr_opt("task_waiting_input")?
                .map(|callback| Hook::new(&callback).map(|hook| handed.hook(hook)))
                .transpose()?;
            builder.task_observer(
                name,
                hooks::TaskAdapter {
                    finished: adapter,
                    waiting,
                },
            )
        } else {
            builder.observer(name, adapter)
        };
    }
    Ok(builder)
}

/// Bind the runtime's providers, agents, Python callbacks and shared data.
/// A setting left as `None` keeps the Rust builder's default.
fn builder_from(
    config: &Bound<'_, PyDict>,
    runtime: &Bound<'_, PyAny>,
    claim: LoopClaim,
) -> PyResult<(RuntimeBuilder, Option<StoreChoice>, Handed)> {
    let weak = Arc::new(runtime.clone().unbind());
    let mut handed = Handed::new(claim);
    handed.objects.push(weak.clone());
    let mut builder = Runtime::builder().data(claim);
    let mut store = None;
    for (key, value) in config.copy()?.iter() {
        let key: String = key.extract()?;
        if value.is_none() {
            continue;
        }
        builder = match key.as_str() {
            "store" => {
                store = Some(store_choice(&value)?);
                builder
            }
            "file_store" => {
                builder.file_store(crate::files::FileAdapter::bind(&value, &mut handed)?)
            }
            "model_providers" => {
                let mut builder = builder;
                for provider in value.try_iter()? {
                    builder = add_provider(builder, &provider?)?;
                }
                builder
            }
            "task_leads" | "task_lead_policy" | "background_task_policy" => {
                task_leads(builder, &key, &value, &mut handed)?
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
            "catalog" | "agent_source" | "source_layer" | "agent_policy" => {
                crate::definition::bind(builder, &key, &value, &mut handed)?
            }
            "agent_resolver" => builder.agent_resolver(ResolverAdapter {
                hook: handed.hook(Hook::method_or_callable(
                    &value,
                    "resolve",
                    "agent_resolver=",
                )?),
            }),
            "observers" | "task_observers" => observers(builder, &key, &value, &mut handed, &weak)?,
            "data" => {
                let data = Arc::new(value.clone().unbind());
                handed.objects.push(data.clone());
                builder.data(PyData(data))
            }
            "gate" => {
                let hook =
                    handed.policy_hook(&value, "gate", "(call, ctx) -> PermissionDecision")?;
                builder.gate(hooks::app_gate(hook))
            }
            "may_view_question" => {
                let hook =
                    handed.policy_hook(&value, "may_view_question", "(question, by) -> bool")?;
                builder.may_view_question(move |q, by| {
                    hooks::question_policy(hook.clone(), q, None, by)
                })
            }
            "may_answer" => {
                let hook =
                    handed.policy_hook(&value, "may_answer", "(question, answer, by) -> bool")?;
                builder.may_answer(move |q, answer, by| {
                    hooks::question_policy(hook.clone(), q, Some(answer), by)
                })
            }
            _ => apply_setting(builder, &key, &value)?,
        };
    }
    Ok((builder, store, handed))
}

#[pyfunction]
fn build_validator<'py>(
    py: Python<'py>,
    config: &Bound<'py, PyDict>,
    runtime: &Bound<'py, PyAny>,
    claim: u64,
) -> PyResult<Bound<'py, PyAny>> {
    let (builder, _, handed) = builder_from(config, runtime, LoopClaim(claim))?;
    crate::definition::preflight(py, builder, handed)
}

/// Builds the facade `Runtime` from the settings (`MysqlStore` connects here) and returns the
/// native runtime. `runtime` is a `weakref.ref` to the Python `Runtime`, for the observers.
#[pyfunction]
fn start<'py>(
    py: Python<'py>,
    config: &Bound<'py, PyDict>,
    runtime: &Bound<'py, PyAny>,
    claim: u64,
) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::handle()?;
    let (builder, store, handed) = builder_from(config, runtime, LoopClaim(claim))?;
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
        |py, (runtime, handed)| Ok(Bound::new(py, NativeRuntime::new(runtime, handed)?)?.into_any()),
    )
}

// ---- NativeRuntime ----

type ShutdownTask = Shared<BoxFuture<'static, ()>>;

/// The Python references traversed by GC and the loop registration of this Runtime.
pub(crate) struct Handed {
    /// One reference each, made here and shared with the facade's adapters as the same `Arc`:
    /// so `__traverse__` visits each exactly once and the collector sees a cycle through a hook.
    /// The agents' tools are not here: an `Agent` and its `Tool`s may serve several Runtimes, and
    /// a reference two owners visit would let the collector clear what another one still calls.
    objects: Vec<Arc<Py<PyAny>>>,
    claim: LoopClaim,
}

impl Handed {
    fn new(claim: LoopClaim) -> Self {
        Self {
            objects: Vec::new(),
            claim,
        }
    }

    pub(crate) fn traverse(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        for object in &self.objects {
            visit.call(&**object)?;
        }
        Ok(())
    }

    fn policy_hook(
        &mut self,
        value: &Bound<'_, PyAny>,
        name: &str,
        signature: &str,
    ) -> PyResult<Hook> {
        if !value.is_callable() {
            return Err(PyTypeError::new_err(format!(
                "{name}= is a function {signature}, not {}",
                type_name(value)
            )));
        }
        Ok(self.hook(Hook::new(value)?))
    }

    /// A hook handed to the facade: kept for the collector, and not called once closed.
    pub(crate) fn hook(&mut self, mut hook: Hook) -> Hook {
        hook.bind(self.claim, &mut self.objects);
        hook
    }
}

/// The facade `Runtime`, shared by a native runtime and its streams until `_close_now()` takes it
/// out: then nothing of this process holds it, and the facade's `Drop` stops the engine.
pub(crate) struct Facade(Mutex<Option<Runtime>>);

impl Drop for Facade {
    fn drop(&mut self) {
        // In the child there are no Tokio workers to run a parent Runtime's Drop.
        if crate::rt::forked() {
            let inherited = self
                .0
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            std::mem::forget(inherited);
        }
    }
}

impl Facade {
    /// The runtime, or `SHUT_DOWN` once it was closed.
    pub(crate) fn get(&self) -> stonetread::Result<Runtime> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(stonetread::Error::shut_down)
    }

    pub(crate) fn close(&self) {
        let Ok(tokio) = crate::rt::handle() else {
            return;
        };
        let engine = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(engine) = engine {
            let _tokio = tokio.enter();
            engine.shutdown_now();
        }
    }
}

/// The facade `Runtime` (`stonetread.Runtime` holds one once started).
#[pyclass(frozen, module = "stonetread", name = "NativeRuntime")]
pub(crate) struct NativeRuntime {
    facade: Arc<Facade>,
    retired: Arc<AtomicBool>,
    /// The one shutdown of this runtime, shared by a signal, `shutdown()` and `__aexit__`.
    shutdown: Mutex<Option<ShutdownTask>>,
    handed: Mutex<Vec<Arc<Py<PyAny>>>>,
}

impl NativeRuntime {
    fn new(runtime: Runtime, handed: Handed) -> PyResult<Self> {
        let facade = Arc::new(Facade(Mutex::new(Some(runtime))));
        let retired = handed
            .claim
            .attach(&facade)
            .inspect_err(|_| facade.close())?;
        Ok(Self {
            facade,
            retired,
            shutdown: Mutex::new(None),
            handed: Mutex::new(handed.objects),
        })
    }

    /// The facade runtime, or `ShutDownError` once closed.
    pub(crate) fn rt(&self, py: Python<'_>) -> PyResult<Runtime> {
        crate::rt::check_process()?;
        self.facade.get().map_err(|error| errors::to_py(py, &error))
    }

    fn shutdown_task(&self) -> PyResult<ShutdownTask> {
        let tokio = crate::rt::handle()?;
        let mut task = self.shutdown.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(task
            .get_or_insert_with(|| {
                let runtime = self.facade.get().ok();
                let spawned = tokio.spawn(async move {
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
            .clone())
    }

    /// Drops the facade runtime: its `Drop` stops the engine at once, without waiting, and the
    /// Python tasks of its hooks are cancelled as their futures are dropped.
    fn close(&self) {
        // An abruptly stopped owner hands its work to another engine. A late Python
        // result, including asyncio.run cancelling its remaining tasks, belongs to the
        // retired generation and cannot settle a call on behalf of its successor.
        self.retired.store(true, Ordering::Release);
        self.facade.close();
    }
}

fn stored_messages_to_py(
    py: Python<'_>,
    messages: Vec<stonetread::StoredMessage>,
) -> PyResult<Bound<'_, PyAny>> {
    let list = PyList::empty(py);
    for message in messages {
        list.append(convert::stored_message_to_py(py, &message)?)?;
    }
    Ok(list.into_any())
}

fn thread_id(thread: &str) -> ThreadId {
    ThreadId::from(thread)
}

fn author(value: &Bound<'_, PyAny>, what: &str) -> PyResult<Author> {
    convert::author(value, what)
}

/// A request body as an AG-UI request: a `dict` written as JSON, or the body as `bytes` or `str`.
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

fn agui_options(
    skills: &Bound<'_, PyAny>,
    output_speed: Option<&PyOutputSpeed>,
    starts_after: Option<String>,
) -> PyResult<stonetread::agui::AguiRunOptions> {
    let mut options =
        stonetread::agui::AguiRunOptions::new().skills(convert::strings(skills, "skills")?);
    if let Some(speed) = output_speed {
        options = options.output_speed(speed.value);
    }
    if let Some(after) = starts_after {
        options = options.starts_after(after);
    }
    Ok(options)
}

fn cursor_sequence(cursor: &Bound<'_, PyAny>, field: &str) -> PyResult<u64> {
    let value = cursor.getattr(field)?;
    if value.is_instance_of::<PyBool>() || !value.is_instance_of::<PyInt>() {
        return Err(PyTypeError::new_err(format!(
            "cursor.{field} must be an integer"
        )));
    }
    value.extract().map_err(|_| {
        errors::invalid_argument(
            cursor.py(),
            format!("cursor.{field} is outside the unsigned 64-bit range"),
        )
    })
}

fn output_cursor(
    py: Python<'_>,
    cursor: &Bound<'_, PyAny>,
) -> PyResult<stonetread::output::OutputCursor> {
    if !cursor.is_instance(&convert::record_class(py, "OutputCursor")?)? {
        return Err(PyTypeError::new_err(
            "cursor must be an OutputCursor or None",
        ));
    }
    Ok(stonetread::output::OutputCursor {
        thread_id: ThreadId::from(cursor.getattr("thread_id")?.extract::<String>()?),
        after_seq: cursor_sequence(cursor, "after_seq")?,
        through_seq: cursor_sequence(cursor, "through_seq")?,
    })
}

fn run_text_cursor(cursor: &Bound<'_, PyAny>) -> PyResult<stonetread::agui::RunTextCursor> {
    if !cursor.is_instance(&convert::record_class(cursor.py(), "RunTextCursor")?)? {
        return Err(PyTypeError::new_err(
            "after must be a RunTextCursor or None",
        ));
    }
    let run = convert::run_ref_from_py(&cursor.getattr("run")?)?;
    Ok(stonetread::agui::RunTextCursor {
        scope: run.scope,
        run_id: run.run_id,
        seq: cursor_sequence(cursor, "seq")?,
    })
}

/// The Rust cursor keeps the reader, conversation and upper bound together.
#[pyclass(frozen, module = "stonetread.output", name = "MessageCursor")]
struct PyMessageCursor(stonetread::output::MessageCursor);

#[pymethods]
impl PyMessageCursor {
    #[staticmethod]
    fn after(#[pyo3(from_py_with = convert::numeric)] seq: u64) -> Self {
        Self(stonetread::output::MessageCursor::after(seq))
    }

    #[staticmethod]
    fn before(#[pyo3(from_py_with = convert::numeric)] seq: u64) -> Self {
        Self(stonetread::output::MessageCursor::before(seq))
    }
}

fn output_page_to_py(
    py: Python<'_>,
    page: stonetread::output::OutputPage,
) -> PyResult<Bound<'_, PyAny>> {
    let messages = PyList::empty(py);
    for message in page.messages {
        messages.append(
            Record::new(py)
                .set("seq", message.seq)?
                .set("id", message.id.as_str())?
                .set("text", message.text)?
                .set("parts", crate::files::parts_to_py(py, &message.parts)?)?
                .build("OutputMessage")?,
        )?;
    }
    let cursor = Record::new(py)
        .set("thread_id", page.cursor.thread_id.as_str())?
        .set("after_seq", page.cursor.after_seq)?
        .set("through_seq", page.cursor.through_seq)?
        .build("OutputCursor")?;
    Record::new(py)
        .set("messages", messages)?
        .set("cursor", cursor)?
        .build("OutputPage")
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

fn answer_batch(answers: &Bound<'_, PyAny>) -> PyResult<Vec<stonetread::Answer>> {
    if answers.is_instance_of::<PyAnswer>()
        || answers.is_instance_of::<PyString>()
        || answers.is_instance_of::<PyBytes>()
    {
        return Err(PyTypeError::new_err(
            "answers is a list: write [Answer.approve(..)]",
        ));
    }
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
    Ok(list)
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
    fn lookup_agent<'py>(&self, py: Python<'py>, key: String) -> PyResult<Bound<'py, PyAny>> {
        crate::definition::lookup_agent(py, self.rt(py)?, key)
    }

    fn validator(&self, py: Python<'_>) -> PyResult<crate::definition::PyValidator> {
        crate::definition::PyValidator::running(py, &self.rt(py)?)
    }

    /// Stops the engine at once, without waiting for its runs (a Runtime collected without
    /// `shutdown()`). Nothing awaits.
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
        if crate::rt::forked() {
            return;
        }
        self.close();
        self.release_callbacks();
    }

    #[pyo3(name = "_release_callbacks")]
    fn release_callbacks(&self) {
        if crate::rt::forked() {
            return;
        }
        let handed =
            std::mem::take(&mut *self.handed.lock().unwrap_or_else(PoisonError::into_inner));
        drop(handed);
    }

    /// Starts the shutdown on tokio and returns at once (the signal handler's).
    #[pyo3(name = "_begin_shutdown")]
    fn begin_shutdown(&self) -> PyResult<()> {
        // The task is spawned; the shared future that would wait for it is not needed here.
        drop(self.shutdown_task()?);
        Ok(())
    }

    fn shutdown<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.shutdown_task()?;
        errors::awaitable(
            py,
            async move {
                task.await;
                Ok(())
            },
            errors::none,
        )
    }

    fn worker_status<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.worker_status().await?) },
            |py, status| {
                Record::new(py)
                    .set("ready", status.ready)?
                    .set("held_runs", status.held_runs)?
                    .set("last_queue_wait_ms", status.last_queue_wait_ms)?
                    .set("takeovers", status.takeovers)?
                    .set("oldest_write_ms", status.oldest_write_ms)?
                    .set("write_retries", status.write_retries)?
                    .set("write_timeouts", status.write_timeouts)?
                    .set("undelivered_observers", status.undelivered_observers)?
                    .set("tail_read_retries", status.tail_read_retries)?
                    .build("WorkerStatus")
            },
        )
    }

    fn is_ready(&self) -> PyResult<bool> {
        crate::rt::check_process()?;
        Ok(self.facade.get().is_ok_and(|rt| rt.is_ready()))
    }

    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (thread, agent, request, by, after=None, *, stream="auto"))]
    fn respond<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        #[pyo3(from_py_with = convert::numeric)] after: Option<u64>,
        stream: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        enum Stream {
            Auto,
            Run,
            Thread,
        }
        let stream = match stream {
            "auto" => Stream::Auto,
            "run" if after.is_none() => Stream::Run,
            "run" => return Err(PyTypeError::new_err("a run stream has no thread cursor")),
            "thread" => Stream::Thread,
            _ => return Err(PyTypeError::new_err("stream must be auto, run or thread")),
        };
        let input = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                match stream {
                    Stream::Auto => {
                        agui::respond(&runtime, &thread, agent, &input, &by, after).await
                    }
                    Stream::Run => agui::respond_run(&runtime, &thread, agent, &input, &by).await,
                    Stream::Thread => {
                        agui::respond_thread(&runtime, &thread, agent, &input, &by, after).await
                    }
                }
                .map_err(Into::into)
            },
            |py, stream| Ok(Bound::new(py, ResponseSubscription::new(stream))?.into_any()),
        )
    }

    #[pyo3(signature = (thread, agent, request, by, after=None, *, skills, output_speed, starts_after))]
    #[allow(clippy::too_many_arguments)]
    fn respond_with<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        #[pyo3(from_py_with = convert::numeric)] after: Option<u64>,
        skills: &Bound<'py, PyAny>,
        output_speed: Option<&PyOutputSpeed>,
        starts_after: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let options = agui_options(skills, output_speed, starts_after)?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                Ok(
                    agui::respond_with(&runtime, &thread, agent, &input, &by, after, options)
                        .await?,
                )
            },
            |py, stream| Ok(Bound::new(py, ResponseSubscription::new(stream))?.into_any()),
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
            async move { Ok(agui::receive(&runtime, &thread, &input, &by).await?) },
            received_to_py,
        )
    }

    fn accept_agui<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(agui::accept(&runtime, &thread, agent, &input, &by).await?) },
            errors::none,
        )
    }

    #[pyo3(signature = (thread, agent, request, by, *, skills, output_speed, starts_after))]
    #[allow(clippy::too_many_arguments)]
    fn accept_agui_with<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        skills: &Bound<'py, PyAny>,
        output_speed: Option<&PyOutputSpeed>,
        starts_after: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let input = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let options = agui_options(skills, output_speed, starts_after)?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(agui::accept_with(&runtime, &thread, agent, &input, &by, options).await?) },
            |py, ids| Ok(PyList::new(py, ids.iter().map(stonetread::RunId::as_str))?.into_any()),
        )
    }

    fn accept_message<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        message: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if !message.is_instance(&convert::record_class(py, "ExternalMessage")?)? {
            return Err(PyTypeError::new_err("message must be an ExternalMessage"));
        }
        let input = stonetread::ExternalMessage::new(
            message.getattr("source")?.extract::<String>()?,
            message.getattr("request_key")?.extract::<String>()?,
            message.getattr("text")?.extract::<String>()?,
        );
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.accept_message(&thread, agent, &by, input).await?) },
            |py, accepted| {
                Record::new(py)
                    .set("message_seq", accepted.message_seq)?
                    .set("replayed", accepted.replayed)?
                    .set("run", handle_to_py(py, accepted.run)?)?
                    .build("AcceptedMessage")
            },
        )
    }

    #[pyo3(signature = (thread, cursor, by, scan_limit))]
    fn read_message_page<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        cursor: Option<&PyMessageCursor>,
        by: &Bound<'py, PyAny>,
        scan_limit: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let cursor = cursor.map_or_else(
            || stonetread::output::MessageCursor::after(0),
            |c| c.0.clone(),
        );
        let limit = count(scan_limit, "scan_limit")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                Ok(runtime
                    .read_message_page(&thread, &by, cursor, limit)
                    .await?)
            },
            |py, page| {
                Record::new(py)
                    .set("messages", stored_messages_to_py(py, page.messages)?)?
                    .set("next", page.next.map(PyMessageCursor))?
                    .build("MessagePage")
            },
        )
    }

    fn read_file<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        file: &crate::files::PyFileRef,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let file = file.0.clone();
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.read_file(&thread, &by, &file).await?) },
            |py, bytes| Ok(PyBytes::new(py, &bytes).into_any()),
        )
    }

    #[pyo3(signature = (thread, cursor, scan_limit))]
    fn read_output_page<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        cursor: Option<&Bound<'py, PyAny>>,
        scan_limit: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let cursor = cursor.map(|c| output_cursor(py, c)).transpose()?;
        let limit = count(scan_limit, "scan_limit")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                Ok(runtime
                    .read_output_page(&thread, cursor.as_ref(), limit)
                    .await?)
            },
            output_page_to_py,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)] // Named Python options.
    #[pyo3(signature = (thread, agent, instruction, by, request_id, reply_to, *, inherit_context, publish_result, refuse_questions, reuse_thread_grants, skills, task_timeout=None, subtree_limits=None, delegate_attachments=None, agent_instance=None, delegate_instances=None))]
    fn start_task<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        agent: String,
        instruction: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        request_id: Option<&str>,
        #[pyo3(from_py_with = convert::numeric)] reply_to: Option<u64>,
        inherit_context: bool,
        publish_result: bool,
        refuse_questions: bool,
        reuse_thread_grants: bool,
        skills: &Bound<'py, PyAny>,
        task_timeout: Option<&Bound<'py, PyAny>>,
        subtree_limits: Option<&Bound<'py, PyDict>>,
        delegate_attachments: Option<&Bound<'py, PyDict>>,
        agent_instance: Option<String>,
        delegate_instances: Option<BTreeMap<String, String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let mut task = if instruction.is_instance_of::<PyString>() {
            if delegate_attachments.is_some() {
                return Err(PyTypeError::new_err(
                    "delegate_attachments requires a Message",
                ));
            }
            let key = request_id.ok_or_else(|| {
                PyTypeError::new_err("start_task() requires request_id for a private instruction")
            })?;
            TaskRequest::new(&thread, agent, &by, key, &convert::text_arg(instruction)?)
        } else {
            if request_id.is_some() || reply_to.is_some() {
                return Err(PyTypeError::new_err(
                    "a Message supplies its own ID; omit request_id and reply_to",
                ));
            }
            TaskRequest::for_message(&thread, agent, &by, convert::message_from_py(instruction)?)
        };
        if let Some(seq) = reply_to {
            task = task.reply_to(seq);
        }
        if let Some(delegations) = delegate_attachments {
            for (agent, files) in delegations.copy()?.iter() {
                task = task.delegate_attachments(
                    convert::name(&agent, "a delegate agent key")?,
                    crate::files::files_from_py(&files)?,
                );
            }
        }
        let task = background::with_instances(task, agent_instance, delegate_instances);
        let task = background::with_limits(task, skills, task_timeout, subtree_limits)?
            .inherit_context(inherit_context)
            .publish_result(publish_result)
            .refuse_questions(refuse_questions)
            .reuse_thread_grants(reuse_thread_grants);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.start_task(task).await?) },
            crate::tasks::handle_to_py,
        )
    }

    #[allow(clippy::too_many_arguments)] // One filter set shared with the Rust SDK.
    #[pyo3(signature = (by, *, thread, agent_instance, task, run, kind, limit, after))]
    fn questions_for<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
        thread: Option<String>,
        agent_instance: Option<String>,
        task: Option<String>,
        run: Option<&Bound<'py, PyAny>>,
        kind: Option<&str>,
        #[pyo3(from_py_with = convert::numeric)] limit: Option<usize>,
        after: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        let run = run.map(convert::run_ref_from_py).transpose()?;
        let kind = kind
            .map(|name| {
                stonetread::QuestionKind::parse(name)
                    .ok_or_else(|| errors::invalid_argument(py, "unknown question kind"))
            })
            .transpose()?;
        errors::awaitable(
            py,
            async move {
                let thread = thread.map(ThreadId::from);
                let instance = agent_instance.map(stonetread::AgentInstanceId::from);
                let mut query = runtime.questions_for(&by);
                if let Some(id) = &thread {
                    query = query.thread(id);
                }
                if let Some(id) = &instance {
                    query = query.agent_instance(id);
                }
                if let Some(id) = &task {
                    query = query.task(id);
                }
                if let Some(id) = &run {
                    query = query.run(id);
                }
                if let Some(kind) = kind {
                    query = query.kind(kind);
                }
                if let Some(limit) = limit {
                    query = query.limit(limit);
                }
                if let Some(cursor) = &after {
                    query = query.after(cursor);
                }
                Ok(query.await?)
            },
            |py, page| {
                let items = convert::pending_questions_to_py(py, &page.items)?;
                let cursors = pyo3::types::PyTuple::new(
                    py,
                    (0..page.items.len()).map(|i| page.cursor_after(i)),
                )?;
                let contexts = PyList::empty(py);
                for (card, original) in items.iter().zip(&page.items) {
                    if let Some(context) = page.task_context(original) {
                        contexts
                            .append((card, crate::tasks::PyQuestionTaskContext(context.clone())))?;
                    }
                }
                Record::new(py)
                    .set("_contexts", contexts.to_tuple())?
                    .set("items", items.to_tuple())?
                    .set("_cursors", cursors)?
                    .set("next", page.next.as_deref())?
                    .build("QuestionPage")
            },
        )
    }

    fn wait_tasks<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        tasks: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let ids = convert::strings(tasks, "tasks")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.wait_tasks(&thread, ids, &by).await?) },
            crate::tasks::snapshots_to_py,
        )
    }

    fn task_for_request<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        request_id: String,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.task_for_request(&thread, &request_id, &by).await?) },
            |py, task| match task {
                Some(inner) => crate::tasks::handle_to_py(py, inner),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    fn open_task<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        task_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.open_task(&thread, &task_id).await?) },
            |py, (handle, snapshot)| {
                Ok((
                    crate::tasks::handle_to_py(py, handle)?,
                    crate::tasks::snapshot_to_py(py, snapshot)?,
                )
                    .into_pyobject(py)?
                    .into_any())
            },
        )
    }

    fn tasks_for_requests<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        request_ids: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let keys = convert::strings(request_ids, "request_ids")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                let ids = keys.iter().map(String::as_str).collect::<Vec<_>>();
                Ok(runtime.tasks_for_requests(&thread, &ids).await?)
            },
            crate::tasks::snapshots_to_py,
        )
    }

    fn task_handle<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        task_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.task_handle(&thread, &task_id).await?) },
            crate::tasks::handle_to_py,
        )
    }

    fn recheck_waiting_tasks<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                runtime.recheck_waiting_tasks();
                Ok(())
            },
            errors::none,
        )
    }

    fn tasks<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.tasks(&thread).await?) },
            crate::tasks::snapshots_to_py,
        )
    }

    #[pyo3(signature = (run, by, after))]
    fn subscribe_run_text<'py>(
        &self,
        py: Python<'py>,
        run: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        after: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Opening<'py, RunTextSubscription>> {
        RunTextSubscription::open(
            py,
            self.facade.clone(),
            convert::run_ref_from_py(run)?,
            author(by, "by")?,
            after.map(run_text_cursor).transpose()?,
        )
    }

    fn subscribe_task<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        task_id: String,
        by: &Bound<'py, PyAny>,
        #[pyo3(from_py_with = convert::numeric)] after: Option<u64>,
    ) -> PyResult<Opening<'py, ResponseSubscription>> {
        ResponseSubscription::task(
            py,
            self.facade.clone(),
            thread_id(thread),
            task_id,
            author(by, "by")?,
            after,
        )
    }

    fn watch_tasks<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        by: &Bound<'py, PyAny>,
        task_id: Option<String>,
    ) -> PyResult<Opening<'py, TaskSubscription>> {
        TaskSubscription::open(
            py,
            self.facade.clone(),
            thread_id(thread),
            author(by, "by")?,
            task_id,
        )
    }

    fn dispatch_agui<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        request: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        plans: &Bound<'py, PyDict>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let body = decode(py, request)?;
        let by = author(by, "by")?;
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        let mut routes = std::collections::BTreeMap::new();
        for (key, plan) in plans.iter() {
            routes.insert(key.extract::<String>()?, dispatch_plan(py, &plan)?);
        }
        errors::awaitable(
            py,
            async move {
                Ok(agui::dispatch(&runtime, &thread, &body, &by, |m, _| {
                    routes.remove(m.id.as_str())
                })
                .await?)
            },
            |py, handles| {
                let result = PyList::empty(py);
                for inner in handles {
                    result.append(dispatch_handle_to_py(py, inner)?)?;
                }
                Ok(result.into_any())
            },
        )
    }

    fn dispatch<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        message: &Bound<'py, PyAny>,
        plan: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let message = convert::message_from_py(message)?;
        let plan = dispatch_plan(py, plan)?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.dispatch(&thread, message, plan).await?) },
            dispatch_handle_to_py,
        )
    }

    fn dispatch_handle<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        message_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.dispatch_handle(&thread, message_id).await?) },
            dispatch_handle_to_py,
        )
    }

    #[pyo3(signature = (thread, agent, *, messages, agent_instance, delegate_instances, client_tools, requested_by, run_id, starts_after, wait_for, skills, output_speed))]
    #[allow(clippy::too_many_arguments)]
    fn run<'py>(
        &self,
        py: Python<'py>,
        thread: Option<&str>,
        agent: &str,
        messages: &Bound<'py, PyAny>,
        agent_instance: Option<String>,
        delegate_instances: Option<BTreeMap<String, String>>,
        client_tools: Option<&Bound<'py, PyAny>>,
        requested_by: Option<&Bound<'py, PyAny>>,
        run_id: Option<String>,
        starts_after: Option<String>,
        wait_for: &Bound<'py, PyAny>,
        skills: &Bound<'py, PyAny>,
        output_speed: Option<&PyOutputSpeed>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut request = match thread {
            Some(thread) => RunRequest::new(thread_id(thread), agent),
            None => RunRequest::threadless(agent),
        }
        .wait_for(convert::strings(wait_for, "wait_for")?)
        .messages(convert::messages_from_py(messages, "messages")?);
        if let Some(id) = agent_instance {
            request = request.agent_instance(id);
        }
        for (agent, id) in delegate_instances.into_iter().flatten() {
            request = request.delegate_instance(agent, id);
        }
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
        let list = answer_batch(answers)?;
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.answer(&thread, list, &by).await?) },
            handle_to_py,
        )
    }

    fn answer_once<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        answers: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
        request_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let list = answer_batch(answers)?;
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move {
                runtime.answer_once(&thread, &request_id, list, &by).await?;
                Ok(())
            },
            errors::none,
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

    fn run_progress<'py>(
        &self,
        py: Python<'py>,
        requests: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut pairs = Vec::new();
        for request in requests.try_iter()? {
            let (run, by) = request?.extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>)>()?;
            pairs.push((convert::run_ref_from_py(&run)?, author(&by, "by")?));
        }
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.run_progress(&pairs).await?) },
            |py, states| {
                let list = PyList::empty(py);
                for state in states {
                    list.append(state.map(|p| progress_to_py(py, p)).transpose()?)?;
                }
                Ok(list.into_any())
            },
        )
    }

    fn run_handle<'py>(
        &self,
        py: Python<'py>,
        run: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let run = convert::run_ref_from_py(run)?;
        handle_to_py(py, self.rt(py)?.run_handle(&run))
    }

    fn cancel_foreground<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.cancel_foreground(&thread).await?) },
            errors::none,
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

    fn subscribe<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        #[pyo3(from_py_with = convert::numeric)] after: Option<u64>,
        beginning: bool,
        until_idle: bool,
    ) -> PyResult<Opening<'py, ResponseSubscription>> {
        ResponseSubscription::open(
            py,
            self.facade.clone(),
            thread,
            subscribe_at(after, beginning, until_idle),
        )
    }

    fn watch<'py>(
        &self,
        py: Python<'py>,
        threads: &Bound<'_, PyAny>,
    ) -> PyResult<Opening<'py, WatchSubscription>> {
        WatchSubscription::open(
            py,
            self.facade.clone(),
            &convert::strings(threads, "threads")?,
        )
    }

    fn thread_exists<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.thread_exists(&thread).await?) },
            |py, exists: bool| Ok(exists.into_pyobject(py)?.to_owned().into_any()),
        )
    }

    fn run_snapshot<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        run_id: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let id = stonetread::RunId::from(run_id);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(agui::run_snapshot(&runtime, &thread, &id).await?) },
            |py, view| convert::serialized(py, &view),
        )
    }

    fn snapshot<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(agui::snapshot(&runtime, &thread).await?) },
            |py, snapshot| convert::serialized(py, &snapshot),
        )
    }

    fn subagent_runs<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.subagent_runs(&thread).await?) },
            |py, runs| {
                let list = PyList::empty(py);
                for run in runs {
                    list.append(
                        Record::new(py)
                            .set("agent", run.agent.as_str())?
                            .set("tool_call_id", run.tool_call_id.as_str())?
                            .set("parent", convert::run_ref_to_py(py, &run.parent)?)?
                            .set("run", convert::run_ref_to_py(py, &run.run)?)?
                            .set("status", run.status.map(convert::run_status))?
                            .build("SubagentRun")?,
                    )?;
                }
                Ok(list.into_any())
            },
        )
    }

    fn thread_usage<'py>(
        &self,
        py: Python<'py>,
        thread: &str,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let by = author(by, "by")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.thread_usage(&thread, &by).await?) },
            convert::thread_usage_to_py,
        )
    }

    fn thread_activity<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.thread_activity(&thread).await?) },
            |py, state| {
                Record::new(py)
                    .set("running", state.running)?
                    .set("startable", state.startable)?
                    .set("observers_untried", state.observers_untried)?
                    .set("subagents_pending", state.subagents_pending)?
                    .build("ThreadActivity")
            },
        )
    }

    fn public_messages<'py>(
        &self,
        py: Python<'py>,
        keys: Vec<(String, String)>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let pairs = keys
            .into_iter()
            .map(|(thread, message)| (thread.into(), message.into()))
            .collect::<Vec<_>>();
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.public_messages(&pairs).await?) },
            |py, messages| {
                let list = PyList::empty(py);
                for message in messages {
                    list.append(
                        message
                            .as_ref()
                            .map(|m| convert::stored_message_to_py(py, m))
                            .transpose()?,
                    )?;
                }
                Ok(list.into_any())
            },
        )
    }

    fn stored_messages<'py>(&self, py: Python<'py>, thread: &str) -> PyResult<Bound<'py, PyAny>> {
        let thread = thread_id(thread);
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.stored_messages(&thread).await?) },
            stored_messages_to_py,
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
        #[pyo3(from_py_with = convert::numeric)] limit: Option<u32>,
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

    #[pyo3(signature = (*, granted_by, agent, agent_instance, thread, include_revoked))]
    fn grants<'py>(
        &self,
        py: Python<'py>,
        granted_by: Option<&Bound<'py, PyAny>>,
        agent: Option<String>,
        agent_instance: Option<String>,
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
        if let Some(id) = agent_instance {
            query = query.agent_instance(id);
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

    #[pyo3(signature = (agent, key, *, granted_by, agent_instance, account, connection, target, requested_by, any_requester, thread, every_thread, expires_in))]
    #[allow(clippy::too_many_arguments)]
    fn grant<'py>(
        &self,
        py: Python<'py>,
        agent: String,
        key: String,
        granted_by: &Bound<'py, PyAny>,
        agent_instance: Option<String>,
        account: Option<String>,
        connection: Option<&crate::tool::PyToolConnection>,
        target: Option<&crate::tool::PyToolTarget>,
        requested_by: Option<&Bound<'py, PyAny>>,
        any_requester: bool,
        thread: Option<String>,
        every_thread: bool,
        expires_in: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut grant = NewGrant::new(agent, key).granted_by(author(granted_by, "granted_by")?);
        if let Some(id) = agent_instance {
            grant = grant.agent_instance(id);
        }
        if let Some(connection) = connection {
            if account.is_some() {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "connection cannot replace account",
                ));
            }
            grant = grant.with_connection(&connection.0);
        } else if let Some(account) = account {
            grant = grant.account(account);
        }
        if let Some(target) = target {
            grant = grant.target(&target.0);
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
        #[pyo3(from_py_with = convert::numeric)] grant_id: u64,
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

    #[pyo3(signature = (inactive_grants_before, completed_model_calls_before, max_rows))]
    fn prune_history<'py>(
        &self,
        py: Python<'py>,
        inactive_grants_before: Option<&Bound<'py, PyAny>>,
        completed_model_calls_before: Option<&Bound<'py, PyAny>>,
        max_rows: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let grants = inactive_grants_before
            .map(PyAnyMethods::extract)
            .transpose()?;
        let calls = completed_model_calls_before
            .map(PyAnyMethods::extract)
            .transpose()?;
        let max_rows = count(max_rows, "max_rows")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.prune_history(grants, calls, max_rows).await?) },
            |py, count| Ok(count.into_pyobject(py)?.into_any()),
        )
    }

    fn purge_standalone<'py>(
        &self,
        py: Python<'py>,
        root: &str,
        finished_before: &Bound<'py, PyAny>,
        max_rows: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let before = finished_before.extract()?;
        let root = stonetread::RunId::from(root);
        let max_rows = count(max_rows, "max_rows")?;
        let runtime = self.rt(py)?;
        errors::awaitable(
            py,
            async move { Ok(runtime.purge_standalone(&root, before, max_rows).await?) },
            |py, more| Ok(more.into_pyobject(py)?.to_owned().into_any()),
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

    fn __repr__(&self) -> PyResult<String> {
        crate::rt::check_process()?;
        Ok(match self.facade.get() {
            Ok(runtime) => format!("{runtime:?}"),
            Err(_) => "NativeRuntime(closed)".to_owned(),
        })
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add(
        "MAX_OUTPUT_PAGE_SCAN",
        stonetread::output::MAX_OUTPUT_PAGE_SCAN,
    )?;
    m.add_class::<PyDispatchHandle>()?;
    m.add_class::<PyMessageCursor>()?;
    m.add_class::<PyRunHandle>()?;
    m.add_class::<NativeRuntime>()?;
    m.add_function(wrap_pyfunction!(build_validator, m)?)?;
    m.add_function(wrap_pyfunction!(start, m)?)?;
    Ok(())
}
