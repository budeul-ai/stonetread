//! Rust errors as Python exceptions, and Python exceptions as the text a hook's error carries.

use std::future::Future;
use std::sync::{Mutex, PoisonError};

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyCFunction, PyType};
use stonetread::{Error, ToolError};

static FROM_CODE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static AWAITED: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static TOOL_ERROR: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static TOOL_UNKNOWN: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static TOOL_STOPPED: PyOnceLock<Py<PyType>> = PyOnceLock::new();

/// The `StoneTreadError` subclass instance for a Rust error (`_errors.from_code`), not raised:
/// a failed run's `result.error` is one.
pub(crate) fn instance<'py>(py: Python<'py>, error: &Error) -> PyResult<Bound<'py, PyAny>> {
    let from_code = FROM_CODE.get_or_try_init(py, || {
        py.import("stonetread._errors")?
            .getattr("from_code")
            .map(Bound::unbind)
    })?;
    from_code.bind(py).call1((
        error.code().as_str(),
        error.message(),
        error.is_instance_binding_conflict(),
    ))
}

/// A Rust error raised in Python as the class of its code.
pub(crate) fn to_py(py: Python<'_>, error: &Error) -> PyErr {
    match instance(py, error) {
        Ok(exception) => PyErr::from_value(exception),
        Err(error) => error,
    }
}

/// `InvalidArgumentError(message)`: a value the runtime refuses, found by the binding (an
/// unknown enum string, a negative number of seconds).
pub(crate) fn invalid_argument(py: Python<'_>, message: impl Into<String>) -> PyErr {
    to_py(py, &Error::invalid_argument(message))
}

/// `ToolError(message)`, or `ToolStopped(message)` for a tool that was stopped: what a direct
/// `await tool.call(..)` raises.
pub(crate) fn tool_error_to_py(py: Python<'_>, error: &ToolError) -> PyErr {
    let class = if error.is_stopped() {
        TOOL_STOPPED.import(py, "stonetread._errors", "ToolStopped")
    } else if error.is_unknown() {
        TOOL_UNKNOWN.import(py, "stonetread._errors", "ToolOutcomeUnknown")
    } else {
        TOOL_ERROR.import(py, "stonetread._errors", "ToolError")
    };
    match class.and_then(|class| class.call1((error.message(),))) {
        Ok(exception) => PyErr::from_value(exception),
        Err(error) => error,
    }
}

/// Whether a Python exception is a `ToolError` (or a `ToolStopped`).
pub(crate) fn is_tool_error(py: Python<'_>, error: &PyErr) -> bool {
    TOOL_ERROR
        .import(py, "stonetread._errors", "ToolError")
        .is_ok_and(|class| error.is_instance(py, class))
}

pub(crate) fn is_tool_unknown(py: Python<'_>, error: &PyErr) -> bool {
    TOOL_UNKNOWN
        .import(py, "stonetread._errors", "ToolOutcomeUnknown")
        .is_ok_and(|class| error.is_instance(py, class))
}

/// Whether a Python exception is a `ToolStopped`.
pub(crate) fn is_tool_stopped(py: Python<'_>, error: &PyErr) -> bool {
    TOOL_STOPPED
        .import(py, "stonetread._errors", "ToolStopped")
        .is_ok_and(|class| error.is_instance(py, class))
}

/// The text of a Python exception as a hook's error carries it: `str(e)` for a
/// `ToolError`, which is written for the model; otherwise `TypeName: message`, or the type name
/// alone when the message is empty.
pub(crate) fn describe(py: Python<'_>, error: &PyErr) -> String {
    let value = error.value(py);
    let text = value.str().map_or_default(|s| s.to_string());
    if is_tool_error(py, error) {
        return text;
    }
    let name = value
        .get_type()
        .name()
        .map_or_else(|_| "Exception".to_owned(), |name| name.to_string());
    if text.is_empty() {
        name
    } else {
        format!("{name}: {text}")
    }
}

/// A policy hook may deliberately raise a framework error. Unexpected exception text
/// stays in the application's traceback log, away from durable state and model requests.
pub(crate) fn policy_error(py: Python<'_>, error: &PyErr) -> String {
    static FRAMEWORK: PyOnceLock<Py<PyType>> = PyOnceLock::new();
    if error.is_instance_of::<PyRuntimeError>(py)
        && let Some(cause) = error.cause(py)
        && (cause.is_instance_of::<pyo3::exceptions::PySystemExit>(py)
            || cause.is_instance_of::<pyo3::exceptions::PyKeyboardInterrupt>(py))
    {
        return format!(
            "{} raised in the hook",
            crate::bridge::type_name(cause.value(py).as_any())
        );
    }
    if is_tool_error(py, error)
        || FRAMEWORK
            .import(py, "stonetread._errors", "StoneTreadError")
            .is_ok_and(|class| error.is_instance(py, class))
    {
        return describe(py, error);
    }
    format!(
        "{} raised in the hook",
        crate::bridge::type_name(error.value(py).as_any())
    )
}

/// What a native awaitable can fail with; it becomes a Python exception when the result is
/// handed to the loop, with the GIL held.
pub(crate) enum Failure {
    /// A facade error: the class of its code.
    Facade(Error),
    /// A tool's failure: `ToolError` or `ToolStopped`.
    Tool(ToolError),
    /// A Python exception made without the GIL (`PyErr::new` is lazy).
    Python(PyErr),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Facade(error)
    }
}

impl From<PyErr> for Failure {
    fn from(error: PyErr) -> Self {
        Self::Python(error)
    }
}

impl Failure {
    /// A `RuntimeError` for a lifecycle mistake.
    pub(crate) fn runtime_error(message: impl Into<String>) -> Self {
        Self::Python(PyRuntimeError::new_err(message.into()))
    }

    fn into_py(self, py: Python<'_>) -> PyErr {
        match self {
            Self::Facade(error) => to_py(py, &error),
            Self::Tool(error) => tool_error_to_py(py, &error),
            Self::Python(error) => error,
        }
    }
}

/// How a native awaitable's value becomes a Python object, with the GIL held.
pub(crate) type Convert<T> = for<'py> fn(Python<'py>, T) -> PyResult<Bound<'py, PyAny>>;

/// A native awaitable's outcome as Python, with the GIL held: the value converted by `convert`,
/// or the failure as its exception.
pub(crate) fn settle<T>(
    py: Python<'_>,
    outcome: Result<T, Failure>,
    convert: Convert<T>,
) -> PyResult<Bound<'_, PyAny>> {
    match outcome {
        Ok(value) => convert(py, value),
        Err(failure) => Err(failure.into_py(py)),
    }
}

/// An `asyncio.Future` of the running loop that resolves to `fut`'s value, converted by
/// `convert`. Cancelling it drops `fut`.
pub(crate) fn awaitable<T, F>(
    py: Python<'_>,
    fut: F,
    convert: Convert<T>,
) -> PyResult<Bound<'_, PyAny>>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Failure>> + Send + 'static,
{
    crate::rt::awaitable(py, fut, convert)
}

/// Public coroutines must not submit work to Tokio until their first poll. Closing
/// a coroutine or cancelling its task before then simply drops the Rust future.
pub(crate) fn coroutine<T, F>(
    py: Python<'_>,
    fut: F,
    convert: Convert<T>,
) -> PyResult<Bound<'_, PyAny>>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Failure>> + Send + 'static,
{
    crate::rt::check_process()?;
    let owner = crate::rt::running_loop(py)?.unbind();
    let pending = Mutex::new(Some(fut));
    let start = PyCFunction::new_closure(py, None, None, move |args, _| {
        let py = args.py();
        if !crate::rt::running_loop(py)?.is(owner.bind(py)) {
            return Err(PyRuntimeError::new_err(
                "await the coroutine on its original event loop",
            ));
        }
        let fut = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| PyRuntimeError::new_err("the coroutine was already started"))?;
        awaitable(py, fut, convert).map(Bound::unbind)
    })?;
    AWAITED
        .import(py, "stonetread._invoke", "awaited")?
        .call1((start,))
}

/// `None`, for awaitables whose value is nothing.
// Its type is `Convert<()>`, which returns a `PyResult`.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn none(py: Python<'_>, (): ()) -> PyResult<Bound<'_, PyAny>> {
    Ok(py.None().into_bound(py))
}
