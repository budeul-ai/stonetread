//! Native Python tool definitions, execution contexts, output events, and gates.

use std::fmt::Write;
use std::sync::Arc;

use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyString, PyTuple};
use serde_json::Value;
use stonetread::tools::ask_user;
use stonetread::{
    IntoTool, PermissionDecision, Question, Tool, ToolContext, ToolError, ToolEvent, ToolOutput,
    ToolResult,
};

use crate::bridge::{self, CALLER_LOOP, HomeLoop, Hook, type_name};
use crate::convert::{self, Record};
use crate::errors::{self, Failure};
use crate::files::{PyFileRef, PyToolOutput};

/// Stable non-secret identifier of the selected connection and its actual owner.
#[derive(PartialEq, Eq)]
#[pyclass(frozen, module = "stonetread", eq, name = "ToolConnection")]
pub(crate) struct PyToolConnection(pub(crate) stonetread::ToolConnection);

#[pymethods]
impl PyToolConnection {
    #[new]
    #[pyo3(signature=(id,owner=None))]
    fn new(py: Python<'_>, id: String, owner: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let owner = convert::opt_author(owner, "owner")?;
        stonetread::ToolConnection::new(id, owner)
            .map(Self)
            .map_err(|e| errors::to_py(py, &e))
    }

    #[getter]
    fn id(&self) -> &str {
        self.0.id()
    }

    #[getter]
    fn owner<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.0.owner())
    }
}

/// Stable destination selected when configuring the tool, independent of its connection.
#[derive(PartialEq, Eq)]
#[pyclass(frozen, module = "stonetread", eq, name = "ToolTarget")]
pub(crate) struct PyToolTarget(pub(crate) stonetread::ToolTarget);

#[pymethods]
impl PyToolTarget {
    #[new]
    fn new(py: Python<'_>, service: &str, target: &str) -> PyResult<Self> {
        stonetread::ToolTarget::new(service, target)
            .map(Self)
            .map_err(|e| errors::to_py(py, &e))
    }
    /// Non-secret key used in approvals and grants.
    #[getter]
    fn key(&self) -> &str {
        self.0.as_str()
    }
}

pub(crate) fn declared_effect(py: Python<'_>, value: &str) -> PyResult<stonetread::ToolEffect> {
    stonetread::ToolEffect::parse(value)
        .ok_or_else(|| errors::invalid_argument(py, "invalid tool effect"))
}

static LOG_FAILURE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static LOG_WRONG: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// Logs an exception a hook raised outside `_invoke.invoke` (the synchronous gates), as
/// `invoke` logs the others.
pub(crate) fn log_failure(py: Python<'_>, hook: &Py<PyAny>, error: &PyErr) {
    if let Ok(log) = LOG_FAILURE.import(py, "stonetread._invoke", "log_failure") {
        let _ = log.call1((hook.bind(py), error.value(py)));
    }
}

/// Logs a hook that returned something it may not return.
pub(crate) fn log_wrong_result(py: Python<'_>, hook: &Py<PyAny>, message: &str) {
    if let Ok(log) = LOG_WRONG.import(py, "stonetread._invoke", "log_wrong_result") {
        let _ = log.call1((hook.bind(py), message));
    }
}

/// Declarative approval options, evaluated by the same Rust policy as a local tool.
#[pyclass(frozen, module = "stonetread", name = "Approval", eq)]
#[derive(PartialEq)]
pub(crate) struct PyApproval {
    pub(crate) value: stonetread::Approval,
}

#[pymethods]
impl PyApproval {
    #[new]
    #[pyo3(signature = (*, message=None, remember=None, upto=None, any_requester=false, remember_expires_in=None, expires_in=None))]
    fn new(
        py: Python<'_>,
        message: Option<String>,
        remember: Option<&Bound<'_, PyAny>>,
        upto: Option<&str>,
        any_requester: bool,
        remember_expires_in: Option<&Bound<'_, PyAny>>,
        expires_in: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut value = stonetread::Approval::new();
        if let Some(message) = message {
            value = value.message(message);
        }
        if let Some(key) = remember {
            value = if key.is_instance_of::<PyString>() {
                value.remember(convert::text_arg(key)?)
            } else if key.extract::<bool>().is_ok_and(|flag| flag) {
                value.remember_by_name()
            } else {
                return Err(PyTypeError::new_err("remember must be a key or True"));
            };
        }
        if let Some(scope) = upto {
            value = value.upto(convert::choice(
                py,
                "upto",
                scope,
                crate::question::REMEMBER,
            )?);
        }
        if any_requester {
            value = value.any_requester();
        }
        if let Some(duration) = convert::opt_duration(remember_expires_in, "remember_expires_in")? {
            value = value.remember_expires_in(duration);
        }
        if let Some(duration) = convert::opt_duration(expires_in, "expires_in")? {
            value = value.expires_in(duration);
        }
        value
            .validate()
            .map_err(|error| errors::to_py(py, &error))?;
        Ok(Self { value })
    }
}

#[derive(FromPyObject)]
enum ApprovalArg<'py> {
    Flag(bool),
    Policy(PyRef<'py, PyApproval>),
}

// ---- PermissionDecision ----

/// What a gate decides about one tool call: `PermissionDecision.open()`, `PermissionDecision.approval(..)`,
/// `PermissionDecision.input(..)` or `PermissionDecision.deny(..)`.
#[pyclass(frozen, module = "stonetread", name = "PermissionDecision", eq)]
#[derive(PartialEq)]
pub(crate) struct PyPermissionDecision {
    pub(crate) value: PermissionDecision,
}

#[pymethods]
impl PyPermissionDecision {
    /// The call runs.
    #[staticmethod]
    fn open() -> Self {
        Self {
            value: PermissionDecision::Open,
        }
    }

    /// A person approves first. `remember` offers to remember the approval under that key;
    /// `any_requester` lets it count for any requester; `remember_expires_in` ends the
    /// remembered approval; `expires_in` ends the question (seconds or a `timedelta`).
    #[staticmethod]
    #[pyo3(signature = (message, *, remember=None, upto=None, any_requester=false, remember_expires_in=None, expires_in=None))]
    fn approval(
        py: Python<'_>,
        #[pyo3(from_py_with = convert::text_arg)] message: String,
        remember: Option<String>,
        upto: Option<&str>,
        any_requester: bool,
        remember_expires_in: Option<&Bound<'_, PyAny>>,
        expires_in: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut value = PermissionDecision::approval(message);
        if let Some(key) = remember {
            value = value.remember(key);
        }
        if let Some(scope) = upto {
            value = value.upto(convert::choice(
                py,
                "upto",
                scope,
                crate::question::REMEMBER,
            )?);
        }
        if any_requester {
            value = value.any_requester();
        }
        if let Some(d) = convert::opt_duration(remember_expires_in, "remember_expires_in")? {
            value = value.remember_expires_in(d);
        }
        if let Some(d) = convert::opt_duration(expires_in, "expires_in")? {
            value = value.expires_in(d);
        }
        Ok(Self { value })
    }

    /// A person gives an input first, shaped by `schema` (a JSON Schema); the tool reads it as
    /// `ctx.input`.
    #[staticmethod]
    #[pyo3(signature = (message, schema, *, expires_in=None))]
    fn input(
        #[pyo3(from_py_with = convert::text_arg)] message: String,
        schema: &Bound<'_, PyAny>,
        expires_in: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut value = PermissionDecision::input(message, convert::to_json(schema, "schema")?);
        if let Some(d) = convert::opt_duration(expires_in, "expires_in")? {
            value = value.expires_in(d);
        }
        Ok(Self { value })
    }

    /// The call is refused without asking; the model reads the reason.
    #[staticmethod]
    fn deny(#[pyo3(from_py_with = convert::text_arg)] reason: String) -> Self {
        Self {
            value: PermissionDecision::deny(reason),
        }
    }

    /// `"open"`, `"approval"`, `"input"` or `"deny"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match &self.value {
            PermissionDecision::Open => "open",
            PermissionDecision::Approval(_) => "approval",
            PermissionDecision::Input(_) => "input",
            PermissionDecision::Deny(_) => "deny",
        }
    }

    /// The question, or the reason of a refusal; `None` for open.
    #[getter]
    fn message(&self) -> Option<&str> {
        match &self.value {
            PermissionDecision::Open => None,
            PermissionDecision::Approval(ask) | PermissionDecision::Input(ask) => {
                Some(&ask.message)
            }
            PermissionDecision::Deny(reason) => Some(reason),
        }
    }

    fn __repr__(&self) -> String {
        match &self.value {
            PermissionDecision::Open => "PermissionDecision.open()".to_owned(),
            PermissionDecision::Approval(ask) => {
                let mut text = format!("PermissionDecision.approval({:?}", ask.message);
                if let Some(offer) = ask.offer() {
                    let _ = write!(text, ", remember={:?}", offer.key);
                    if offer.upto == stonetread::Remember::Always {
                        text.push_str(", upto=\"always\"");
                    }
                }
                text.push(')');
                text
            }
            PermissionDecision::Input(ask) => {
                format!("PermissionDecision.input({:?}, ..)", ask.message)
            }
            PermissionDecision::Deny(reason) => format!("PermissionDecision.deny({reason:?})"),
        }
    }
}

/// What a synchronous gate returned, as core's `PermissionDecision`: anything else refuses the call with the
/// engine's sentence, and is logged.
fn gate_from(
    py: Python<'_>,
    hook: &Py<PyAny>,
    result: PyResult<Bound<'_, PyAny>>,
) -> PermissionDecision {
    let denied = || PermissionDecision::deny(stonetread::sentences::PERMISSION_NOT_CHECKED);
    match result {
        Ok(value) => {
            if let Ok(gate) = value.cast::<PyPermissionDecision>() {
                return gate.get().value.clone();
            }
            let awaitable = value.hasattr("__await__").unwrap_or(false);
            let message = if awaitable {
                "a tool's gate is a plain def: it returned an awaitable".to_owned()
            } else {
                format!(
                    "a gate returns a PermissionDecision, not {}",
                    type_name(&value)
                )
            };
            log_wrong_result(py, hook, &message);
            denied()
        }
        Err(error) => {
            log_failure(py, hook, &error);
            denied()
        }
    }
}

/// Refuses a coroutine function where a synchronous gate goes.
pub(crate) fn sync_gate(gate: &Bound<'_, PyAny>, what: &str) -> PyResult<Py<PyAny>> {
    if !gate.is_callable() {
        return Err(PyTypeError::new_err(format!(
            "{what} is a function (args, ctx) -> PermissionDecision, not {}",
            type_name(gate)
        )));
    }
    if Hook::new(gate)?.is_async() {
        return Err(PyTypeError::new_err(format!(
            "{what} is a plain def: it decides at once from its arguments and may not await (no I/O, no locks)"
        )));
    }
    Ok(gate.clone().unbind())
}

/// The adapter for a tool's synchronous gate: called at once on the calling thread.
fn tool_gate(
    gate: Arc<Py<PyAny>>,
) -> impl Fn(&Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static {
    move |arguments, cx| {
        let cx = cx.clone();
        bridge::call_python_now(
            &gate,
            |py| {
                let arguments = convert::to_py(py, arguments)?;
                let ctx = Bound::new(py, PyToolContext { cx })?;
                PyTuple::new(py, [arguments, ctx.into_any()])
            },
            |py, result| gate_from(py, &gate, result),
        )
        .unwrap_or_else(exiting)
    }
}

/// The gate of a call made while the program exits: denied, the gate is not called.
fn exiting() -> PermissionDecision {
    PermissionDecision::deny(stonetread::sentences::PERMISSION_NOT_CHECKED)
}

/// The adapter for a toolset's synchronous gate (`McpToolset`, `ScriptedToolset`).
pub(crate) fn toolset_gate(
    gate: Arc<Py<PyAny>>,
) -> impl Fn(&stonetread::ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static
{
    move |tool, arguments, cx| {
        let cx = cx.clone();
        bridge::call_python_now(
            &gate,
            |py| {
                let tool = crate::toolset::toolset_tool_to_py(py, tool)?;
                let ctx = Bound::new(py, PyToolContext { cx })?;
                PyTuple::new(py, [tool, convert::to_py(py, arguments)?, ctx.into_any()])
            },
            |py, result| gate_from(py, &gate, result),
        )
        .unwrap_or_else(exiting)
    }
}

// ---- ToolEvent ----

/// Progress a tool sends while it works: `ToolEvent.state(..)`, `.activity(..)`,
/// `.activity_patch(..)` or `.custom(..)`; given to `ctx.emit(..)`.
#[pyclass(frozen, module = "stonetread", name = "ToolEvent", eq)]
#[derive(PartialEq)]
pub(crate) struct PyToolEvent {
    value: ToolEvent,
}

#[pymethods]
impl PyToolEvent {
    /// The thread's shared state, whole.
    #[staticmethod]
    fn state(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self {
            value: ToolEvent::State(convert::to_json(value, "value")?),
        })
    }

    /// An activity message appears or is replaced.
    #[staticmethod]
    fn activity(message_id: String, kind: String, content: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self {
            value: ToolEvent::Activity {
                message: message_id.into(),
                kind,
                content: convert::to_json_object(content, "content")?,
            },
        })
    }

    /// An activity message changes by a JSON Patch (RFC 6902) on its content.
    #[staticmethod]
    fn activity_patch(
        message_id: String,
        kind: String,
        patch: &Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let Value::Array(patch) = convert::to_json(patch, "patch")? else {
            return Err(PyTypeError::new_err(
                "patch is a list of JSON Patch operations",
            ));
        };
        Ok(Self {
            value: ToolEvent::ActivityPatch {
                message: message_id.into(),
                kind,
                patch,
            },
        })
    }

    /// The application's own event.
    #[staticmethod]
    fn custom(name: String, value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self {
            value: ToolEvent::Custom {
                name,
                value: convert::to_json(value, "value")?,
            },
        })
    }

    /// `"state"`, `"activity"`, `"activity_patch"` or `"custom"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match &self.value {
            ToolEvent::State(_) => "state",
            ToolEvent::Activity { .. } => "activity",
            ToolEvent::ActivityPatch { .. } => "activity_patch",
            ToolEvent::Custom { .. } => "custom",
        }
    }

    fn __repr__(&self) -> String {
        format!("ToolEvent.{}(..)", self.kind())
    }
}

// ---- ToolContext ----

/// The application's state given as `Runtime(data=..)`: a read-only mapping.
#[derive(Clone)]
pub(crate) struct PyData(pub(crate) Arc<Py<PyAny>>);

static EMPTY_DATA: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// What a tool and a gate read about the call.
#[pyclass(frozen, module = "stonetread", name = "ToolContext")]
pub(crate) struct PyToolContext {
    pub(crate) cx: ToolContext,
}

fn require_loop(py: Python<'_>, method: &str) -> PyResult<()> {
    crate::rt::running_loop(py).map(|_| ()).map_err(|_| {
        PyRuntimeError::new_err(format!(
            "ctx.{method} is awaitable: call it from an async def tool"
        ))
    })
}

#[pymethods]
impl PyToolContext {
    #[getter]
    fn files_enabled(&self) -> bool {
        self.cx.files_enabled()
    }

    /// Save a private result through the application's store before returning its reference.
    fn save_artifact<'py>(
        &self,
        py: Python<'py>,
        name: String,
        mime_type: String,
        data: &Bound<'py, PyBytes>,
    ) -> PyResult<Bound<'py, PyAny>> {
        require_loop(py, "save_artifact")?;
        if data.as_bytes().len() > stonetread::MAX_FILE_BYTES {
            return Err(errors::invalid_argument(
                py,
                "the file exceeds the byte limit",
            ));
        }
        let cx = self.cx.clone();
        let bytes = data.as_bytes().to_vec();
        errors::coroutine(
            py,
            async move {
                cx.save_artifact(&name, &mime_type, bytes)
                    .await
                    .map_err(Failure::Tool)
            },
            |py, file| Ok(Bound::new(py, PyFileRef(file))?.into_any()),
        )
    }

    fn activities<'py>(&self, py: Python<'py>, kind: String) -> PyResult<Bound<'py, PyAny>> {
        let cx = self.cx.clone();
        errors::coroutine(
            py,
            async move { cx.activities(&kind).await.map_err(Failure::Tool) },
            |py, rows| {
                let out = pyo3::types::PyList::empty(py);
                for (id, content) in rows {
                    out.append((id.as_str(), convert::serialized(py, &content)?))?;
                }
                Ok(out.into_any())
            },
        )
    }

    /// Hold the decorator's bound kwargs for this exact authorization and execution.
    #[pyo3(name = "_prepare_arguments")]
    fn prepare_arguments(&self, kwargs: Py<PyAny>, fingerprint: String) -> PyResult<()> {
        if self.cx.preparation().set(kwargs, fingerprint) {
            Ok(())
        } else {
            Err(PyRuntimeError::new_err(
                "the call already has prepared arguments",
            ))
        }
    }

    #[pyo3(name = "_prepared_arguments")]
    fn prepared_arguments(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.cx
            .preparation()
            .get::<Py<PyAny>>()
            .map(|kwargs| kwargs.clone_ref(py))
    }

    #[getter]
    fn connection(&self) -> Option<PyToolConnection> {
        self.cx.connection().cloned().map(PyToolConnection)
    }
    #[getter]
    fn target(&self) -> Option<PyToolTarget> {
        self.cx.target().cloned().map(PyToolTarget)
    }

    /// The conversation id, or None for an independent run.
    #[getter]
    fn thread_id(&self) -> Option<&str> {
        convert::conversation_id(self.cx.scope())
    }

    /// Original thread and delegation path, even for a private task run.
    #[getter]
    fn origin<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::origin_to_py(py, self.cx.origin())
    }

    /// The run and call that delegated this work, when the tool is running in a subagent.
    #[getter]
    fn subagent_parent<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::subagent_parent_to_py(py, self.cx.subagent_parent())
    }

    /// Stable task and agent instance identifiers when this tool belongs to a team.
    #[getter]
    fn team<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::team_to_py(py, self.cx.team())
    }

    /// The original public question verified for this root task.
    #[getter]
    fn task_source<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        crate::tasks::background::source_to_py(py, self.cx.task_source())
    }

    /// The run that makes the call.
    #[getter]
    fn run_id(&self) -> &str {
        self.cx.run_id().as_str()
    }

    /// The agent that made the call.
    #[getter]
    fn agent(&self) -> &str {
        self.cx.agent().as_str()
    }

    /// The call.
    #[getter]
    fn tool_call_id(&self) -> &str {
        self.cx.tool_call_id().as_str()
    }

    /// Who asked for the run; a tool that acts for someone checks its permission against this.
    #[getter]
    fn requested_by<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.cx.requested_by())
    }

    /// Who approved the call, or gave the remembered approval; `None` when a gate opened it.
    #[getter]
    fn approved_by<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.cx.approved_by())
    }

    /// The application's state (`Runtime(data=..)`), read-only. A missing key raises
    /// `KeyError`.
    #[getter]
    fn data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        if let Some(data) = self.cx.try_data::<PyData>() {
            return Ok(data.0.bind(py).clone());
        }
        let empty = EMPTY_DATA.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            let proxy = py.import("types")?.getattr("MappingProxyType")?;
            Ok(proxy.call1((pyo3::types::PyDict::new(py),))?.unbind())
        })?;
        Ok(empty.bind(py).clone())
    }

    /// The person's answer when the tool's gate asked with `PermissionDecision.input`, else `None`.
    #[getter]
    fn input<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        match self.cx.input() {
            Some(value) => convert::to_py(py, value),
            None => Ok(py.None().into_bound(py)),
        }
    }

    /// Whether the run is being stopped: how a plain `def` tool notices a stop.
    #[getter]
    fn is_cancelled(&self) -> PyResult<bool> {
        crate::rt::check_process()?;
        Ok(self.cx.is_cancelled())
    }

    /// Resolves when the run is being stopped. For `async def` tools.
    fn cancelled<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        require_loop(py, "cancelled")?;
        let cx = self.cx.clone();
        errors::coroutine(
            py,
            async move {
                cx.cancelled().await;
                Ok(())
            },
            errors::none,
        )
    }

    /// Leaves a question and returns at once; the run goes on, and the answer arrives later as a
    /// message. For `async def` tools.
    #[pyo3(signature = (message, *, choices=None, response_schema=None, expires_in=None))]
    fn post_question<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = convert::text_arg)] message: String,
        choices: Option<&Bound<'py, PyAny>>,
        response_schema: Option<&Bound<'py, PyAny>>,
        expires_in: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        require_loop(py, "post_question")?;
        let mut question = Question::new(message);
        if let Some(choices) = choices.filter(|c| !c.is_none()) {
            question = question.choices(convert::strings(choices, "choices")?);
        }
        if let Some(schema) = response_schema.filter(|s| !s.is_none()) {
            question = question.response_schema(convert::to_json(schema, "response_schema")?);
        }
        if let Some(d) = convert::opt_duration(expires_in, "expires_in")? {
            question = question.expires_in(d);
        }
        let cx = self.cx.clone();
        errors::coroutine(
            py,
            async move { cx.post_question(question).await.map_err(Failure::Tool) },
            |py, posted| {
                Record::new(py)
                    .set("id", posted.id.as_str())?
                    .build("PostedQuestion")
            },
        )
    }

    /// Sends progress to the screens watching the thread. Synchronous, so a `def` tool may call
    /// it.
    fn emit(&self, event: &PyToolEvent) -> PyResult<()> {
        crate::rt::check_process()?;
        self.cx.emit(event.value.clone());
        Ok(())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "ToolContext(thread_id={}, run_id={:?}, agent={:?}, tool_call_id={:?})",
            self.thread_id().into_pyobject(py)?.repr()?,
            self.cx.run_id().as_str(),
            self.cx.agent().as_str(),
            self.cx.tool_call_id().as_str()
        ))
    }
}

// ---- Tool ----

/// Preserve explicit file selections. A plain string is passed through and
/// other ordinary return values are encoded as compact JSON.
fn tool_output(value: &Bound<'_, PyAny>) -> ToolOutput {
    if let Ok(output) = value.cast::<PyToolOutput>() {
        return output.get().0.clone();
    }
    let encoded = match value.cast::<PyString>() {
        Ok(text) => convert::text(text),
        Err(_) => convert::tool_result_json(value).map(|json| json.to_string()),
    };
    ToolOutput::new(encoded.unwrap_or_else(|error| {
        let reason = error.value(value.py()).to_string();
        stonetread::sentences::result_unreadable(&reason)
    }))
}

/// What a tool's Python call ended with, as core's tool result.
fn tool_take(
    py: Python<'_>,
    result: PyResult<Bound<'_, PyAny>>,
    cx: &ToolContext,
) -> ToolResult<ToolOutput> {
    match result {
        Ok(value) => Ok(tool_output(&value)),
        Err(error) => {
            if errors::is_tool_unknown(py, &error) {
                return Err(ToolError::unknown(
                    error.value(py).str().map_or_default(|s| s.to_string()),
                ));
            }
            if errors::is_tool_stopped(py, &error) {
                return Err(ToolError::stopped(
                    error.value(py).str().map_or_default(|s| s.to_string()),
                ));
            }
            if error.is_instance_of::<pyo3::exceptions::asyncio::CancelledError>(py) {
                // The binding cannot know what a tool that was cancelled from outside did.
                return Err(if cx.is_cancelled() {
                    ToolError::stopped("the run was stopped")
                } else {
                    ToolError::unknown("the tool was cancelled by its event loop")
                });
            }
            Err(ToolError::new(errors::describe(py, &error)))
        }
    }
}

/// The adapter that runs a Python tool function as core calls it.
fn tool_call(
    hook: Hook,
) -> impl Fn(ToolContext, Value) -> futures::future::BoxFuture<'static, ToolResult<ToolOutput>>
+ Send
+ Sync
+ 'static {
    move |cx, arguments| {
        let hook = hook.clone();
        Box::pin(async move {
            let for_take = cx.clone();
            let called = bridge::call_python(
                &hook,
                move |py| {
                    let ctx = Bound::new(py, PyToolContext { cx })?;
                    let arguments = convert::to_py(py, &arguments)?;
                    PyTuple::new(py, [ctx.into_any(), arguments])
                },
                move |py, result| tool_take(py, result, &for_take),
            )
            .await;
            called.unwrap_or_else(|error| Err(ToolError::new(error.message())))
        })
    }
}

/// A tool the server runs. Made with `@tool`, or with `Tool.function(..)` and a hand-written
/// schema. Not callable: use `tool.fn(..)` for the function, `await tool.call(ctx, arguments)`
/// to run it as the runtime does.
#[pyclass(frozen, module = "stonetread", name = "Tool")]
pub(crate) struct PyTool {
    pub(crate) tool: Tool,
    function: Option<Py<PyAny>>,
}

impl PyTool {
    /// A tool object for a core tool.
    pub(crate) fn of(tool: Tool) -> Self {
        Self {
            tool,
            function: None,
        }
    }
}

#[pymethods]
impl PyTool {
    #[classmethod]
    fn __class_getitem__<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        item: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        cls.py()
            .import("types")?
            .getattr("GenericAlias")?
            .call1((cls, item))
    }

    /// A tool from a function `f(ctx, arguments: dict)`, `async def` or plain (a plain one runs
    /// in a worker thread). `gate` is a plain `def (arguments: dict, ctx) -> PermissionDecision`, called at once
    /// before each call; it must not wait on anything.
    #[staticmethod]
    #[pyo3(signature = (name, description, schema, f, *, gate=None, approval=ApprovalArg::Flag(false), open=false, idempotent=false, effect="unknown", _fn=None, _before_app_gate=None))]
    #[allow(clippy::too_many_arguments, clippy::used_underscore_binding)]
    fn function(
        name: String,
        #[pyo3(from_py_with = convert::text_arg)] description: String,
        schema: &Bound<'_, PyAny>,
        f: &Bound<'_, PyAny>,
        gate: Option<&Bound<'_, PyAny>>,
        approval: ApprovalArg<'_>,
        open: bool,
        idempotent: bool,
        effect: &str,
        _fn: Option<Py<PyAny>>,
        _before_app_gate: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        if !f.is_callable() {
            return Err(PyTypeError::new_err(format!(
                "f is a function (ctx, arguments) -> result, not {}",
                type_name(f)
            )));
        }
        stonetread::limits::check_tool_name(&name).map_err(|e| errors::to_py(schema.py(), &e))?;
        let effect = declared_effect(schema.py(), effect)?;
        let schema = convert::to_json(schema, "schema")?;
        let hook = Hook::new(f)?;
        let call = tool_call(hook);
        let mut tool = Tool::builder(name)
            .effect(effect)
            .description(description)
            .input_schema(schema)
            .function(call);
        if _fn.is_some() {
            tool = tool.with_typed_arguments();
        }
        if let Some(gate) = gate.filter(|g| !g.is_none()) {
            let gate = sync_gate(gate, "gate")?;
            tool = tool.gate(tool_gate(Arc::new(gate)));
        } else if let Some(check) = _before_app_gate.filter(|g| !g.is_none()) {
            let check = sync_gate(check, "argument check")?;
            tool = tool.before_app_gate(tool_gate(Arc::new(check)));
        }
        if open && (gate.is_some() || !matches!(approval, ApprovalArg::Flag(false))) {
            return Err(PyTypeError::new_err(
                "open cannot be combined with approval or gate",
            ));
        }
        tool = match approval {
            ApprovalArg::Policy(policy) => tool.approval_with(policy.value.clone()),
            ApprovalArg::Flag(true) => tool.approval(),
            ApprovalArg::Flag(false) if open => tool.open(),
            ApprovalArg::Flag(false) => tool,
        };
        if idempotent {
            tool = tool.idempotent();
        }
        Ok(Self {
            tool,
            function: Some(_fn.unwrap_or_else(|| f.clone().unbind())),
        })
    }

    /// Return a new binding. The original Tool remains unchanged.
    fn with_connection(&self, py: Python<'_>, connection: &PyToolConnection) -> Self {
        Self {
            tool: self.tool.clone().with_connection(connection.0.clone()),
            function: self.function.as_ref().map(|f| f.clone_ref(py)),
        }
    }
    /// Bind an immutable destination without replacing the credential.
    fn with_target(&self, py: Python<'_>, target: &PyToolTarget) -> Self {
        Self {
            tool: self.tool.clone().with_target(target.0.clone()),
            function: self.function.as_ref().map(|f| f.clone_ref(py)),
        }
    }

    #[getter]
    fn connection(&self) -> Option<PyToolConnection> {
        self.tool.connection().cloned().map(PyToolConnection)
    }
    #[getter]
    fn target(&self) -> Option<PyToolTarget> {
        self.tool.target().cloned().map(PyToolTarget)
    }

    /// The name the model calls it by.
    #[getter]
    fn name(&self) -> &str {
        self.tool.name()
    }

    /// What the model is told it does.
    #[getter]
    fn description(&self) -> &str {
        self.tool.description()
    }

    /// The JSON Schema of the arguments.
    #[getter]
    fn input_schema<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::to_py(py, self.tool.input_schema())
    }

    /// Whether it may be run again once when its result is unknown.
    #[getter]
    fn is_idempotent(&self) -> bool {
        self.tool.is_idempotent()
    }

    /// Host declaration used for reporting.
    #[getter]
    fn effect(&self) -> &'static str {
        self.tool.declared_effect().as_str()
    }

    /// The function the tool was made from (`@tool` keeps the original), for an application's
    /// own unit tests: `await get_weather.fn(ctx, city="Seoul")`.
    #[getter(r#fn)]
    fn function_of(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.function.as_ref().map(|f| f.clone_ref(py))
    }

    /// Runs the tool as the runtime does, on the caller's loop: checks nothing of the gates.
    /// Returns what the model would read; a failure raises `ToolError` (`ToolStopped` when it
    /// was stopped).
    fn call<'py>(
        &self,
        py: Python<'py>,
        ctx: &Bound<'py, PyAny>,
        arguments: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let Ok(ctx) = ctx.cast::<PyToolContext>() else {
            return Err(PyTypeError::new_err(format!(
                "ctx is a ToolContext (stonetread.testing.tool_context(..) makes one), not {}",
                type_name(ctx)
            )));
        };
        let arguments = convert::to_json(arguments, "arguments")?;
        let home = Arc::new(HomeLoop::current(py)?);
        let called = self
            .tool
            .call(ctx.get().cx.without_preparation(), arguments);
        errors::coroutine(
            py,
            CALLER_LOOP.scope(home, async move {
                called
                    .await
                    .map(|output| output.content)
                    .map_err(Failure::Tool)
            }),
            |py, text: String| Ok(text.into_pyobject(py)?.into_any()),
        )
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    #[allow(clippy::unused_self)] // a Python method: `self` is the Tool called
    fn __call__(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        Err(PyTypeError::new_err(
            "a Tool is not called directly: use tool.fn(..) for the function itself, or await tool.call(ctx, arguments) to run it as the runtime does",
        ))
    }

    fn __repr__(&self) -> String {
        format!("Tool({:?})", self.tool.name())
    }
}

/// The built-in tool with which a model asks a person. `wait=None`: the model picks whether the
/// run waits for the answer; `True`: it always waits; `False`: it never waits.
#[pyfunction]
#[pyo3(name = "ask_user", signature = (wait=None))]
fn py_ask_user(wait: Option<bool>) -> PyTool {
    let tool = match wait {
        None => ask_user(),
        Some(true) => ask_user().always_wait(),
        Some(false) => ask_user().never_wait(),
    };
    PyTool::of(tool.into_tool())
}

/// A `Tool` from what an agent's `tools=` holds.
pub(crate) fn tool_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Tool> {
    if let Ok(tool) = obj.cast::<PyTool>() {
        return Ok(tool.get().tool.clone());
    }
    let hint = if obj.is_callable() {
        let name = obj
            .getattr("__name__")
            .map_or_else(|_| type_name(obj), |n| n.to_string());
        format!("{name} is a function: decorate it with @tool")
    } else {
        format!("not {}", type_name(obj))
    };
    Err(PyTypeError::new_err(format!(
        "tools= takes Tool objects (made with @tool or Tool.function); {hint}"
    )))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyToolConnection>()?;
    m.add_class::<PyToolTarget>()?;
    m.add_class::<PyApproval>()?;
    m.add_class::<PyPermissionDecision>()?;
    m.add("GateDecision", m.py().get_type::<PyPermissionDecision>())?;
    m.add_class::<PyToolEvent>()?;
    m.add_class::<PyToolContext>()?;
    m.add_class::<PyTool>()?;
    m.add_function(wrap_pyfunction!(py_ask_user, m)?)?;
    Ok(())
}
