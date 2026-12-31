//! Convert trusted Python decisions to the same request used by explicit tasks.
use std::sync::Arc;

use pyo3::{
    exceptions::PyTypeError,
    prelude::*,
    types::{PyDict, PyTuple},
};
use stonetread::{
    ResolveError, TaskRequest,
    task::{BackgroundAction, BackgroundDecision, BackgroundRequest, TaskOrigin, TaskSource},
};

use crate::{
    bridge::{self, Hook},
    convert::{self, Record},
    errors,
};

pub(crate) fn source_to_py<'py>(
    py: Python<'py>,
    source: Option<&TaskSource>,
) -> PyResult<Bound<'py, PyAny>> {
    let Some(source) = source else {
        return Ok(py.None().into_bound(py));
    };
    Record::new(py)
        .set("message_id", source.message_id.as_str())?
        .set("seq", source.seq)?
        .build("TaskSource")
}

pub(crate) fn origin_to_py<'py>(
    py: Python<'py>,
    origin: &TaskOrigin,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("request", convert::run_ref_to_py(py, &origin.request)?)?
        .set("run", convert::run_ref_to_py(py, &origin.run)?)?
        .set("tool_call_id", origin.call.as_str())?
        .set("source", source_to_py(py, origin.source.as_ref())?)?
        .set("lead", origin.lead.as_str())?
        .set("launcher", origin.launcher.as_str())?
        .set(
            "agent_instance",
            origin
                .agent_instance
                .as_ref()
                .map(stonetread::AgentInstanceId::as_str),
        )?
        .build("TaskOrigin")
}

fn request_to_py<'py>(py: Python<'py>, request: &BackgroundRequest) -> PyResult<Bound<'py, PyAny>> {
    let record = Record::new(py)
        .set("origin", origin_to_py(py, &request.origin)?)?
        .set(
            "requested_by",
            convert::author_to_py(py, &request.requested_by)?,
        )?
        .set("request_id", &request.request_id)?;
    match &request.action {
        BackgroundAction::Start { instruction } => record
            .set("action", "start")?
            .set("instruction", instruction)?,
        BackgroundAction::List => record.set("action", "list")?,
        BackgroundAction::Inspect { task_id, agent } => record
            .set("action", "inspect")?
            .set("task_id", task_id)?
            .set("agent", agent.as_str())?,
        BackgroundAction::Steer {
            task_id,
            agent,
            message,
        } => record
            .set("action", "steer")?
            .set("task_id", task_id)?
            .set("agent", agent.as_str())?
            .set("message", message)?,
        BackgroundAction::Cancel { task_id, agent } => record
            .set("action", "cancel")?
            .set("task_id", task_id)?
            .set("agent", agent.as_str())?,
    }
    .build("BackgroundRequest")
}

pub(crate) fn with_instances(
    mut task: TaskRequest,
    instance: Option<String>,
    delegates: Option<std::collections::BTreeMap<String, String>>,
) -> TaskRequest {
    if let Some(id) = instance {
        task = task.agent_instance(id);
    }
    for (agent, id) in delegates.into_iter().flatten() {
        task = task.delegate_instance(agent, id);
    }
    task
}

pub(crate) fn with_limits(
    mut task: TaskRequest,
    skills: &Bound<'_, PyAny>,
    timeout: Option<&Bound<'_, PyAny>>,
    subtree_limits: Option<&Bound<'_, PyDict>>,
) -> PyResult<TaskRequest> {
    if let Some(timeout) = convert::opt_duration(timeout, "task_timeout")? {
        task = task.task_timeout(timeout);
    }
    if let Some(limits) = subtree_limits {
        for (agent, policy) in limits.copy()?.iter() {
            let policy = policy.cast::<super::PyCollaboration>()?;
            task = task.subtree_limits(
                convert::name(&agent, "subtree agent")?,
                policy.get().value.clone(),
            );
        }
    }
    Ok(task.skills(convert::strings(skills, "skills")?))
}

fn decision(
    request: &BackgroundRequest,
    value: &Bound<'_, PyAny>,
) -> PyResult<Option<BackgroundDecision>> {
    let py = value.py();
    if value.is_none() {
        return Ok(None);
    }
    let invalid = || {
        PyTypeError::new_err(
            "background_task_policy must return BackgroundStart for start, BackgroundAccess for controls, or None",
        )
    };
    let BackgroundAction::Start { instruction } = &request.action else {
        if !value.is_instance(&convert::record_class(py, "BackgroundAccess")?)? {
            return Err(invalid());
        }
        return Ok(Some(BackgroundDecision::Access(
            value.getattr("thread")?.extract::<String>()?.into(),
        )));
    };
    if !value.is_instance(&convert::record_class(py, "BackgroundStart")?)? {
        return Err(invalid());
    }
    let key = value.getattr("request_id")?.extract::<Option<String>>()?;
    let revised = value.getattr("instruction")?.extract::<Option<String>>()?;
    let mut task = TaskRequest::new(
        value.getattr("thread")?.extract::<String>()?,
        value.getattr("agent")?.extract::<String>()?,
        &request.requested_by,
        key.as_deref().unwrap_or(&request.request_id),
        revised.as_deref().unwrap_or(instruction),
    )
    .inherit_attachments(value.getattr("inherit_attachments")?.extract()?)
    .inherit_context(value.getattr("inherit_context")?.extract()?)
    .refuse_questions(value.getattr("refuse_questions")?.extract()?);
    if let Some(seq) = convert::numeric::<Option<u64>>(&value.getattr("reply_to")?)? {
        task = task.reply_to(seq);
    }
    // Policies may supply any Mapping, including immutable configuration views.
    let mapping = |name: &str| -> PyResult<Option<Bound<'_, PyDict>>> {
        let source = value.getattr(name)?;
        if source.is_none() {
            return Ok(None);
        }
        let entries = PyDict::new(py);
        entries.update(source.cast()?)?;
        Ok(Some(entries))
    };
    let task = with_instances(
        task,
        value.getattr("agent_instance")?.extract()?,
        mapping("delegate_instances")?
            .map(|entries| entries.extract())
            .transpose()?,
    );
    let limits = mapping("subtree_limits")?;
    Ok(Some(BackgroundDecision::start(with_limits(
        task,
        &value.getattr("skills")?,
        Some(&value.getattr("task_timeout")?),
        limits.as_ref(),
    )?)))
}

pub(crate) async fn authorize(
    hook: Hook,
    request: BackgroundRequest,
) -> Result<Option<BackgroundDecision>, ResolveError> {
    let request = Arc::new(request);
    let args = request.clone();
    bridge::call_python(
        &hook,
        move |py| PyTuple::new(py, [request_to_py(py, &args)?]),
        move |py, result| {
            result
                .and_then(|value| decision(&request, &value))
                .map_err(|e| ResolveError::new(errors::policy_error(py, &e)))
        },
    )
    .await
    .map_err(|error| ResolveError::new(error.message()))?
}
