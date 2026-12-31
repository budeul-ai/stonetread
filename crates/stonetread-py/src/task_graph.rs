//! Python records supply observations. Dependency and admission rules stay in the SDK.
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};
use stonetread::{
    TaskStatus, task::TaskGraph, task::TaskNode, task::TaskObservation, task::TaskPlan,
};

use crate::convert::{self, Record};
use crate::errors;

/// A pure dependency plan for independent root tasks. Does not submit or cancel work.
#[pyclass(frozen, module = "stonetread.task", name = "TaskGraph")]
pub(crate) struct PyTaskGraph {
    graph: TaskGraph,
}

#[pymethods]
impl PyTaskGraph {
    #[new]
    fn new(py: Python<'_>, nodes: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut entries = Vec::new();
        for row in nodes.try_iter()? {
            let row = row?;
            let name = row.getattr("node")?.extract::<String>()?;
            let after = row.getattr("after")?.extract::<Vec<String>>()?;
            let mut node = TaskNode::new(name).after(after);
            if let Some(key) = row.getattr_opt("exclusive")?
                && !key.is_none()
            {
                node = node.exclusive(key.extract::<String>()?);
            }
            entries.push(node);
        }
        let graph = TaskGraph::new(entries).map_err(|err| errors::to_py(py, &err))?;
        Ok(Self { graph })
    }

    fn contains(&self, node: &str) -> bool {
        self.graph.contains(node)
    }

    fn requires(&self, node: &str, ancestor: &str) -> bool {
        self.graph.requires(node, ancestor)
    }

    /// Count all reservations and live roots before choosing starts.
    fn plan<'py>(
        &self,
        py: Python<'py>,
        observations: &Bound<'py, PyDict>,
        #[pyo3(from_py_with = convert::numeric)] max_active: usize,
    ) -> PyResult<Bound<'py, PyAny>> {
        let plan = self.graph.plan(rows(observations)?, max_active);
        to_py(py, plan.map_err(|err| errors::to_py(py, &err))?)
    }

    /// Request stops. Repeat until all observed roots are terminal.
    fn stop_all<'py>(
        &self,
        py: Python<'py>,
        observations: &Bound<'py, PyDict>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let plan = self.graph.stop_all(rows(observations)?);
        to_py(py, plan.map_err(|err| errors::to_py(py, &err))?)
    }
}

fn status(py: Python<'_>, name: String) -> PyResult<TaskStatus> {
    serde_json::from_value(serde_json::Value::String(name))
        .map_err(|_| errors::invalid_argument(py, "unknown task status"))
}

fn rows(observations: &Bound<'_, PyDict>) -> PyResult<Vec<(String, TaskObservation)>> {
    let py = observations.py();
    let mut rows = Vec::with_capacity(observations.len());
    for (key, row) in observations.copy()?.iter() {
        let state = row.getattr("state")?;
        let observed = if state.is_instance_of::<PyString>() {
            let name = state.extract::<String>()?;
            match name.as_str() {
                "pending" => TaskObservation::pending(),
                "reserved" => TaskObservation::reserved(),
                "skipped" => TaskObservation::skipped(),
                _ => TaskObservation::task(status(py, name)?),
            }
        } else {
            let id = state.getattr("id")?.extract::<String>()?;
            let root = state.getattr("root_id")?.extract::<String>()?;
            let parent = state.getattr("parent_id")?.extract::<Option<String>>()?;
            let status = status(py, state.getattr("status")?.extract()?)?;
            TaskObservation::from_root(&id, &root, parent.as_deref(), status)
                .map_err(|err| errors::to_py(py, &err))?
        };
        rows.push((
            key.extract()?,
            observed
                .available(row.getattr("available")?.extract()?)
                .usable(row.getattr("usable")?.extract()?)
                .stop(row.getattr("stop")?.extract()?),
        ));
    }
    Ok(rows)
}

fn to_py(py: Python<'_>, plan: TaskPlan) -> PyResult<Bound<'_, PyAny>> {
    let settled = plan.is_settled();
    let mut steps = Vec::with_capacity(plan.steps.len());
    for step in plan.steps {
        steps.push(
            Record::new(py)
                .set("node", step.node)?
                .set("action", convert::serialized(py, &step.action)?)?
                .set("status", convert::serialized(py, &step.status)?)?
                .set("ready", step.ready)?
                .set("blocked_by", step.blocked_by)?
                .build("TaskDecision")?,
        );
    }
    Record::new(py)
        .set("steps", PyTuple::new(py, steps)?)?
        .set("active", plan.active)?
        .set("settled", settled)?
        .build("TaskPlan")
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyTaskGraph>()
}
