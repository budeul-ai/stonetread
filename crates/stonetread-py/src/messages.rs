//! The native constructors behind `Message.user(..)` and the other factories: core makes the message, so the defaults and the generated id are core's.

use pyo3::prelude::*;
use stonetread::Message;

use crate::{convert, files};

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

/// A string with optional trailing files, or ordered text and file parts.
#[pyfunction]
#[pyo3(signature = (content, author=None, id=None, attachments=None))]
fn message_user(
    py: Python<'_>,
    content: &Bound<'_, PyAny>,
    author: Option<&Bound<'_, PyAny>>,
    id: Option<String>,
    attachments: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let mut message = if let Ok(text) = content.cast::<pyo3::types::PyString>() {
        Message::user(convert::text(text)?)
    } else {
        Message::user("").with_parts(files::parts_from_py(content)?)
    };
    if let Some(files) = attachments {
        for file in files::files_from_py(files)? {
            message = message.attachment(file);
        }
    }
    finish(py, message, author, id)
}

/// `Message.assistant(content, *, author=None, id=None)`.
#[pyfunction]
#[pyo3(signature = (content, author=None, id=None))]
fn message_assistant(
    py: Python<'_>,
    content: &Bound<'_, pyo3::types::PyString>,
    author: Option<&Bound<'_, PyAny>>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(py, Message::assistant(convert::text(content)?), author, id)
}

/// `Message.tool(tool_call_id, content, *, id=None)`.
#[pyfunction]
#[pyo3(signature = (tool_call_id, content, id=None))]
fn message_tool(
    py: Python<'_>,
    tool_call_id: String,
    content: &Bound<'_, pyo3::types::PyString>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(
        py,
        Message::tool(tool_call_id, convert::text(content)?),
        None,
        id,
    )
}

/// `Message.reasoning(content, *, id=None)`.
#[pyfunction]
#[pyo3(signature = (content, id=None))]
fn message_reasoning(
    py: Python<'_>,
    content: &Bound<'_, pyo3::types::PyString>,
    id: Option<String>,
) -> PyResult<Py<PyAny>> {
    finish(py, Message::reasoning(convert::text(content)?), None, id)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(message_user, m)?)?;
    m.add_function(wrap_pyfunction!(message_assistant, m)?)?;
    m.add_function(wrap_pyfunction!(message_tool, m)?)?;
    m.add_function(wrap_pyfunction!(message_reasoning, m)?)?;
    Ok(())
}
