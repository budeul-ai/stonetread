//! `Agent`, `RecentRuns` and `Skill`.

mod permissions;
use permissions::{PyPermissionInfo, PyRememberInfo};
use std::collections::BTreeMap;
use std::path::PathBuf;

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};
use std::sync::Arc;
use stonetread::{
    Agent, RecentRuns, Skill, SkillFile, SkillToolset, Subagent, SubagentContext, Toolset,
};

use crate::bridge::{Hook, type_name};
use crate::convert::{self, Record};
use crate::errors;
use crate::hooks::{ContextAdapter, skill_loader};
use crate::policy::{PyContextPolicy, PyModelParams, PyOutputSpeed};
use crate::tasks::PyCollaboration;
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
    pub(crate) fn source(&self) -> RecentRuns {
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
    fn new(
        threads: &Bound<'_, PyAny>,
        #[pyo3(from_py_with = crate::convert::numeric)] limit: Option<u32>,
    ) -> PyResult<Self> {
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

impl PySkill {
    fn with_access(mut skill: Skill, approval: Option<&tool::PyApproval>, pin: bool) -> Self {
        if let Some(policy) = approval {
            skill = skill.approval(policy.value.clone());
        }
        if pin {
            skill = skill.pin_content();
        }
        Self { skill }
    }
}

#[pymethods]
impl PySkill {
    /// A skill with its `body`, or with `load`, a function that fetches the body when the model
    /// reads it (an `async def`, a plain `def` run in a worker thread, or a `partial` of
    /// either). `preload=True` puts a short body in the instructions of every run.
    #[new]
    #[pyo3(signature = (name, description, body=None, *, preload=false, load=None, tools=None, approval=None, pin_content=false, revision=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        name: String,
        #[pyo3(from_py_with = convert::text_arg)] description: String,
        #[pyo3(from_py_with = convert::opt_string)] body: Option<String>,
        preload: bool,
        load: Option<&Bound<'_, PyAny>>,
        tools: Option<&Bound<'_, PyAny>>,
        approval: Option<&tool::PyApproval>,
        pin_content: bool,
        revision: Option<String>,
    ) -> PyResult<Self> {
        let load = load.filter(|load| !load.is_none());
        let names = each(tools, "tools")?
            .iter()
            .map(|item| convert::string(item, "skill tool name"))
            .collect::<PyResult<Vec<_>>>()?;
        let builder = Skill::builder(name)
            .description(description)
            .tool_refs(names);
        let mut skill = match (body, load) {
            (Some(body), None) => builder.body(body).build(),
            (None, Some(load)) => {
                if !load.is_callable() {
                    return Err(PyTypeError::new_err(format!(
                        "load is a function that returns the body, not {}",
                        type_name(load)
                    )));
                }
                builder.loader(skill_loader(Hook::new(load)?)).build()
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
        if let Some(revision) = revision {
            skill = skill.revision(revision);
        }
        Ok(Self::with_access(skill, approval, pin_content))
    }

    /// A skill from a directory with a `SKILL.md` (front matter `name` and `description`) and
    /// the files beside it. Reads the files with the GIL released.
    #[staticmethod]
    #[pyo3(signature = (path, *, approval=None, pin_content=false))]
    fn from_dir(
        py: Python<'_>,
        path: &Bound<'_, PyAny>,
        approval: Option<&tool::PyApproval>,
        pin_content: bool,
    ) -> PyResult<Self> {
        let path: PathBuf = py
            .import("os")?
            .call_method1("fspath", (path,))?
            .extract()?;
        let skill = py
            .detach(|| Skill::from_dir(&path))
            .map_err(|error| errors::to_py(py, &error))?;
        Ok(Self::with_access(skill, approval, pin_content))
    }

    /// Read a static `SKILL.md` and a mapping from relative file paths to UTF-8 text.
    #[staticmethod]
    #[pyo3(signature = (markdown, files=None, *, approval=None, pin_content=false))]
    fn from_document(
        py: Python<'_>,
        markdown: String,
        files: Option<BTreeMap<String, String>>,
        approval: Option<&tool::PyApproval>,
        pin_content: bool,
    ) -> PyResult<Self> {
        let skill = py
            .detach(|| {
                let files = files
                    .into_iter()
                    .flatten()
                    .map(|(path, text)| SkillFile { path, text });
                Skill::from_document(&markdown, files)
            })
            .map_err(|error| errors::to_py(py, &error))?;
        Ok(Self::with_access(skill, approval, pin_content))
    }

    /// Return the same skill under a different validated registration name.
    fn with_name(&self, py: Python<'_>, name: String) -> PyResult<Self> {
        let skill = self
            .skill
            .clone()
            .with_name(name)
            .map_err(|error| errors::to_py(py, &error))?;
        Ok(Self { skill })
    }

    #[getter]
    fn revision(&self) -> Option<&str> {
        self.skill.revision_id()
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

    /// The package's front matter beyond name and description.
    #[getter]
    fn front_matter<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        convert::map_to_py(py, self.skill.front_matter())
    }

    /// Model-facing names selected from the agent's skill tools.
    #[getter]
    fn tools(&self) -> Vec<String> {
        self.skill.tool_refs().to_vec()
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

/// Load SKILL.md packages directly beneath a directory in deterministic order.
#[pyfunction]
fn load_skills_from_dir(py: Python<'_>, path: &Bound<'_, PyAny>) -> PyResult<Vec<PySkill>> {
    let path: PathBuf = py
        .import("os")?
        .call_method1("fspath", (path,))?
        .extract()?;
    let skills = py
        .detach(|| stonetread::load_skills_from_dir(path))
        .map_err(|error| errors::to_py(py, &error))?;
    Ok(skills.into_iter().map(|skill| PySkill { skill }).collect())
}

pub(crate) fn remote_toolset(item: &Bound<'_, PyAny>) -> PyResult<Arc<dyn Toolset>> {
    if let Ok(toolset) = item.cast::<PyMcpToolset>() {
        Ok(toolset.get().toolset.clone())
    } else if let Ok(toolset) = item.cast::<PyScriptedToolset>() {
        Ok(Arc::new(toolset.get().toolset.clone()))
    } else {
        Err(PyTypeError::new_err(format!(
            "expected McpToolset or ScriptedToolset, got {}",
            type_name(item)
        )))
    }
}

/// Tools made available to a run after the associated skill is activated.
#[pyclass(frozen, module = "stonetread", name = "SkillToolset")]
pub(crate) struct PySkillToolset {
    pub(crate) binding: SkillToolset,
}

#[pymethods]
impl PySkillToolset {
    #[new]
    #[pyo3(signature = (skill, *, tools=None, toolsets=None))]
    fn new(
        skill: &PySkill,
        tools: Option<&Bound<'_, PyAny>>,
        toolsets: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut binding = SkillToolset::new(skill.skill.clone());
        for item in each(tools, "tools")? {
            binding = binding.tool(tool::tool_from_py(&item)?);
        }
        for item in each(toolsets, "toolsets")? {
            binding = binding.toolset(remote_toolset(&item)?);
        }
        Ok(Self { binding })
    }

    #[getter]
    fn skill(&self) -> PySkill {
        PySkill {
            skill: self.binding.skill().clone(),
        }
    }

    #[getter]
    fn tools(&self) -> Vec<String> {
        self.binding.tool_names().map(str::to_owned).collect()
    }

    #[getter]
    fn toolsets(&self) -> Vec<String> {
        self.binding.toolset_names().map(str::to_owned).collect()
    }
}

/// An agent the model can delegate to. The parent agent checks keys, descriptions and timeouts.
#[pyclass(frozen, module = "stonetread", eq, name = "Subagent")]
#[derive(PartialEq)]
pub(crate) struct PySubagent {
    value: Subagent,
}

#[pymethods]
impl PySubagent {
    #[new]
    #[pyo3(signature = (key, description, *, timeout=None, context="task", refuse_questions=false))]
    fn new(
        py: Python<'_>,
        key: String,
        #[pyo3(from_py_with = convert::text_arg)] description: String,
        timeout: Option<&Bound<'_, PyAny>>,
        context: &str,
        refuse_questions: bool,
    ) -> PyResult<Self> {
        let context = match context {
            "task" => SubagentContext::Task,
            "conversation" => SubagentContext::Conversation,
            _ => {
                return Err(errors::invalid_argument(
                    py,
                    "context must be 'task' or 'conversation'",
                ));
            }
        };
        let mut value = Subagent::new(key)
            .description(description)
            .context(context)
            .refuse_questions(refuse_questions);
        if let Some(duration) = convert::opt_duration(timeout, "timeout")? {
            value = value.timeout(duration);
        }
        Ok(Self { value })
    }

    #[getter]
    fn key(&self) -> &str {
        self.value.key.as_str()
    }

    #[getter]
    fn description(&self) -> &str {
        &self.value.description
    }

    #[getter]
    fn timeout(&self) -> Option<f64> {
        self.value.timeout.map(convert::secs)
    }

    #[getter]
    fn refuse_questions(&self) -> bool {
        self.value.refuse_questions
    }

    #[getter]
    fn context(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(convert::serialized(py, &self.value.context)?.unbind())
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
        key, *, name=None, model, params=None, instructions=None, tools=None, toolsets=None,
        skills=None, skill_tools=None, context_sources=None, context_policy=None, output_speed=None, max_steps=None,
        max_tool_calls=None, tool_call_limits=None,
        read_messages_while_running=None, subagents=None, collaboration=None, background_agent=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        key: String,
        #[pyo3(from_py_with = convert::opt_string)] name: Option<String>,
        model: String,
        params: Option<&PyModelParams>,
        instructions: Option<&Bound<'_, PyAny>>,
        tools: Option<&Bound<'_, PyAny>>,
        toolsets: Option<&Bound<'_, PyAny>>,
        skills: Option<&Bound<'_, PyAny>>,
        skill_tools: Option<&Bound<'_, PyAny>>,
        context_sources: Option<&Bound<'_, PyAny>>,
        context_policy: Option<&PyContextPolicy>,
        output_speed: Option<&PyOutputSpeed>,
        #[pyo3(from_py_with = crate::convert::numeric)] max_steps: Option<u32>,
        #[pyo3(from_py_with = convert::numeric)] max_tool_calls: Option<u32>,
        tool_call_limits: Option<&Bound<'_, PyDict>>,
        read_messages_while_running: Option<bool>,
        subagents: Option<&Bound<'_, PyAny>>,
        collaboration: Option<&PyCollaboration>,
        background_agent: Option<String>,
    ) -> PyResult<Self> {
        let mut builder = Agent::builder(key).model(model);
        if let Some(name) = name {
            builder = builder.name(name);
        }
        if let Some(params) = params {
            builder = builder.params(params.value.clone());
        }
        match instructions.filter(|i| !i.is_none()) {
            Some(text) if text.is_instance_of::<PyString>() => {
                builder = builder.instructions(convert::string(text, "instructions")?);
            }
            other => {
                for item in each(other, "instructions")? {
                    if item.is_instance_of::<PyString>() {
                        builder = builder.instructions(convert::string(&item, "instructions")?);
                    } else {
                        builder = builder.instruction(convert::instruction_from_py(&item)?);
                    }
                }
            }
        }
        for item in each(tools, "tools")? {
            builder = builder.tool(tool::tool_from_py(&item)?);
        }
        for item in each(skill_tools, "skill_tools")? {
            if item.is_instance_of::<PyMcpToolset>() || item.is_instance_of::<PyScriptedToolset>() {
                builder = builder.skill_toolset_source(remote_toolset(&item)?);
            } else {
                builder = builder.skill_tool(tool::tool_from_py(&item)?);
            }
        }
        for item in each(toolsets, "toolsets")? {
            if let Ok(binding) = item.cast::<PySkillToolset>() {
                builder = builder.skill_toolset(binding.get().binding.clone());
            } else {
                builder = builder.toolset(remote_toolset(&item)?);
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
        if let Some(target) = background_agent {
            builder = builder.background_agent(target);
        }
        if let Some(config) = collaboration {
            builder = builder.collaboration(config.value.clone());
        }
        for item in each(subagents, "subagents")? {
            let subagent = item.cast::<PySubagent>().map_err(|_| {
                PyTypeError::new_err(format!(
                    "subagents= takes Subagent objects, got {}",
                    type_name(&item)
                ))
            })?;
            builder = builder.subagent(subagent.get().value.clone());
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
        if let Some(count) = max_tool_calls {
            builder = builder.max_tool_calls(count);
        }
        if let Some(limits) = tool_call_limits {
            for (name, count) in limits.iter() {
                builder =
                    builder.tool_call_limit(name.extract::<String>()?, convert::numeric(&count)?);
            }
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

    /// Declared permissions without executing any tool or gate.
    fn permissions(&self) -> Vec<PyPermissionInfo> {
        self.agent
            .permissions()
            .into_iter()
            .map(PyPermissionInfo)
            .collect()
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

    /// The configured bindings. A run's visible tools depend on which skills it has activated.
    #[getter]
    fn skill_toolsets(&self) -> Vec<PySkillToolset> {
        self.agent
            .skill_toolsets()
            .iter()
            .cloned()
            .map(|binding| PySkillToolset { binding })
            .collect()
    }

    /// The agents this one may delegate to, in registration order.
    #[getter]
    fn subagents(&self) -> Vec<PySubagent> {
        self.agent
            .subagents()
            .iter()
            .cloned()
            .map(|value| PySubagent { value })
            .collect()
    }

    /// The registered lead for work launched from conversations.
    #[getter]
    fn background_agent(&self) -> Option<&str> {
        self.agent
            .background_agent()
            .map(stonetread::AgentKey::as_str)
    }

    /// Task tools and limits when enabled for this agent.
    #[getter]
    fn collaboration(&self) -> Option<PyCollaboration> {
        self.agent
            .collaboration()
            .cloned()
            .map(|value| PyCollaboration { value })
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

    #[getter]
    fn max_tool_calls(&self) -> Option<u32> {
        self.agent.max_tool_calls()
    }

    #[getter]
    fn tool_call_limits(&self) -> BTreeMap<String, u32> {
        self.agent.tool_call_limits().clone()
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
    m.add_class::<PyPermissionInfo>()?;
    m.add_class::<PyRememberInfo>()?;
    m.add_class::<PySubagent>()?;
    m.add_class::<PyRecentRuns>()?;
    m.add_class::<PySkill>()?;
    m.add_class::<PySkillToolset>()?;
    m.add_function(wrap_pyfunction!(load_skills_from_dir, m)?)?;
    Ok(())
}
