//! `Answer`: a person's answer to a blocking question.

use pyo3::prelude::*;
use stonetread::{Answer, AnswerKind, Remember};

use crate::convert;

pub(crate) const REMEMBER: &[(&str, Remember)] =
    &[("thread", Remember::Thread), ("always", Remember::Always)];

/// A person's answer to a blocking question: `Answer.approve(..)`, `Answer.reject(..)` or
/// `Answer.reply(..)`.
#[pyclass(frozen, module = "stonetread", name = "Answer", eq)]
#[derive(PartialEq)]
pub(crate) struct PyAnswer {
    pub(crate) value: Answer,
}

#[pymethods]
impl PyAnswer {
    /// Yes, for an approval or a retry question. `remember` is `"thread"` or `"always"`, for a
    /// question that offered to remember.
    #[staticmethod]
    #[pyo3(signature = (question_id, *, remember=None))]
    fn approve(py: Python<'_>, question_id: String, remember: Option<&str>) -> PyResult<Self> {
        let mut value = Answer::approve(question_id);
        if let Some(remember) = remember {
            value = value.remember(convert::choice(py, "remember", remember, REMEMBER)?);
        }
        Ok(Self { value })
    }

    /// No, with a reason for the model to read (`None` is an empty reason).
    #[staticmethod]
    #[pyo3(signature = (question_id, *, reason=None))]
    fn reject(
        question_id: String,
        #[pyo3(from_py_with = convert::opt_string)] reason: Option<String>,
    ) -> Self {
        let mut value = Answer::reject(question_id);
        if let Some(reason) = reason {
            value = value.reason(reason);
        }
        Self { value }
    }

    /// The answer to an input question: any JSON value.
    #[staticmethod]
    fn reply(question_id: String, value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let value = convert::to_json(value, "value")?;
        Ok(Self {
            value: Answer::reply(question_id, value),
        })
    }

    /// The question answered.
    #[getter]
    fn question_id(&self) -> &str {
        self.value.question_id.as_str()
    }

    /// `"approve"`, `"reject"` or `"reply"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match &self.value.kind {
            AnswerKind::Approve => "approve",
            AnswerKind::Reject { .. } => "reject",
            AnswerKind::Reply(_) => "reply",
        }
    }

    /// `"thread"`, `"always"` or `None`.
    #[getter]
    fn remember(&self) -> Option<&'static str> {
        let remember = self.value.remember?;
        REMEMBER
            .iter()
            .find(|(_, value)| *value == remember)
            .map(|(name, _)| *name)
    }

    /// A rejection's reason (`None` for another kind).
    #[getter]
    fn reason(&self) -> Option<&str> {
        match &self.value.kind {
            AnswerKind::Reject { reason } => Some(reason),
            _ => None,
        }
    }

    /// A reply's value (`None` for another kind).
    #[getter]
    fn value<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        match &self.value.kind {
            AnswerKind::Reply(value) => convert::to_py(py, value),
            _ => Ok(py.None().into_bound(py)),
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let id = self.value.question_id.as_str();
        Ok(match self.kind() {
            "approve" => match self.remember() {
                Some(remember) => format!("Answer.approve({id:?}, remember={remember:?})"),
                None => format!("Answer.approve({id:?})"),
            },
            "reject" => format!(
                "Answer.reject({id:?}, reason={:?})",
                self.reason().unwrap_or("")
            ),
            _ => format!("Answer.reply({id:?}, {})", self.value(py)?.repr()?),
        })
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyAnswer>()
}
