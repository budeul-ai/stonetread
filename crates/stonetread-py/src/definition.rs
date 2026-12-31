//! Python objects wrap the same validated Rust values used for execution.
use crate::{
    agent::{PyAgent, PyRecentRuns, PySkill, remote_toolset, skill_binding},
    bridge::{self, Hook},
    convert, errors,
    hooks::ContextAdapter,
    policy::PyModelParams,
    runtime::{Handed, NativeRuntime},
    tool::{PyTool, tool_from_py},
};
use pyo3::{
    exceptions::{PyTypeError, PyValueError},
    prelude::*,
    types::{PyDict, PyTuple},
};
use std::sync::Arc;
use stonetread::{
    AgentCatalog, AgentKey, AgentSpec, ResolveError, RunStart, Runtime, RuntimeBuilder,
    definition::{
        AgentDir, AgentLayer, AgentRead, AgentSource, AgentSpecError, AgentValidator, CandidateRef,
        CheckedAgent, RunDefinition, RunDefinitionRead, StoredAgent,
    },
};

mod stores;
pub(crate) use stores::PyAgents;

fn issues(py: Python<'_>, e: &AgentSpecError) -> PyErr {
    let make = || {
        py.import("stonetread._definitions")?
            .getattr("AgentSpecError")?
            .call1((e.to_string(), convert::serialized(py, &e.issues)?))
    };
    make().map_or_else(|e| e, PyErr::from_value)
}

#[pyclass(frozen, module = "stonetread", name = "AgentSpec")]
#[derive(Clone)]
pub(crate) struct PySpec(AgentSpec);

fn bytes(value: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(text) = value.extract::<String>() {
        return Ok(text.into_bytes());
    }
    value
        .cast::<pyo3::types::PyBytes>()
        .map(|v| v.as_bytes().to_vec())
        .map_err(|_| PyTypeError::new_err("expected str or bytes"))
}

#[pymethods]
impl PySpec {
    #[staticmethod]
    fn from_yaml(text: &Bound<'_, PyAny>) -> PyResult<Self> {
        AgentSpec::from_yaml(bytes(text)?)
            .map(Self)
            .map_err(|e| issues(text.py(), &e))
    }
    #[staticmethod]
    fn from_json(text: &Bound<'_, PyAny>) -> PyResult<Self> {
        AgentSpec::from_json(bytes(text)?)
            .map(Self)
            .map_err(|e| issues(text.py(), &e))
    }
    #[staticmethod]
    fn from_dict(value: &Bound<'_, PyDict>) -> PyResult<Self> {
        AgentSpec::from_value(convert::to_json(value, "agent")?)
            .map(Self)
            .map_err(|e| issues(value.py(), &e))
    }
    #[getter]
    fn key(&self) -> &str {
        self.0.key.as_str()
    }
    #[getter]
    fn background_agent(&self) -> Option<&str> {
        self.0.background_agent.as_ref().map(AgentKey::as_str)
    }
    #[getter]
    fn instructions(&self) -> &str {
        &self.0.instructions
    }
    #[getter]
    fn name(&self) -> Option<&str> {
        self.0.name.as_deref()
    }
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, &self.0)
    }
    /// Inspect the declared names and untrusted account selectors.
    fn declared_resources<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, &self.0.declared_resources())
    }
}

#[pyclass(frozen, module = "stonetread.definition", name = "StoredAgent")]
struct PyStored(StoredAgent);
#[pymethods]
impl PyStored {
    #[new]
    fn new(spec: &PySpec, revision: String) -> Self {
        Self(StoredAgent {
            spec: spec.0.clone(),
            revision,
        })
    }
    #[getter]
    fn spec(&self) -> PySpec {
        PySpec(self.0.spec.clone())
    }
    #[getter]
    fn revision(&self) -> &str {
        &self.0.revision
    }
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, &self.0)
    }
}
fn stored(py: Python<'_>, value: StoredAgent) -> PyResult<Bound<'_, PyAny>> {
    Ok(Bound::new(py, PyStored(value))?.into_any())
}
fn optional(py: Python<'_>, value: Option<StoredAgent>) -> PyResult<Bound<'_, PyAny>> {
    value.map_or_else(|| Ok(py.None().into_bound(py)), |row| stored(py, row))
}
#[pyclass(frozen, module = "stonetread.definition", name = "CheckedAgent")]
struct PyChecked(CheckedAgent);
#[pymethods]
impl PyChecked {
    #[getter]
    fn spec(&self) -> PySpec {
        PySpec(self.0.spec().clone())
    }
    /// Resources resolved during publication.
    fn resources<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, self.0.resources())
    }
    /// Default and skill-specific tools recorded by the publication validator.
    fn tool_requirements<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, self.0.tool_requirements())
    }
}

pub(crate) fn lookup_agent(py: Python<'_>, rt: Runtime, key: String) -> PyResult<Bound<'_, PyAny>> {
    errors::awaitable(
        py,
        async move { Ok(rt.lookup_agent(&key.into()).await) },
        |py, result| optional(py, result.map_err(|e| issues(py, &e))?),
    )
}

fn checked(
    py: Python<'_>,
    result: Result<CheckedAgent, AgentSpecError>,
) -> PyResult<Bound<'_, PyAny>> {
    let checked = result.map_err(|e| issues(py, &e))?;
    Ok(Bound::new(py, PyChecked(checked))?.into_any())
}

/// Validate drafts using the same definition settings as the execution worker.
#[pyclass(frozen, module = "stonetread.definition", name = "AgentValidator")]
pub(crate) struct PyValidator {
    validator: AgentValidator,
    // Preflight hooks belong to the validator. Live workers own their own hooks.
    hooks: Option<Handed>,
}

impl PyValidator {
    pub(crate) fn running(py: Python<'_>, rt: &Runtime) -> PyResult<Self> {
        let validator = rt.validator().map_err(|e| issues(py, &e))?;
        Ok(Self {
            validator,
            hooks: None,
        })
    }
}

#[pymethods]
impl PyValidator {
    /// Validate one draft. An explicit sequence supplies all direct dynamic delegates.
    #[pyo3(signature = (spec, *, candidates=None))]
    fn check<'py>(
        slf: Py<Self>,
        py: Python<'py>,
        spec: &PySpec,
        candidates: Option<Vec<Candidate>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let spec = spec.0.clone();
        // A preflight source runs on the caller's loop even after the
        // Runtime used to configure this validator has gone out of scope.
        let home = slf
            .get()
            .hooks
            .as_ref()
            .map(|_| bridge::HomeLoop::current(py).map(Arc::new))
            .transpose()?;
        errors::coroutine(
            py,
            async move {
                let validator = &slf.get().validator;
                let future = async {
                    match candidates {
                        Some(rows) => {
                            validator
                                .check_with_candidates(spec, candidate_refs(rows))
                                .await
                        }
                        None => validator.check(spec).await,
                    }
                };
                Ok(match home {
                    Some(home) => bridge::CALLER_LOOP.scope(home, future).await,
                    None => future.await,
                })
            },
            checked,
        )
    }

    fn __traverse__(&self, visit: pyo3::gc::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        if let Some(hooks) = &self.hooks {
            hooks.traverse(visit)?;
        }
        Ok(())
    }
}

pub(crate) fn preflight(
    py: Python<'_>,
    builder: RuntimeBuilder,
    handed: Handed,
) -> PyResult<Bound<'_, PyAny>> {
    errors::awaitable(
        py,
        async move {
            Ok(PyValidator {
                validator: builder.build_validator().await?,
                hooks: Some(handed),
            })
        },
        |py, validator| Ok(Bound::new(py, validator)?.into_any()),
    )
}

#[pyclass(frozen, module = "stonetread.definition", name = "AgentDir")]
struct PyDir(AgentDir);
#[pymethods]
impl PyDir {
    #[new]
    fn new(py: Python<'_>, path: std::path::PathBuf) -> PyResult<Self> {
        py.detach(|| AgentDir::open(path))
            .map(Self)
            .map_err(|e| issues(py, &e))
    }
    fn preloaded<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let list = pyo3::types::PyList::empty(py);
        for row in self.0.preloaded() {
            list.append(stored(py, row)?)?;
        }
        Ok(list.into_any())
    }
    fn get<'py>(&self, py: Python<'py>, key: String) -> PyResult<Bound<'py, PyAny>> {
        let dir = self.0.clone();
        errors::coroutine(
            py,
            async move {
                Ok(dir
                    .get(&key.into())
                    .await
                    .map_err(stonetread::Error::from)?)
            },
            optional,
        )
    }
    fn reload<'py>(
        &self,
        py: Python<'py>,
        runtime: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let rt = runtime
            .call_method0("_rt")?
            .cast::<NativeRuntime>()?
            .get()
            .rt(py)?;
        let dir = self.0.clone();
        errors::coroutine(
            py,
            async move { Ok(dir.reload(&rt).await) },
            |py, result| {
                result.map_err(|e| issues(py, &e))?;
                errors::none(py, ())
            },
        )
    }
}

struct Source {
    get: Hook,
    select: Option<Hook>,
}

#[derive(FromPyObject)]
struct Candidate {
    key: String,
    revision: String,
    description: Option<String>,
}

fn candidate_refs(rows: Vec<Candidate>) -> Vec<CandidateRef> {
    rows.into_iter()
        .map(|row| CandidateRef {
            key: row.key.into(),
            revision: row.revision,
            description: row.description,
        })
        .collect()
}

fn run_definition(value: &Bound<'_, PyAny>) -> PyResult<Option<RunDefinition>> {
    if value.is_none() {
        return Ok(None);
    }
    let agent = value.getattr("agent")?.cast::<PyStored>()?.get().0.clone();
    let candidates = value
        .getattr("candidates")?
        .extract::<Option<Vec<Candidate>>>()?
        .map(candidate_refs);
    Ok(Some(RunDefinition { agent, candidates }))
}
impl AgentSource for Source {
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        let Some(select) = &self.select else {
            return Box::pin(async move { Ok(self.get(start.agent()).await?.map(Into::into)) });
        };
        let start = start.clone();
        Box::pin(async move {
            bridge::call_python(
                select,
                move |py| PyTuple::new(py, [convert::run_start_to_py(py, &start)?]),
                |_, result| {
                    result
                        .and_then(|value| run_definition(&value))
                        .map_err(|_| ResolveError::new("invalid run definition"))
                },
            )
            .await
            .map_err(|e| ResolveError::new(e.message()))?
        })
    }

    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        let id = key.to_string();
        Box::pin(async move {
            bridge::call_python(
                &self.get,
                move |py| PyTuple::new(py, [id]),
                |_, result| {
                    let value = result.map_err(|_| ResolveError::new("agent lookup failed"))?;
                    if value.is_none() {
                        Ok(None)
                    } else {
                        Ok(Some(
                            value
                                .cast::<PyStored>()
                                .map_err(|_| {
                                    ResolveError::new("get must return StoredAgent or None")
                                })?
                                .get()
                                .0
                                .clone(),
                        ))
                    }
                },
            )
            .await
            .map_err(|e| ResolveError::new(e.message()))?
        })
    }
}

#[pyclass(frozen, module = "stonetread", name = "AgentCatalog")]
struct PyAgentCatalog(AgentCatalog);
#[pymethods]
impl PyAgentCatalog {
    #[new]
    #[allow(clippy::too_many_arguments)] // Keyword-only registrations mirror the public catalog builder.
    #[pyo3(signature=(*,tools=None,toolsets=None,skills=None,skill_only=None,models=None,toolset_providers=None,background_agents=None))]
    fn new(
        py: Python<'_>,
        tools: Option<&Bound<'_, PyAny>>,
        toolsets: Option<&Bound<'_, PyAny>>,
        skills: Option<&Bound<'_, PyAny>>,
        skill_only: Option<&Bound<'_, PyAny>>,
        models: Option<&Bound<'_, PyDict>>,
        toolset_providers: Option<&Bound<'_, PyDict>>,
        background_agents: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut catalog = AgentCatalog::builder();
        if let Some(agents) = background_agents {
            for key in convert::strings(agents, "background_agents")? {
                catalog = catalog.background_agent(key);
            }
        }
        if let Some(tools) = tools {
            for item in tools.try_iter()? {
                catalog = catalog.tool(tool_from_py(&item?)?);
            }
        }
        if let Some(names) = skill_only {
            for name in convert::strings(names, "skill_only")? {
                catalog = catalog.skill_only(name);
            }
        }
        if let Some(items) = skills {
            for item in items.try_iter()? {
                catalog = catalog.skill(skill_binding(&item?)?);
            }
        }
        if let Some(items) = toolsets {
            for item in items.try_iter()? {
                catalog = catalog.toolset(remote_toolset(&item?)?);
            }
        }
        if let Some(models) = models {
            for (key, value) in models.iter() {
                let (provider, name) = value.extract::<(String, String)>()?;
                catalog = catalog.model(key.extract::<String>()?, provider, name);
            }
        }
        if let Some(toolset_providers) = toolset_providers {
            for (name, f) in toolset_providers.iter() {
                if !f.is_callable() {
                    return Err(PyTypeError::new_err("toolset provider must be callable"));
                }
                let hook = Hook::new(&f)?;
                catalog = catalog.toolset_provider(name.extract::<String>()?, move |request| {
                    let hook = hook.clone();
                    async move {
                        bridge::call_python(
                            &hook,
                            move |py| {
                                let req = py
                                    .import("stonetread._definitions")?
                                    .getattr("ToolsetRequest")?
                                    .call1((
                                        convert::run_start_to_py(py, &request.start)?,
                                        request.name,
                                        request.account,
                                    ))?;
                                PyTuple::new(py, [req])
                            },
                            |_, value| {
                                let obj = value
                                    .map_err(|_| ResolveError::new("toolset provider failed"))?;
                                if obj.is_none() {
                                    Ok(None)
                                } else {
                                    remote_toolset(&obj).map(Some).map_err(|_| {
                                        ResolveError::new(
                                            "toolset provider returned an invalid toolset",
                                        )
                                    })
                                }
                            },
                        )
                        .await
                        .map_err(|e| ResolveError::new(e.message()))?
                    }
                });
            }
        }
        catalog.build().map(Self).map_err(|e| issues(py, &e))
    }
    /// Inspect typed registration metadata without calling a provider. Filter by caller before publishing.
    fn inventory<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, &self.0.inventory())
    }
    fn check<'py>(&self, py: Python<'py>, spec: &PySpec) -> PyResult<Bound<'py, PyAny>> {
        convert::serialized(py, &self.0.check(&spec.0).map_err(|e| issues(py, &e))?)
    }
    /// Resolve tool origins without activating skills or opening connections.
    fn tool_requirements<'py>(
        &self,
        py: Python<'py>,
        spec: &PySpec,
    ) -> PyResult<Bound<'py, PyAny>> {
        let plan = self
            .0
            .tool_requirements(&spec.0)
            .map_err(|e| issues(py, &e))?;
        convert::serialized(py, &plan)
    }
    #[pyo3(signature=(spec,start,layer=None))]
    fn assemble_for_resolver<'py>(
        &self,
        py: Python<'py>,
        spec: &PySpec,
        start: &Bound<'_, PyAny>,
        layer: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let run = convert::run_ref_from_py(start)?;
        let parent = start.getattr("subagent_parent")?;
        let parent = if parent.is_none() {
            None
        } else {
            let original = convert::run_ref_from_py(&parent.getattr("run")?)?;
            let context = match parent.getattr("context")?.extract::<String>()?.as_str() {
                "conversation" => stonetread::SubagentContext::Conversation,
                "task" => stonetread::SubagentContext::Task,
                _ => return Err(PyValueError::new_err("unknown subagent context")),
            };
            Some(stonetread::SubagentParent::new(
                original.scope,
                original.run_id,
                parent.getattr("tool_call_id")?.extract::<String>()?.into(),
                context,
            ))
        };
        let team = start.getattr("team")?;
        let team = if team.is_none() {
            None
        } else {
            Some(stonetread::task::TeamLink {
                thread: team.getattr("thread_id")?.extract::<String>()?.into(),
                root: team.getattr("root_id")?.extract()?,
                task: team.getattr("task_id")?.extract()?,
                instance: team.getattr("instance_id")?.extract()?,
            })
        };
        let who = start.getattr("requested_by")?;
        let start = RunStart::new(
            run.scope,
            run.run_id,
            start.getattr("agent")?.extract::<String>()?.into(),
            if who.is_none() {
                None
            } else {
                Some(convert::author(&who, "requested_by")?)
            },
            start.getattr("attempt")?.extract()?,
        )
        .with_subagent_parent(parent)
        .with_team(team)
        .with_restored_model(
            start
                .getattr("restored_model")?
                .extract::<Option<String>>()?
                .as_deref(),
        );
        let catalog = self.0.clone();
        let spec = spec.0.clone();
        let layer = layer.map(layer_from_py).transpose()?.unwrap_or_default();
        let home = Arc::new(bridge::HomeLoop::current(py)?);
        errors::coroutine(
            py,
            bridge::CALLER_LOOP.scope(home, async move {
                let builder = catalog
                    .assemble_for_resolver(&spec, &start)
                    .await
                    .map_err(stonetread::Error::from)?;
                Ok(layer.apply(builder).build()?)
            }),
            |py, agent| Ok(Bound::new(py, PyAgent { agent })?.into_any()),
        )
    }
}

fn layer_from_py(obj: &Bound<'_, PyAny>) -> PyResult<AgentLayer> {
    let mut layer = AgentLayer::new();
    for item in obj.getattr("instructions")?.try_iter()? {
        layer = layer.instruction(convert::instruction_from_py(&item?)?);
    }
    for item in obj.getattr("tools")?.try_iter()? {
        layer = layer.tool(tool_from_py(&item?)?);
    }
    for item in obj.getattr("toolsets")?.try_iter()? {
        layer = layer.toolset(remote_toolset(&item?)?);
    }
    for item in obj.getattr("skills")?.try_iter()? {
        layer = layer.skill(item?.cast::<PySkill>()?.get().skill.clone());
    }
    for item in obj.getattr("context_sources")?.try_iter()? {
        let item = item?;
        layer = if let Ok(r) = item.cast::<PyRecentRuns>() {
            layer.context_source(r.get().source())
        } else {
            layer.context_source(ContextAdapter {
                hook: Hook::method_or_callable(&item, "before_run", "context_source")?,
            })
        };
    }
    if let Some(key) = obj
        .getattr("background_agent")?
        .extract::<Option<String>>()?
    {
        layer = layer.background_agent(key);
    }
    if let Some(model) = obj.getattr("model")?.extract::<Option<String>>()? {
        layer = layer.model(model);
    }
    let params = obj.getattr("params")?;
    if !params.is_none() {
        layer = layer.params(params.cast::<PyModelParams>()?.get().value.clone());
    }
    Ok(layer)
}

pub(crate) fn bind(
    b: RuntimeBuilder,
    key: &str,
    value: &Bound<'_, PyAny>,
    handed: &mut Handed,
) -> PyResult<RuntimeBuilder> {
    Ok(match key {
        "catalog" => b.catalog(value.cast::<PyAgentCatalog>()?.get().0.clone()),
        "agent_source" => {
            if let Ok(dir) = value.cast::<PyDir>() {
                b.agent_source(dir.get().0.clone())
            } else if let Ok(store) = value.cast::<PyAgents>() {
                b.agent_source(store.get().clone())
            } else {
                b.agent_source(Source {
                    get: handed.hook(Hook::method_or_callable(value, "get", "agent_source")?),
                    select: value
                        .getattr_opt("get_for_run")?
                        .map(|f| Hook::new(&f).map(|hook| handed.hook(hook)))
                        .transpose()?,
                })
            }
        }
        "source_layer" => {
            let hook = handed.hook(Hook::new(value)?);
            b.source_layer(move |start, row| {
                let hook = hook.clone();
                async move {
                    bridge::call_python(
                        &hook,
                        move |py| {
                            PyTuple::new(
                                py,
                                [convert::run_start_to_py(py, &start)?, stored(py, row)?],
                            )
                        },
                        |_, result| {
                            result.and_then(|v| layer_from_py(&v)).map_err(|_| {
                                ResolveError::new(
                                    "source_layer failed or returned an invalid AgentLayer",
                                )
                            })
                        },
                    )
                    .await
                    .map_err(|e| ResolveError::new(e.message()))?
                }
            })
        }
        "agent_policy" => {
            let hook = handed.hook(Hook::new(value)?);
            b.agent_policy(move |start, resources| {
                let hook = hook.clone();
                async move {
                    bridge::call_python(
                        &hook,
                        move |py| {
                            PyTuple::new(
                                py,
                                [
                                    convert::run_start_to_py(py, &start)?,
                                    convert::serialized(py, &resources)?,
                                ],
                            )
                        },
                        |_, result| {
                            if result.and_then(|v| v.extract::<bool>()).unwrap_or(false) {
                                Ok(())
                            } else {
                                Err(ResolveError::new("agent access denied"))
                            }
                        },
                    )
                    .await
                    .map_err(|e| ResolveError::new(e.message()))?
                }
            })
        }
        _ => return Err(PyValueError::new_err("unknown agent option")),
    })
}

#[pyclass(frozen, module = "stonetread.a2ui", name = "UiCatalog")]
struct PyUi(stonetread::a2ui::UiCatalog);
#[pymethods]
impl PyUi {
    #[staticmethod]
    fn from_json(py: Python<'_>, text: &str) -> PyResult<Self> {
        stonetread::a2ui::UiCatalog::from_json(text)
            .map(Self)
            .map_err(|e| errors::to_py(py, &e))
    }
    #[staticmethod]
    #[pyo3(signature=(version="1.0"))]
    fn basic(py: Python<'_>, version: &str) -> PyResult<Self> {
        let v = stonetread::a2ui::A2uiVersion::from_number(version)
            .ok_or_else(|| PyValueError::new_err("unsupported A2UI version"))?;
        stonetread::a2ui::UiCatalog::basic(v)
            .map(Self)
            .map_err(|e| errors::to_py(py, &e))
    }
    fn keeping(&self, names: Vec<String>) -> Self {
        Self(self.0.clone().keeping(names))
    }
    #[getter]
    fn version(&self) -> &'static str {
        self.0.version().number()
    }
    fn to_json(&self) -> String {
        self.0.json()
    }
}
#[pyfunction]
fn render_tool(py: Python<'_>, catalog: &PyUi) -> PyResult<PyTool> {
    stonetread::a2ui::render_tool(catalog.0.clone())
        .map(PyTool::of)
        .map_err(|e| errors::to_py(py, &e))
}
#[pyfunction]
fn user_action<'py>(py: Python<'py>, request: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let value = convert::to_json(request, "request")?;
    let input = stonetread::agui::decode(value.to_string().as_bytes())
        .map_err(|e| errors::to_py(py, &e))?;
    convert::serialized(py, &stonetread::a2ui::user_action(&input))
}
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PySpec>()?;
    m.add_class::<PyStored>()?;
    m.add_class::<PyChecked>()?;
    m.add_class::<PyValidator>()?;
    m.add_class::<PyDir>()?;
    m.add_class::<PyAgents>()?;
    m.add_class::<PyAgentCatalog>()?;
    m.add_class::<PyUi>()?;
    m.add_function(wrap_pyfunction!(render_tool, m)?)?;
    m.add_function(wrap_pyfunction!(user_action, m)?)?;
    Ok(())
}
