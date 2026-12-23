//! The helpers of `stonetread.testing` that need native code:
//! `observers_delivered`, `run_start`, `tool_context`.

use std::sync::Arc;

use pyo3::prelude::*;
use stonetread::testing;

use crate::convert;
use crate::errors::{self, Failure};
use crate::runtime::NativeRuntime;
use crate::tool::{PyData, PyToolContext};

/// Waits until no observer row is left undelivered (rows given up on do not count).
#[pyfunction]
fn observers_delivered<'py>(
    py: Python<'py>,
    runtime: &NativeRuntime,
) -> PyResult<Bound<'py, PyAny>> {
    let runtime = runtime.rt(py)?;
    errors::awaitable(
        py,
        async move {
            testing::observers_delivered(&runtime)
                .await
                .map_err(Failure::from)
        },
        errors::none,
    )
}

/// A `RunStart` for testing a resolver: a new run id, attempt 1, nobody who asked.
#[pyfunction]
fn run_start(py: Python<'_>, agent: String, thread: String) -> PyResult<Bound<'_, PyAny>> {
    let start = testing::run_start(agent, &thread.into());
    convert::run_start_to_py(py, &start)
}

/// A `ToolContext` for calling a tool directly in a test: new thread, run and call ids unless
/// given, not cancelled, and no host, so `post_question` raises `ToolError`.
#[pyfunction]
#[pyo3(signature = (agent, *, thread=None, run=None, tool_call=None, requested_by=None, approved_by=None, input=None, data=None, origin=None))]
#[allow(clippy::too_many_arguments)]
fn tool_context(
    agent: String,
    thread: Option<String>,
    run: Option<String>,
    tool_call: Option<String>,
    requested_by: Option<&Bound<'_, PyAny>>,
    approved_by: Option<&Bound<'_, PyAny>>,
    input: Option<&Bound<'_, PyAny>>,
    data: Option<&Bound<'_, PyAny>>,
    origin: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyToolContext> {
    let mut cx = testing::tool_context(agent);
    if let Some(thread) = thread {
        cx = cx.thread(thread);
    }
    if let Some(run) = run {
        cx = cx.run(run);
    }
    if let Some(call) = tool_call {
        cx = cx.tool_call(call);
    }
    if let Some(by) = convert::opt_author(requested_by, "requested_by")? {
        cx = cx.requested_by(by);
    }
    if let Some(by) = convert::opt_author(approved_by, "approved_by")? {
        cx = cx.approved_by(by);
    }
    if let Some(input) = input.filter(|i| !i.is_none()) {
        cx = cx.input(convert::to_json(input, "input")?);
    }
    if let Some(data) = data.filter(|d| !d.is_none()) {
        cx = cx.data(PyData(Arc::new(data.clone().unbind())));
    }
    if let Some(origin) = origin {
        cx = cx.origin(convert::origin_from_py(origin)?);
    }
    Ok(PyToolContext { cx: cx.build() })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(observers_delivered, m)?)?;
    m.add_function(wrap_pyfunction!(run_start, m)?)?;
    m.add_function(wrap_pyfunction!(tool_context, m)?)?;
    Ok(())
}
