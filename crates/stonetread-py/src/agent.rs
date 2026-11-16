//! `Agent`, `RecentRuns` and `Skill` (phase 9 brief 3.4, 3.9).

use std::path::PathBuf;

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};
use stonetread::{Agent, RecentRuns, Skill};

use crate::bridge::{Hook, type_name};
use crate::convert::{self, Record};
use crate::errors;
use crate::hooks::{ContextAdapter, skill_loader};
use crate::policy::{PyContextPolicy, PyModelParams, PyOutputSpeed};
use crate::tool;
use crate::toolset::{PyMcpToolset, PyScriptedToolset};

/// The summaries of finished runs in these threads, given to each run of the agent as hidden
/// messages (the engine's own context source).
#[pyclass(frozen, module = "stonetread", name = "RecentRuns")]
pub(crate) struct PyRecentRuns {
    threads: Vec<String>,
    limit: Option<u32>,
}

impl PyRecentRuns {
    fn source(&self) -> RecentRuns {
        let source = RecentRuns::in_threads(self.threads.clone());
        match self.limit {
            Some(limit) => source.limit(limit),
            None => source,
        }
    }
}

#[pymethods]
impl PyRecentRuns {
    #[new]
    #[pyo3(signature = (threads, limit=None))]
    fn new(threads: &Bound<'_, PyAny>, limit: Option<u32>) -> PyResult<Self> {
        Ok(Self {
            threads: convert::strings(threads, "threads")?,
            limit,
        })
    }

    fn __repr__(&self) -> String {
        match self.limit {
            Some(limit) => format!("RecentRuns(threads={:?}, limit={limit})", self.threads),
            None => format!("RecentRuns(threads={:?})", self.threads),
        }
    }
}

/// A skill: a body of instructions the model reads when it needs them (or always, when
/// preloaded).
#[pyclass(frozen, module = "stonetread", name = "Skill")]
pub(crate) struct PySkill {
    pub(crate) skill: Skill,
}

#[pymethods]
impl PySkill {
    /// A skill with its `body`, or with `load`, a function that fetches the body when the model
    /// reads it (an `async def`, a plain `def` run in a worker thread, or a `partial` of
    /// either). `preload=True` puts a short body in the instructions of every run.
    #[new]
    #[pyo3(signature = (name, description, body=None, *, preload=false, load=None))]
    fn new(
        name: String,
        description: String,
        body: Option<String>,
        preload: bool,
        load: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let load = load.filter(|load| !load.is_none());
        let mut skill = match (body, load) {
            (Some(body), None) => Skill::new(name, description, body),
            (None, Some(load)) => {
                if !load.is_callable() {
                    return Err(PyTypeError::new_err(format!(
                        "load is a function that returns the body, not {}",
                        type_name(load)
                    )));
                }
                Skill::lazy(name, description, skill_loader(Hook::new(load)?))
            }
            (Some(_), Some(_)) => {
                return Err(PyTypeError::new_err(
                    "a Skill takes a body or load=, not both",
                ));
            }
            (None, None) => {
                return Err(PyTypeError::new_err(
                    "a Skill needs its body, or load= to fetch it when the model reads it",
                ));
            }
        };
        if preload {
            skill = skill.preload();
        }
        Ok(Self { skill })
    }

    /// A skill from a directory with a `SKILL.md` (front matter `name` and `description`) and
    /// the files beside it. Reads the files with the GIL released.
    #[staticmethod]
    fn from_dir(py: Python<'_>, path: &Bound<'_, PyAny>) -> PyResult<Self> {
        let path: PathBuf = py
            .import("os")?
            .call_method1("fspath", (path,))?
            .extract()?;
        let skill = py
            .detach(|| Skill::from_dir(&path))
            .map_err(|error| errors::to_py(py, &error))?;
        Ok(Self { skill })
    }

    /// Its name.
    #[getter]
    fn name(&self) -> &str {
        self.skill.name()
    }

    /// What the model is told it is for.
    #[getter]
    fn description(&self) -> &str {
        self.skill.description()
    }

    /// The front matter's other keys, kept and not acted on.
    #[getter]
    fn front_matter<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        convert::map_to_py(py, self.skill.front_matter())
    }

    /// Whether its body is in the instructions of every run.
    #[getter]
    fn is_preloaded(&self) -> bool {
        self.skill.is_preloaded()
    }

    /// A fingerprint of its content (`None` for a skill whose body is loaded when read).
    #[getter]
    fn fingerprint(&self) -> Option<&str> {
        self.skill.fingerprint()
    }

    fn __repr__(&self) -> String {
        format!("Skill({:?})", self.skill.name())
    }
}

/// An agent: its key, its model, its instructions, its tools.
#[pyclass(frozen, module = "stonetread", name = "Agent")]
pub(crate) struct PyAgent {
    pub(crate) agent: Agent,
}

fn each<'py>(obj: Option<&Bound<'py, PyAny>>, what: &str) -> PyResult<Vec<Bound<'py, PyAny>>> {
    let Some(obj) = obj.filter(|obj| !obj.is_none()) else {
        return Ok(Vec::new());
    };
    if obj.is_instance_of::<PyString>() || obj.is_instance_of::<PyDict>() {
        return Err(PyTypeError::new_err(format!(
            "{what} is a list, not {}",
            type_name(obj)
        )));
    }
    let items = obj
        .try_iter()
        .map_err(|_| PyTypeError::new_err(format!("{what} is a list, not {}", type_name(obj))))?;
    items.collect()
}

#[pymethods]
impl PyAgent {
    /// An agent, checked by core at once (`InvalidIdError`, `InvalidArgumentError`).
    #[new]
    #[pyo3(signature = (
        key, *, name=None, model=None, params=None, instructions=None, tools=None, toolsets=None,
        skills=None, context_sources=None, context_policy=None, output_speed=None, max_steps=None,
        read_messages_while_running=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        key: String,
        name: Option<String>,
        model: Option<String>,
        params: Option<&PyModelParams>,
        instructions: Option<&Bound<'_, PyAny>>,
        tools: Option<&Bound<'_, PyAny>>,
        toolsets: Option<&Bound<'_, PyAny>>,
        skills: Option<&Bound<'_, PyAny>>,
        context_sources: Option<&Bound<'_, PyAny>>,
        context_policy: Option<&PyContextPolicy>,
        output_speed: Option<&PyOutputSpeed>,
        max_steps: Option<u32>,
        read_messages_while_running: Option<bool>,
    ) -> PyResult<Self> {
        let mut builder = Agent::builder(key);
        if let Some(name) = name {
            builder = builder.name(name);
        }
        if let Some(model) = model {
            builder = builder.model(model);
        }
        if let Some(params) = params {
            builder = builder.params(params.value.clone());
        }
        match instructions.filter(|i| !i.is_none()) {
            Some(text) if text.is_instance_of::<PyString>() => {
                builder = builder.instructions(text.extract::<String>()?);
            }
            other => {
                for item in each(other, "instructions")? {
                    if item.is_instance_of::<PyString>() {
                        builder = builder.instructions(item.extract::<String>()?);
                    } else {
                        builder = builder.instruction(convert::instruction_from_py(&item)?);
                    }
                }
            }
        }
        for item in each(tools, "tools")? {
            builder = builder.tool(tool::tool_from_py(&item)?);
        }
        for item in each(toolsets, "toolsets")? {
            if let Ok(toolset) = item.cast::<PyMcpToolset>() {
                builder = builder.toolset(toolset.get().toolset.clone());
            } else if let Ok(toolset) = item.cast::<PyScriptedToolset>() {
                builder = builder.toolset(toolset.get().toolset.clone());
            } else {
                return Err(PyTypeError::new_err(format!(
                    "toolsets= takes McpToolset and ScriptedToolset objects, not {}",
                    type_name(&item)
                )));
            }
        }
        for item in each(skills, "skills")? {
            let skill = item.cast::<PySkill>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "skills= takes Skill objects, not {}",
                    type_name(&item)
                ))
            })?;
            builder = builder.skill(skill.get().skill.clone());
        }
        for item in each(context_sources, "context_sources")? {
            if let Ok(recent) = item.cast::<PyRecentRuns>() {
                builder = builder.context_source(recent.get().source());
            } else {
                let hook = Hook::method_or_callable(&item, "before_run", "a context source")?;
                builder = builder.context_source(ContextAdapter { hook });
            }
        }
        if let Some(policy) = context_policy {
            builder = builder.context_policy(policy.value.clone());
        }
        if let Some(speed) = output_speed {
            builder = builder.output_speed(speed.value);
        }
        if let Some(steps) = max_steps {
            builder = builder.max_steps(steps);
        }
        if let Some(yes) = read_messages_while_running {
            builder = builder.read_messages_while_running(yes);
        }
        let agent = builder.build().map_err(|error| errors::to_py(py, &error))?;
        Ok(Self { agent })
    }

    /// The agent's key.
    #[getter]
    fn key(&self) -> &str {
        self.agent.key().as_str()
    }

    /// The name its messages carry.
    #[getter]
    fn name(&self) -> &str {
        self.agent.name()
    }

    /// The model, as `"model"` or `"provider:model"`.
    #[getter]
    fn model(&self) -> &str {
        self.agent.model()
    }

    /// The parameters sent with each request.
    #[getter]
    fn params(&self) -> PyModelParams {
        PyModelParams {
            value: self.agent.params().clone(),
        }
    }

    /// The layers of instructions, in order.
    #[getter]
    fn instructions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        for layer in self.agent.instructions() {
            list.append(
                Record::new(py)
                    .set("source", layer.source.as_str())?
                    .set("text", layer.text.as_str())?
                    .build("Instruction")?,
            )?;
        }
        Ok(list)
    }

    /// The names of its tools.
    #[getter]
    fn tools(&self) -> Vec<String> {
        self.agent
            .tools()
            .iter()
            .map(|t| t.name().to_owned())
            .collect()
    }

    /// The names of its skills.
    #[getter]
    fn skills(&self) -> Vec<String> {
        self.agent
            .skills()
            .iter()
            .map(|s| s.name().to_owned())
            .collect()
    }

    /// The names of its toolsets.
    #[getter]
    fn toolsets(&self) -> Vec<String> {
        self.agent
            .toolsets()
            .iter()
            .map(|t| t.name().to_owned())
            .collect()
    }

    /// Its own context policy, or `None` for the Runtime's.
    #[getter]
    fn context_policy(&self) -> Option<PyContextPolicy> {
        self.agent.context_policy().map(|policy| PyContextPolicy {
            value: policy.clone(),
        })
    }

    /// Its own output speed, or `None`.
    #[getter]
    fn output_speed(&self) -> Option<PyOutputSpeed> {
        self.agent
            .output_speed()
            .map(|value| PyOutputSpeed { value })
    }

    /// The most steps a run takes.
    #[getter]
    fn max_steps(&self) -> u32 {
        self.agent.max_steps()
    }

    /// Whether a run reads messages that arrive while it works.
    #[getter]
    fn read_messages_while_running(&self) -> bool {
        self.agent.read_messages_while_running()
    }

    fn __repr__(&self) -> String {
        format!(
            "Agent({:?}, model={:?})",
            self.agent.key().as_str(),
            self.agent.model()
        )
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyAgent>()?;
    m.add_class::<PyRecentRuns>()?;
    m.add_class::<PySkill>()?;
    Ok(())
}
