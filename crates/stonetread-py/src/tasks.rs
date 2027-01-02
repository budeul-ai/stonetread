//! The collaboration settings, durable task handles and task snapshots.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};
use stonetread::{
    Collaboration, TaskHandle, TaskSnapshot,
    task::{TaskEvent, TaskInputKey, TaskInputReceipt},
};

use crate::convert::{self, Record};
use crate::errors;

pub(crate) mod background;

/// Opt-in task tools and limits for one tree, checked when the parent agent is built.
#[pyclass(frozen, module = "stonetread", eq, name = "Collaboration")]
#[derive(PartialEq)]
pub(crate) struct PyCollaboration {
    pub(crate) value: Collaboration,
}

#[pymethods]
impl PyCollaboration {
    #[new]
    #[pyo3(signature = (*, peer_messaging=false, shared_tasks=false,
        max_tasks=None, max_messages=None, max_depth=None, max_steps=None))]
    fn new(
        peer_messaging: bool,
        shared_tasks: bool,
        #[pyo3(from_py_with = convert::numeric)] max_tasks: Option<u32>,
        #[pyo3(from_py_with = convert::numeric)] max_messages: Option<u32>,
        #[pyo3(from_py_with = convert::numeric)] max_depth: Option<u32>,
        #[pyo3(from_py_with = convert::numeric)] max_steps: Option<u32>,
    ) -> Self {
        let mut value = Collaboration::new()
            .peer_messaging(peer_messaging)
            .shared_tasks(shared_tasks);
        if let Some(limit) = max_tasks {
            value = value.max_tasks(limit);
        }
        if let Some(limit) = max_messages {
            value = value.max_messages(limit);
        }
        if let Some(limit) = max_depth {
            value = value.max_depth(limit);
        }
        if let Some(limit) = max_steps {
            value = value.max_steps(limit);
        }
        Self { value }
    }

    #[getter]
    fn peer_messaging(&self) -> bool {
        self.value.peer_messaging
    }

    #[getter]
    fn shared_tasks(&self) -> bool {
        self.value.shared_tasks
    }

    #[getter]
    fn max_tasks(&self) -> u32 {
        self.value.max_tasks
    }

    #[getter]
    fn max_messages(&self) -> u32 {
        self.value.max_messages
    }

    #[getter]
    fn max_depth(&self) -> u32 {
        self.value.max_depth
    }

    #[getter]
    fn max_steps(&self) -> u32 {
        self.value.max_steps
    }
}

/// A durable task reference. Dropping a handle or cancelling a wait leaves the task running.
#[pyclass(frozen, module = "stonetread", name = "TaskHandle")]
pub(crate) struct PyTaskHandle {
    inner: TaskHandle,
}

#[pymethods]
impl PyTaskHandle {
    #[getter]
    fn thread_id(&self) -> &str {
        self.inner.thread_id().as_str()
    }

    #[getter]
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn snapshot<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        errors::coroutine(
            py,
            async move { Ok(task.snapshot().await?) },
            snapshot_to_py,
        )
    }

    fn wait<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        errors::coroutine(py, async move { Ok(task.wait().await?) }, snapshot_to_py)
    }

    /// The authenticated foreground origin, or None for an explicit submission.
    #[pyo3(signature = (*, by))]
    fn origin<'py>(&self, py: Python<'py>, by: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.origin(&by).await?) },
            |py, origin| match origin {
                Some(origin) => background::origin_to_py(py, &origin),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Retrieve this task's authorized family without listing the whole thread.
    #[pyo3(signature = (*, by))]
    fn family<'py>(&self, py: Python<'py>, by: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.family(&by).await?) },
            snapshots_to_py,
        )
    }

    /// Calls in the selected subtree. Only verified successes have private payloads.
    #[pyo3(signature = (*, by))]
    fn tool_results<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.tool_results(&by).await?) },
            crate::results::results_to_py,
        )
    }

    /// Return this requester's task and subtree totals after checking thread access.
    #[pyo3(signature = (*, by))]
    fn usage<'py>(&self, py: Python<'py>, by: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.usage(&by).await?) },
            convert::task_usage_to_py,
        )
    }

    /// Wait for visible questions in this task tree, or None when it finishes.
    #[pyo3(signature = (*, by))]
    fn wait_for_questions<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.wait_for_questions(&by).await?) },
            |py, questions| match questions {
                Some(items) => Ok(convert::pending_questions_to_py(py, &items)?.into_any()),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Agent keys on this task's delegation path and in reports it received.
    #[pyo3(signature = (*, by))]
    fn context_agents<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.context_agents(&by).await?) },
            |py, agents| {
                Ok(PyList::new(py, agents.iter().map(stonetread::AgentKey::as_str))?.into_any())
            },
        )
    }

    /// Return one outcome per tool call, without arguments or payloads.
    #[pyo3(signature = (*, by))]
    fn tool_outcomes<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.tool_outcomes(&by).await?) },
            |py, calls| {
                let list = PyList::empty(py);
                for call in calls {
                    list.append(
                        Record::new(py)
                            .set("origin", convert::origin_to_py(py, &call.origin)?)?
                            .set("run_id", call.run_id.as_str())?
                            .set("tool_call_id", call.tool_call_id.as_str())?
                            .set("tool", call.tool)?
                            .set("effect", call.effect.as_str())?
                            .set("toolset", call.toolset)?
                            .set("status", call.status.as_str())?
                            .set(
                                "reason",
                                call.reason.map(stonetread::ToolOutcomeReason::as_str),
                            )?
                            .build("TaskToolOutcome")?,
                    )?;
                }
                Ok(list.into_any())
            },
        )
    }

    /// Authenticate the requester and apply application permissions before this private read.
    #[pyo3(signature=(outcome, *, by))]
    fn tool_result<'py>(
        &self,
        py: Python<'py>,
        outcome: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        let outcome = crate::results::outcome(outcome)?;
        errors::coroutine(
            py,
            async move { Ok(task.tool_result(&by, &outcome).await?) },
            crate::results::optional_result,
        )
    }

    /// Read one authorized server dispatch. Only an unstarted call returns None.
    #[pyo3(signature=(outcome, *, by))]
    fn tool_dispatch<'py>(
        &self,
        py: Python<'py>,
        outcome: &Bound<'py, PyAny>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        let outcome = crate::results::outcome(outcome)?;
        errors::coroutine(
            py,
            async move { Ok(task.tool_dispatch(&by, &outcome).await?) },
            |py, value| match value {
                Some(dispatch) => {
                    Ok(Bound::new(py, crate::results::PyToolDispatch(dispatch))?.into_any())
                }
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Deliver another instruction to this task. Retry with the original message id.
    #[pyo3(signature = (message, *, by, message_id))]
    fn steer<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = convert::text_arg)] message: String,
        by: &Bound<'py, PyAny>,
        message_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.steer(&by, &message_id, &message).await?) },
            errors::none,
        )
    }

    /// Deliver once per caller and conversation. Shares request IDs with `answer_once`.
    #[pyo3(signature = (message, *, by, request_id))]
    fn steer_once<'py>(
        &self,
        py: Python<'py>,
        #[pyo3(from_py_with = convert::text_arg)] message: String,
        by: &Bound<'py, PyAny>,
        request_id: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.steer_once(&by, &request_id, &message).await?) },
            errors::none,
        )
    }

    /// Add a server-verified event reference to this task's private mailbox.
    #[pyo3(signature = (*, by, source, event_id, reference))]
    fn deliver_event<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
        source: String,
        event_id: String,
        reference: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move {
                let event = TaskEvent::new(source, event_id, reference)?;
                Ok(task.deliver_event(&by, event).await?)
            },
            receipt_to_py,
        )
    }

    /// Look up one event (`source` and `event_id`) or steering message (`message_id`).
    #[pyo3(signature = (*, by, source=None, event_id=None, message_id=None))]
    fn input_receipt<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
        source: Option<String>,
        event_id: Option<String>,
        message_id: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        let key = input_key(py, source, event_id, message_id)?;
        errors::coroutine(
            py,
            async move { Ok(task.input_receipt(&by, key).await?) },
            |py, receipt| match receipt {
                Some(receipt) => receipt_to_py(py, receipt),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Check the reserved turn only. This does not infer that the input was used.
    #[pyo3(signature = (*, by, source=None, event_id=None, message_id=None))]
    fn input_observation<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
        source: Option<String>,
        event_id: Option<String>,
        message_id: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        let key = input_key(py, source, event_id, message_id)?;
        errors::coroutine(
            py,
            async move { Ok(task.input_observation(&by, key).await?) },
            |py, result| match result {
                Some(observation) => Record::new(py)
                    .set("receipt", receipt_to_py(py, observation.receipt)?)?
                    .set(
                        "run_status",
                        convert::serialized(py, &observation.run_status)?,
                    )?
                    .set("has_output", observation.has_output)?
                    .build("TaskInputObservation"),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }

    /// Stable ID used if the final result is published.
    #[getter]
    fn result_message_id(&self) -> String {
        self.inner.result_message_id().to_string()
    }

    /// Publish one completed result to the thread, at most once.
    #[pyo3(signature = (*, by))]
    fn publish_result<'py>(
        &self,
        py: Python<'py>,
        by: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        let by = convert::author(by, "by")?;
        errors::coroutine(
            py,
            async move { Ok(task.publish_result(&by).await?) },
            |py, id| Ok(pyo3::types::PyString::new(py, id.as_str()).into_any()),
        )
    }

    /// Stop this task and its descendants.
    fn cancel<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let task = self.inner.clone();
        errors::coroutine(py, async move { Ok(task.cancel().await?) }, errors::none)
    }
}

pub(crate) fn handle_to_py(py: Python<'_>, inner: TaskHandle) -> PyResult<Bound<'_, PyAny>> {
    Ok(Bound::new(py, PyTaskHandle { inner })?.into_any())
}

fn input_key(
    py: Python<'_>,
    source: Option<String>,
    event_id: Option<String>,
    message_id: Option<String>,
) -> PyResult<TaskInputKey> {
    match (source, event_id, message_id) {
        (Some(source), Some(id), None) => Ok(TaskInputKey::event(source, id)),
        (None, None, Some(id)) => Ok(TaskInputKey::steer(id)),
        _ => Err(errors::invalid_argument(
            py,
            "supply either source and event_id or message_id",
        )),
    }
}

fn receipt_to_py(py: Python<'_>, receipt: TaskInputReceipt) -> PyResult<Bound<'_, PyAny>> {
    Record::new(py)
        .set("status", convert::serialized(py, &receipt.status)?)?
        .set("seq", receipt.seq)?
        .set("run_id", receipt.run_id.map(String::from))?
        .build("TaskInputReceipt")
}

pub(crate) fn snapshot_to_py(py: Python<'_>, snapshot: TaskSnapshot) -> PyResult<Bound<'_, PyAny>> {
    Record::new(py)
        .set("parts", crate::files::parts_to_py(py, &snapshot.parts)?)?
        .set("id", snapshot.id)?
        .set("root_id", snapshot.root_id)?
        .set("instance_id", snapshot.instance_id)?
        .set("request_id", snapshot.request_id)?
        .set("agent_instance", snapshot.agent_instance.map(String::from))?
        .set("parent_id", snapshot.parent_id)?
        .set("requested_by", snapshot.requested_by)?
        .set("agent", snapshot.agent)?
        .set("instruction", snapshot.instruction)?
        .set("status", convert::serialized(py, &snapshot.status)?)?
        .set("result", snapshot.result)?
        .set("error", snapshot.error)?
        .set("progress", PyTuple::new(py, snapshot.progress)?)?
        .set("input_tokens", snapshot.input_tokens)?
        .set("output_tokens", snapshot.output_tokens)?
        .build("TaskSnapshot")
}

pub(crate) fn snapshots_to_py(
    py: Python<'_>,
    snapshots: Vec<TaskSnapshot>,
) -> PyResult<Bound<'_, PyAny>> {
    let list = PyList::empty(py);
    for snapshot in snapshots {
        list.append(snapshot_to_py(py, snapshot)?)?;
    }
    Ok(list.into_any())
}

/// Only the host sees this context. No implicit serialization or content in repr.
#[pyclass(frozen, module = "stonetread.task", name = "QuestionTaskContext")]
pub(crate) struct PyQuestionTaskContext(pub(crate) stonetread::QuestionTaskContext);

#[pymethods]
impl PyQuestionTaskContext {
    #[getter]
    fn root_id(&self) -> &str {
        &self.0.root_id
    }

    #[getter]
    fn root_request_id(&self) -> Option<&str> {
        self.0.root_request_id.as_deref()
    }

    #[getter]
    fn context_agents<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        agent_keys(py, &self.0.context_agents)
    }
}

pub(crate) fn agent_keys<'py>(
    py: Python<'py>,
    keys: &[stonetread::AgentKey],
) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(py, keys.iter().map(stonetread::AgentKey::as_str))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyQuestionTaskContext>()?;
    m.add_class::<PyCollaboration>()?;
    m.add_class::<PyTaskHandle>()?;
    Ok(())
}
