//! Adapters for Python resolvers, context sources, observers, gates, answer policies,
//! skill loaders, and credential callbacks. Coroutines run on the runtime's home event loop.
//! Ordinary synchronous callbacks run in a worker thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyString, PyTuple};
use stonetread::mcp::{CredentialPurpose, CredentialRequest};
use stonetread::{
    Agent, AgentResolver, Answer, Author, ContextAddition, ContextError, ContextSource,
    FinishedRun, GateError, ObserverError, PendingQuestion, PermissionDecision, ResolveError,
    RunObserver, RunStart, Runtime, ToolCall, ToolContext, ToolError,
};

use crate::agent::PyAgent;
use crate::bridge::{self, Hook, type_name};
use crate::convert::{self, Record};
use crate::errors;
use crate::question::PyAnswer;
use crate::tool::{PyPermissionDecision, PyToolContext, log_wrong_result};

static AGENT_NOT_FOUND: pyo3::sync::PyOnceLock<Py<pyo3::types::PyType>> =
    pyo3::sync::PyOnceLock::new();

// ---- the resolver ----

/// `agent_resolver=`: `obj.resolve(start)` or `obj(start)`, returning an `Agent`.
pub(crate) struct ResolverAdapter {
    pub(crate) hook: Hook,
}

impl AgentResolver for ResolverAdapter {
    fn resolve<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<Agent, ResolveError>> {
        let start = start.clone();
        Box::pin(async move {
            let key = start.agent().clone();
            let callback = self
                .hook
                .callable()
                .ok_or_else(|| ResolveError::new("the Runtime has closed"))?;
            let called = bridge::call_python(
                &self.hook,
                move |py| PyTuple::new(py, [convert::run_start_to_py(py, &start)?]),
                move |py, result| match result {
                    Ok(value) => {
                        if let Ok(agent) = value.cast::<PyAgent>() {
                            Ok(agent.get().agent.clone())
                        } else {
                            let message = format!(
                                "the resolver returned {}, not an Agent",
                                type_name(&value)
                            );
                            log_wrong_result(py, &callback, &message);
                            Err(ResolveError::new(message))
                        }
                    }
                    Err(error) => {
                        let not_found = AGENT_NOT_FOUND
                            .import(py, "stonetread._errors", "AgentNotFoundError")
                            .is_ok_and(|class| error.is_instance(py, class));
                        if not_found {
                            Err(ResolveError::not_found(&key))
                        } else {
                            Err(ResolveError::new(errors::policy_error(py, &error)))
                        }
                    }
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(ResolveError::new(error.message())))
        })
    }
}

/// Check a proposed independent task before the SDK commits its reservation.
pub(crate) async fn task_lead_policy(
    hook: Hook,
    thread: stonetread::ThreadId,
    agent: stonetread::AgentKey,
    by: Author,
) -> Result<Option<stonetread::Collaboration>, ResolveError> {
    bridge::call_python(
        &hook,
        move |py| {
            PyTuple::new(
                py,
                [
                    PyString::new(py, thread.as_str()).into_any(),
                    PyString::new(py, agent.as_str()).into_any(),
                    convert::author_to_py(py, &by)?,
                ],
            )
        },
        |py, result| {
            let value = result.map_err(|e| ResolveError::new(errors::policy_error(py, &e)))?;
            if value.is_none() {
                return Ok(None);
            }
            value
                .cast::<crate::tasks::PyCollaboration>()
                .map(|policy| Some(policy.get().value.clone()))
                .map_err(|_| {
                    ResolveError::new("task_lead_policy must return Collaboration or None")
                })
        },
    )
    .await
    .map_err(|e| ResolveError::new(e.message()))?
}

// ---- context sources ----

/// A context source: `obj.before_run(start)` or `obj(start)`, returning a `ContextAddition` or
/// `None`.
pub(crate) struct ContextAdapter {
    pub(crate) hook: Hook,
}

impl ContextSource for ContextAdapter {
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>> {
        let start = start.clone();
        Box::pin(async move {
            let callback = self
                .hook
                .callable()
                .ok_or_else(|| ContextError::new("the Runtime has closed"))?;
            let called = bridge::call_python(
                &self.hook,
                move |py| PyTuple::new(py, [convert::run_start_to_py(py, &start)?]),
                move |py, result| match result {
                    Ok(value) if value.is_none() => Ok(ContextAddition::default()),
                    Ok(value) => {
                        let class = convert::record_class(py, "ContextAddition")
                            .map_err(|error| ContextError::new(errors::describe(py, &error)))?;
                        if !value.is_instance(&class).unwrap_or(false) {
                            let message = format!(
                                "a context source returns a ContextAddition or None, not {}",
                                type_name(&value)
                            );
                            log_wrong_result(py, &callback, &message);
                            return Err(ContextError::new(message));
                        }
                        convert::context_addition_from_py(&value).map_err(|error| {
                            let message = errors::describe(py, &error);
                            log_wrong_result(py, &callback, &message);
                            ContextError::new(message)
                        })
                    }
                    Err(error) => Err(ContextError::new(errors::policy_error(py, &error))),
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(ContextError::new(error.message())))
        })
    }
}

// ---- observers ----

/// An observer: `obj.run_finished(runtime, run)` or `obj(runtime, run)`. It is handed the
/// application's own `Runtime` object, held weakly.
pub(crate) struct ObserverAdapter {
    pub(crate) observe_stops: bool,
    pub(crate) hook: Hook,
    /// `weakref.ref` to the Python `Runtime`, set at `start()`.
    pub(crate) runtime: Arc<Py<PyAny>>,
}

impl RunObserver for ObserverAdapter {
    fn observe_stops(&self) -> bool {
        self.observe_stops
    }

    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        let run = run.clone();
        self.call(&self.hook, move |py| convert::finished_run_to_py(py, &run))
    }
}

pub(crate) struct TaskAdapter {
    pub(crate) finished: ObserverAdapter,
    pub(crate) waiting: Option<Hook>,
}

impl stonetread::TaskObserver for TaskAdapter {
    fn task_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        event: &'a stonetread::FinishedTask,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        let event = event.clone();
        self.finished.call(&self.finished.hook, move |py| {
            let origin = event
                .origin
                .as_ref()
                .map(|o| crate::tasks::background::origin_to_py(py, o))
                .transpose()?;
            let descendants = event
                .descendants
                .into_iter()
                .map(|member| {
                    Record::new(py)
                        .set("id", member.id)?
                        .set("agent", member.agent)?
                        .set("agent_instance", member.agent_instance.map(String::from))?
                        .set("status", convert::serialized(py, &member.status)?)?
                        .build("TaskMember")
                })
                .collect::<PyResult<Vec<_>>>()?;
            Record::new(py)
                .set("origin", origin)?
                .set(
                    "context_agents",
                    crate::tasks::agent_keys(py, &event.context_agents)?,
                )?
                .set("descendants", PyTuple::new(py, descendants)?)?
                .set("thread", event.thread.as_str())?
                .set("task", crate::tasks::snapshot_to_py(py, event.task)?)?
                .build("FinishedTask")
        })
    }

    fn task_waiting_input<'a>(
        &'a self,
        _runtime: &'a Runtime,
        event: &'a stonetread::WaitingTask,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        let Some(hook) = &self.waiting else {
            return Box::pin(async { Ok(()) });
        };
        let event = event.clone();
        self.finished.call(hook, move |py| {
            Record::new(py)
                .set("thread", event.thread.as_str())?
                .set("task", crate::tasks::snapshot_to_py(py, event.task)?)?
                .set("run_id", event.run_id.as_str())?
                .build("WaitingTask")
        })
    }
}

impl ObserverAdapter {
    fn call<'a>(
        &'a self,
        hook: &'a Hook,
        event: impl for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyAny>> + Send + 'static,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        let weak = self.runtime.clone();
        Box::pin(async move {
            let dropped = Arc::new(AtomicBool::new(false));
            let seen_dropped = dropped.clone();
            let called = bridge::call_python(
                hook,
                move |py| {
                    let runtime = weak.bind(py).call0()?;
                    if runtime.is_none() {
                        dropped.store(true, Ordering::SeqCst);
                        return Err(PyRuntimeError::new_err("the Runtime was dropped"));
                    }
                    PyTuple::new(py, [runtime, event(py)?])
                },
                move |py, result| match result {
                    Ok(_) => Ok(()),
                    // As the facade's `Weak`: the engine's outbox keeps the row.
                    Err(_) if seen_dropped.load(Ordering::SeqCst) => {
                        Err(ObserverError::new("the Runtime was dropped"))
                    }
                    Err(error) => Err(ObserverError::new(errors::policy_error(py, &error))),
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(ObserverError::new(error.message())))
        })
    }
}

// ---- the application gate and may_answer ----

/// `gate=`: `(call: ToolCall, ctx: ToolContext) -> PermissionDecision`, sync or async.
pub(crate) fn app_gate(
    hook: Hook,
) -> impl Fn(
    ToolCall,
    ToolContext,
) -> BoxFuture<'static, std::result::Result<PermissionDecision, GateError>>
+ Send
+ Sync
+ 'static {
    move |call, cx| {
        let hook = hook.clone();
        Box::pin(async move {
            let callback = hook
                .callable()
                .ok_or_else(|| GateError::new("the Runtime has closed"))?;
            let called = bridge::call_python(
                &hook,
                move |py| {
                    let call = convert::tool_call_to_py(py, &call)?;
                    let ctx = Bound::new(py, PyToolContext { cx })?;
                    PyTuple::new(py, [call, ctx.into_any()])
                },
                move |py, result| match result {
                    Ok(value) => {
                        if let Ok(gate) = value.cast::<PyPermissionDecision>() {
                            Ok(gate.get().value.clone())
                        } else {
                            let message = format!(
                                "the gate returned {}, not a PermissionDecision",
                                type_name(&value)
                            );
                            log_wrong_result(py, &callback, &message);
                            Err(GateError::new(message))
                        }
                    }
                    Err(error) => Err(GateError::new(errors::policy_error(py, &error))),
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(GateError::new(error.message())))
        })
    }
}

/// Invoke either `may_view_question(question, by)` or `may_answer(question, answer, by)`.
/// Both hooks must return a bool and may use the Runtime's asyncio loop.
pub(crate) fn question_policy(
    hook: Hook,
    question: PendingQuestion,
    answer: Option<Answer>,
    by: Author,
) -> BoxFuture<'static, std::result::Result<bool, GateError>> {
    Box::pin(async move {
        let callback = hook
            .callable()
            .ok_or_else(|| GateError::new("the Runtime has closed"))?;
        let name = if answer.is_some() {
            "may_answer"
        } else {
            "may_view_question"
        };
        let called = bridge::call_python(
            &hook,
            move |py| {
                let question = convert::pending_question_to_py(py, &question)?;
                let by = convert::author_to_py(py, &by)?;
                match answer {
                    Some(value) => {
                        let answer = Bound::new(py, PyAnswer { value })?;
                        PyTuple::new(py, [question, answer.into_any(), by])
                    }
                    None => PyTuple::new(py, [question, by]),
                }
            },
            move |py, result| match result {
                Ok(value) => {
                    if let Ok(allowed) = value.cast::<PyBool>() {
                        Ok(allowed.is_true())
                    } else {
                        let message =
                            format!("{name} returns True or False, not {}", type_name(&value));
                        log_wrong_result(py, &callback, &message);
                        Err(GateError::new(message))
                    }
                }
                Err(error) => Err(GateError::new(errors::policy_error(py, &error))),
            },
        )
        .await;
        called.unwrap_or_else(|error| Err(GateError::new(error.message())))
    })
}

// ---- skill loaders ----

/// A lazy skill's `load=`: called with nothing, returns the body as a `str`.
pub(crate) fn skill_loader(
    hook: Hook,
) -> impl Fn() -> BoxFuture<'static, std::result::Result<String, String>> + Send + Sync + 'static {
    move || {
        let hook = hook.clone();
        Box::pin(async move {
            let callback = hook
                .callable()
                .ok_or_else(|| "the Runtime has closed".to_owned())?;
            let called = bridge::call_python(
                &hook,
                |py| Ok(PyTuple::empty(py)),
                move |py, result| match result {
                    Ok(value) => convert::string(&value, "skill body").map_err(|_| {
                        let message = format!(
                            "a skill's load function returns a str, not {}",
                            type_name(&value)
                        );
                        log_wrong_result(py, &callback, &message);
                        message
                    }),
                    Err(error) => Err(errors::policy_error(py, &error)),
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(error.message()))
        })
    }
}

// ---- toolset credentials ----

/// `CredentialRequest`.
fn credential_request_to_py<'py>(
    py: Python<'py>,
    request: &CredentialRequest,
) -> PyResult<Bound<'py, PyAny>> {
    let (purpose, tool) = match request.purpose() {
        CredentialPurpose::ListTools => ("list_tools", None),
        CredentialPurpose::Call { tool } => ("call", Some(tool.as_str())),
    };
    Record::new(py)
        .set("agent", request.agent().as_str())?
        .set(
            "requested_by",
            convert::opt_author_to_py(py, request.requested_by())?,
        )?
        .set("purpose", purpose)?
        .set("tool", tool)?
        .set("refused", request.refused())?
        .build("CredentialRequest")
}

/// A toolset's `credentials=`: `(request: CredentialRequest) -> str | None`, the bearer token.
pub(crate) fn credentials(
    hook: Hook,
) -> impl Fn(CredentialRequest) -> BoxFuture<'static, std::result::Result<Option<String>, ToolError>>
+ Send
+ Sync
+ 'static {
    move |request| {
        let hook = hook.clone();
        Box::pin(async move {
            let callback = hook
                .callable()
                .ok_or_else(|| ToolError::new("the Runtime has closed"))?;
            let called = bridge::call_python(
                &hook,
                move |py| PyTuple::new(py, [credential_request_to_py(py, &request)?]),
                move |py, result| match result {
                    Ok(value) if value.is_none() => Ok(None),
                    Ok(value) => value.extract::<String>().map(Some).map_err(|_| {
                        let message = format!(
                            "a credentials function returns a str or None, not {}",
                            type_name(&value)
                        );
                        log_wrong_result(py, &callback, &message);
                        ToolError::new(message)
                    }),
                    Err(error) => Err(ToolError::new(errors::policy_error(py, &error))),
                },
            )
            .await;
            called.unwrap_or_else(|error| Err(ToolError::new(error.message())))
        })
    }
}
