//! The native constructors behind `Message.user(..)` and the other factories (phase 9 brief
//! 3.8): core makes the message, so the defaults and the generated id are core's.

use pyo3::prelude::*;
use stonetread::Message;

use crate::convert;

fn finish(
    py: Python<'_>,
    mut message: Message,
    author: Option<&Bound<'_, PyAny>>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    if let Some(author) = convert::opt_author(author, "author")? {
        message = message.author(author);
    }
    if let Some(id) = id {
        message = message.id(id);
    }
    Ok(convert::message_to_py(py, &message)?.unbind())
}

/// `Message.user(content, *, author=None, id=None)`.
#[pyfunction]
#[pyo3(signature = (content, author=None, id=None))]
fn message_user(
    py: Python<'_>,
    content: String,
    author: Option<&Bound<'_, PyAny>>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(py, Message::user(content), author, id)
}

/// `Message.assistant(content, *, author=None, id=None)`.
#[pyfunction]
#[pyo3(signature = (content, author=None, id=None))]
fn message_assistant(
    py: Python<'_>,
    content: String,
    author: Option<&Bound<'_, PyAny>>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(py, Message::assistant(content), author, id)
}

/// `Message.tool(tool_call_id, content, *, id=None)`.
#[pyfunction]
#[pyo3(signature = (tool_call_id, content, id=None))]
fn message_tool(
    py: Python<'_>,
    tool_call_id: String,
    content: String,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(py, Message::tool(tool_call_id, content), None, id)
}

/// `Message.reasoning(content, *, id=None)`.
#[pyfunction]
#[pyo3(signature = (content, id=None))]
fn message_reasoning(py: Python<'_>, content: String, id: Option<String>) -> PyResult<Py<PyAny>> {
    finish(py, Message::reasoning(content), None, id)
}

/// `Message.activity(kind, content, *, id=None)`.
#[pyfunction]
#[pyo3(signature = (kind, content, id=None))]
fn message_activity(
    py: Python<'_>,
    kind: String,
    content: &Bound<'_, PyAny>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    let content = convert::to_json_object(content, "content")?;
    finish(py, Message::activity(kind, content), None, id)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(message_user, m)?)?;
    m.add_function(wrap_pyfunction!(message_assistant, m)?)?;
    m.add_function(wrap_pyfunction!(message_tool, m)?)?;
    m.add_function(wrap_pyfunction!(message_reasoning, m)?)?;
    m.add_function(wrap_pyfunction!(message_activity, m)?)?;
    Ok(())
}
