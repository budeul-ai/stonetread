//! Explicit private reads use the Rust verification path. Only selectors
//! cross into it; Python records never supply trusted provenance or content.
use crate::{
    convert::{self, Record},
    errors,
};
use pyo3::{exceptions::PyTypeError, prelude::*, types::PyList};
use serde_json::json;
use stonetread::{
    RunId, RunRelations, RunToolOutcome, ToolResultRef, VerifiedToolResult, task::TaskToolOutcome,
};

#[pyclass(frozen, module = "stonetread", name = "RunRelations")]
pub(crate) struct PyRunRelations(pub(crate) RunRelations);

#[pymethods]
impl PyRunRelations {
    fn ancestors(&self, py: Python<'_>, run_id: &str) -> PyResult<Vec<String>> {
        Ok(self
            .0
            .ancestors(&RunId::from(run_id))
            .map_err(|e| errors::to_py(py, &e))?
            .into_iter()
            .map(String::from)
            .collect())
    }
    fn downstream(&self, py: Python<'_>, run_ids: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
        let runs = convert::strings(run_ids, "run_ids")?
            .into_iter()
            .map(RunId::from)
            .collect::<Vec<_>>();
        Ok(self
            .0
            .downstream(&runs)
            .map_err(|e| errors::to_py(py, &e))?
            .into_iter()
            .map(String::from)
            .collect())
    }
    fn dispatch_id(&self, py: Python<'_>, run_id: &str) -> PyResult<Option<&str>> {
        Ok(self
            .0
            .dispatch_id(&RunId::from(run_id))
            .map_err(|e| errors::to_py(py, &e))?
            .map(stonetread::MessageId::as_str))
    }
}

pub(crate) fn call_to_py<'py>(
    py: Python<'py>,
    call: &RunToolOutcome,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("run", convert::run_ref_to_py(py, &call.run)?)?
        .set("agent", call.agent.as_str())?
        .set("tool_call_id", call.tool_call_id.as_str())?
        .set("tool", &call.tool)?
        .set("runs_on", call.runs_on.as_str())?
        .set("effect", call.effect.as_str())?
        .set("toolset", call.toolset.as_deref())?
        .set("status", call.status.as_str())?
        .set(
            "reason",
            call.reason.map(stonetread::ToolOutcomeReason::as_str),
        )?
        .set("message_seq", call.message_seq)?
        .set("result_seq", call.result_seq)?
        .set("retries", call.retries)?
        .build("RunToolOutcome")
}

pub(crate) fn outcome(obj: &Bound<'_, PyAny>) -> PyResult<TaskToolOutcome> {
    if !obj.is_instance(&convert::record_class(obj.py(), "TaskToolOutcome")?)? {
        return Err(PyTypeError::new_err("expected a TaskToolOutcome"));
    }
    let id = |key: &str| convert::text_arg(&obj.getattr(key)?);
    let optional = |key: &str| convert::opt_string(&obj.getattr(key)?);
    let value = json!({
        "origin":convert::origin_from_py(&obj.getattr("origin")?)?,
        "run_id":id("run_id")?,"tool_call_id":id("tool_call_id")?,"tool":id("tool")?,
        "toolset":optional("toolset")?,"effect":id("effect")?,"status":id("status")?,
        "reason":optional("reason")?,
    });
    serde_json::from_value(value).map_err(|_| PyTypeError::new_err("invalid TaskToolOutcome"))
}

pub(crate) fn reference(obj: &Bound<'_, PyAny>) -> PyResult<Option<ToolResultRef>> {
    if !obj.is_instance(&convert::record_class(obj.py(), "ToolResultRef")?)? {
        return Ok(None);
    }
    let seq = |key: &str| -> PyResult<u64> { convert::numeric(&obj.getattr(key)?) };
    let value = json!({
        "run":convert::run_ref_from_py(&obj.getattr("run")?)?,
        "tool_call_id":convert::text_arg(&obj.getattr("tool_call_id")?)?,
        "message_seq":seq("message_seq")?,"result_seq":seq("result_seq")?,
        "result_run_id":convert::opt_string(&obj.getattr("result_run_id")?)?,
        "revision":convert::text_arg(&obj.getattr("revision")?)?,
    });
    serde_json::from_value(value)
        .map(Some)
        .map_err(|_| PyTypeError::new_err("invalid ToolResultRef"))
}

/// Host-only, like the private result view. The default repr omits all fields.
#[pyclass(frozen, module = "stonetread", name = "ToolDispatch")]
pub(crate) struct PyToolDispatch(pub(crate) stonetread::ToolDispatch);

#[pymethods]
impl PyToolDispatch {
    #[getter]
    fn arguments(&self) -> &str {
        &self.0.arguments
    }
    #[getter]
    fn connection(&self) -> Option<crate::tool::PyToolConnection> {
        self.0.connection.clone().map(crate::tool::PyToolConnection)
    }
    #[getter]
    fn target(&self) -> Option<crate::tool::PyToolTarget> {
        self.0.target.clone().map(crate::tool::PyToolTarget)
    }
    #[getter]
    fn allowed_by(&self) -> &'static str {
        self.0.admission.allowed_by.as_str()
    }
    #[getter]
    fn grant_id(&self) -> Option<u64> {
        self.0.admission.grant_id.map(|id| id.0)
    }
    #[getter]
    fn retries(&self) -> u8 {
        self.0.admission.retries
    }
    #[getter]
    fn approved_by<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.0.approved_by.as_ref())
    }
}

/// Explicit application read. No implicit conversion to dictionaries or a
/// representation containing the arguments and response.
#[pyclass(frozen, module = "stonetread", name = "VerifiedToolResult")]
pub(crate) struct PyVerifiedToolResult(VerifiedToolResult);

#[pymethods]
impl PyVerifiedToolResult {
    #[getter]
    fn reference<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let r = &self.0.reference;
        Record::new(py)
            .set("run", convert::run_ref_to_py(py, &r.run)?)?
            .set("tool_call_id", r.tool_call_id.as_str())?
            .set("message_seq", r.message_seq)?
            .set("result_seq", r.result_seq)?
            .set("result_run_id", r.result_run_id.as_ref().map(RunId::as_str))?
            .set("revision", &r.revision)?
            .build("ToolResultRef")
    }
    #[getter]
    fn call<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        call_to_py(py, &self.0.call)
    }
    #[getter]
    fn agent_instance(&self) -> Option<&str> {
        self.0
            .agent_instance
            .as_ref()
            .map(stonetread::AgentInstanceId::as_str)
    }
    #[getter]
    fn connection(&self) -> Option<crate::tool::PyToolConnection> {
        self.0.connection.clone().map(crate::tool::PyToolConnection)
    }
    #[getter]
    fn target(&self) -> Option<crate::tool::PyToolTarget> {
        self.0.target.clone().map(crate::tool::PyToolTarget)
    }
    #[getter]
    fn requested_by<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.0.requested_by.as_ref())
    }
    #[getter]
    fn approved_by<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.0.approved_by.as_ref())
    }
    #[getter]
    fn allowed_by(&self) -> Option<&'static str> {
        self.0.allowed_by.map(stonetread::AllowedBy::as_str)
    }
    #[getter]
    fn run_status(&self) -> &'static str {
        self.0.run_status.as_str()
    }
    #[getter]
    fn result_run_status(&self) -> Option<&'static str> {
        self.0.result_run_status.map(stonetread::RunStatus::as_str)
    }
    #[getter]
    fn arguments(&self) -> &str {
        &self.0.arguments
    }
    #[getter]
    fn content(&self) -> &str {
        &self.0.content
    }
}

pub(crate) fn results_to_py(
    py: Python<'_>,
    results: Vec<(RunToolOutcome, Option<VerifiedToolResult>)>,
) -> PyResult<Bound<'_, PyAny>> {
    let list = PyList::empty(py);
    for (call, result) in results {
        list.append((call_to_py(py, &call)?, optional_result(py, result)?))?;
    }
    Ok(list.into_any())
}

pub(crate) fn optional_result(
    py: Python<'_>,
    value: Option<VerifiedToolResult>,
) -> PyResult<Bound<'_, PyAny>> {
    match value {
        Some(result) => Ok(Bound::new(py, PyVerifiedToolResult(result))?.into_any()),
        None => Ok(py.None().into_bound(py)),
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyRunRelations>()?;
    m.add_class::<PyToolDispatch>()?;
    m.add_class::<PyVerifiedToolResult>()
}
