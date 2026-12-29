//! Python bindings for `McpToolset` and the test-only `ScriptedToolset`.

use std::sync::Arc;

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use stonetread::mcp::{McpToolset, McpToolsetBuilder, McpToolsetConfig};
use stonetread::testing::ScriptedToolset;
use stonetread::{Toolset, ToolsetPolicy, ToolsetTool};

use crate::bridge::{Hook, type_name};
use crate::convert::{self, Record};
use crate::errors;
use crate::hooks;
use crate::tool::{PyToolConnection, PyToolTarget, declared_effect, sync_gate, toolset_gate};

/// `ToolsetTool`, with its hints (`ToolHints`).
pub(crate) fn toolset_tool_to_py<'py>(
    py: Python<'py>,
    tool: &ToolsetTool,
) -> PyResult<Bound<'py, PyAny>> {
    let hints = tool.hints();
    let hints = Record::new(py)
        .set("read_only", hints.read_only)?
        .set("destructive", hints.destructive)?
        .set("idempotent", hints.idempotent)?
        .set("open_world", hints.open_world)?
        .build("ToolHints")?;
    Record::new(py)
        .set("name", tool.name())?
        .set("description", tool.description())?
        .set("input_schema", convert::to_py(py, tool.input_schema())?)?
        .set("hints", hints)?
        .set("is_idempotent", tool.is_idempotent())?
        .set("effect", tool.declared_effect().as_str())?
        .build("ToolsetTool")
}

fn dict<'py>(obj: Option<&Bound<'py, PyAny>>, what: &str) -> PyResult<Option<Bound<'py, PyDict>>> {
    match obj.filter(|obj| !obj.is_none()) {
        None => Ok(None),
        Some(obj) => obj
            .cast::<PyDict>()
            .map(|d| Some(d.clone()))
            .map_err(|_| PyTypeError::new_err(format!("{what} is a dict, not {}", type_name(obj)))),
    }
}

fn parse<T: serde::de::DeserializeOwned>(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<T> {
    let value = convert::to_json(obj, name)?;
    serde_json::from_value(value)
        .map_err(|_| errors::invalid_argument(obj.py(), format!("invalid {name}")))
}

fn binding(
    account: Option<String>,
    owner: Option<&Bound<'_, PyAny>>,
    connection: Option<&PyToolConnection>,
) -> PyResult<(Option<String>, Option<stonetread::Author>)> {
    match connection {
        Some(_) if account.is_some() || owner.is_some() => Err(PyTypeError::new_err(
            "connection cannot replace account or account_owner",
        )),
        Some(c) => Ok((Some(c.0.id().into()), c.0.owner().cloned())),
        None => Ok((account, convert::opt_author(owner, "account_owner")?)),
    }
}

fn configured(
    py: Python<'_>,
    mut builder: McpToolsetBuilder,
    credentials: Option<&Bound<'_, PyAny>>,
    effects: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyMcpToolset> {
    if let Some(effects) = dict(effects, "effects")? {
        for (key, value) in effects.copy()?.iter() {
            builder = builder.effect(
                convert::name(&key, "a tool name")?,
                declared_effect(py, &convert::name(&value, "a tool effect")?)?,
            );
        }
    }
    if let Some(credentials) = credentials.filter(|c| !c.is_none()) {
        if !credentials.is_callable() {
            return Err(PyTypeError::new_err(format!(
                "credentials is a function (request) -> str or None, not {}",
                type_name(credentials)
            )));
        }
        builder = builder.credentials(hooks::credentials(Hook::new(credentials)?));
    }
    let toolset = builder.build().map_err(|error| errors::to_py(py, &error))?;
    Ok(PyMcpToolset {
        toolset: Arc::new(toolset),
    })
}

/// The tools of an MCP server reached over Streamable HTTP, as an agent's toolset. Its tools are
/// offered as `{name}__{tool}`. Without `gate`, every call asks for approval.
#[pyclass(frozen, module = "stonetread", name = "McpToolset")]
pub(crate) struct PyMcpToolset {
    pub(crate) toolset: Arc<McpToolset>,
}

#[pymethods]
impl PyMcpToolset {
    /// `credentials(request) -> str | None` gives the bearer token for each listing and call
    /// (`async def`, or a plain `def` run in a worker thread). `gate(tool, arguments, ctx) -> PermissionDecision` is a plain
    /// `def` called at once before each call; it must not wait on anything. Durations are seconds
    /// or a `timedelta`.
    #[new]
    #[pyo3(signature = (
        name, url, *, credentials=None, account=None, account_owner=None, connection=None, target=None, tools=None, gate=None, policy=None,
        idempotent=None, timeout=None, headers=None, client_info=None, effects=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        name: String,
        url: String,
        credentials: Option<&Bound<'_, PyAny>>,
        account: Option<String>,
        account_owner: Option<&Bound<'_, PyAny>>,
        connection: Option<&PyToolConnection>,
        target: Option<&PyToolTarget>,
        tools: Option<&Bound<'_, PyAny>>,
        gate: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
        idempotent: Option<&Bound<'_, PyAny>>,
        timeout: Option<&Bound<'_, PyAny>>,
        headers: Option<&Bound<'_, PyAny>>,
        client_info: Option<(String, String)>,
        effects: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let _tokio = crate::rt::handle()?.enter();
        let mut builder = McpToolset::http(name, url);
        if let Some((name, version)) = client_info {
            builder = builder.client_info(name, version);
        }
        if let Some(policy) = policy {
            builder = builder.policy(parse(policy, "toolset policy")?);
        }
        let (id, owner) = binding(account, account_owner, connection)?;
        if let Some(id) = id {
            builder = builder.account(id);
        }
        if let Some(owner) = owner {
            builder = builder.account_owner(owner);
        }
        if let Some(target) = target {
            builder = builder.target(target.0.clone());
        }
        if let Some(tools) = tools.filter(|t| !t.is_none()) {
            builder = builder.tools(convert::strings(tools, "tools")?);
        }
        if let Some(gate) = gate.filter(|g| !g.is_none()) {
            builder = builder.gate(toolset_gate(Arc::new(sync_gate(gate, "gate")?)));
        }
        if let Some(names) = idempotent.filter(|i| !i.is_none()) {
            builder = builder.idempotent(convert::strings(names, "idempotent")?);
        }
        if let Some(d) = convert::opt_duration(timeout, "timeout")? {
            builder = builder.timeout(d);
        }
        if let Some(headers) = dict(headers, "headers")? {
            for (key, value) in headers.copy()?.iter() {
                builder = builder.header(
                    convert::name(&key, "a header name")?,
                    convert::name(&value, "a header value")?,
                );
            }
        }
        configured(py, builder, credentials, effects)
    }

    /// Build from the non-secret JSON settings. Durations in data are milliseconds.
    #[staticmethod]
    #[pyo3(signature = (data, *, credentials=None, effects=None))]
    fn from_config(
        py: Python<'_>,
        data: &Bound<'_, PyAny>,
        credentials: Option<&Bound<'_, PyAny>>,
        effects: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let _tokio = crate::rt::handle()?.enter();
        let config: McpToolsetConfig = parse(data, "MCP toolset configuration")?;
        configured(py, McpToolset::from_config(config), credentials, effects)
    }

    /// The toolset's name: the prefix of its tools.
    #[getter]
    fn name(&self) -> &str {
        self.toolset.name()
    }

    /// The label of the account it acts on, or `None`.
    #[getter]
    fn account(&self) -> Option<&str> {
        self.toolset.account()
    }

    #[getter]
    fn connection(&self) -> Option<PyToolConnection> {
        stonetread::ToolConnection::new(
            self.toolset.account()?,
            self.toolset.account_owner().cloned(),
        )
        .ok()
        .map(PyToolConnection)
    }
    #[getter]
    fn target(&self) -> Option<PyToolTarget> {
        self.toolset.target().cloned().map(PyToolTarget)
    }

    /// The account's owner (only they may approve its calls by default), or `None`.
    #[getter]
    fn account_owner<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        convert::opt_author_to_py(py, self.toolset.account_owner())
    }

    fn __repr__(&self) -> String {
        format!("McpToolset({:?})", self.toolset.name())
    }
}

/// A toolset for tests: fixed tools, fixed results, the calls it received. Without `gate`,
/// every call asks for approval, as an `McpToolset`'s does.
#[pyclass(frozen, module = "stonetread", name = "ScriptedToolset")]
pub(crate) struct PyScriptedToolset {
    pub(crate) toolset: ScriptedToolset,
}

#[pymethods]
impl PyScriptedToolset {
    /// `tools` maps each bare tool name to its description; `results` maps a tool to what its
    /// calls return (a `str` as it is, anything else as JSON).
    #[new]
    #[pyo3(signature = (name, *, tools, results=None, account=None, account_owner=None, connection=None, target=None, gate=None, policy=None, idempotent=None, effects=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        name: String,
        tools: &Bound<'_, PyAny>,
        results: Option<&Bound<'_, PyAny>>,
        account: Option<String>,
        account_owner: Option<&Bound<'_, PyAny>>,
        connection: Option<&PyToolConnection>,
        target: Option<&PyToolTarget>,
        gate: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
        idempotent: Option<&Bound<'_, PyAny>>,
        effects: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut toolset = ScriptedToolset::new(name);
        if let Some(effects) = dict(effects, "effects")? {
            for (key, value) in effects.copy()?.iter() {
                toolset = toolset.effect(
                    convert::name(&key, "a tool name")?,
                    declared_effect(value.py(), &convert::name(&value, "a tool effect")?)?,
                );
            }
        }
        if let Some(policy) = policy {
            toolset = toolset.policy(parse::<ToolsetPolicy>(policy, "toolset policy")?);
        }
        let Some(tools) = dict(Some(tools), "tools")? else {
            return Err(PyTypeError::new_err(
                "tools is a dict of tool name to description",
            ));
        };
        for (tool, description) in tools.copy()?.iter() {
            toolset = toolset.tool(
                convert::name(&tool, "a tool name")?,
                convert::name(&description, "a tool's description")?,
            );
        }
        if let Some(results) = dict(results, "results")? {
            for (tool, value) in results.copy()?.iter() {
                let tool = convert::name(&tool, "a tool name")?;
                let value = convert::to_json(&value, &format!("results[{tool:?}]"))?;
                toolset = toolset.returns(tool, value);
            }
        }
        let (id, owner) = binding(account, account_owner, connection)?;
        if let Some(id) = id {
            toolset = toolset.account(id);
        }
        if let Some(owner) = owner {
            toolset = toolset.account_owner(owner);
        }
        if let Some(target) = target {
            toolset = toolset.target(target.0.clone());
        }
        if let Some(gate) = gate.filter(|g| !g.is_none()) {
            toolset = toolset.gate(toolset_gate(Arc::new(sync_gate(gate, "gate")?)));
        }
        if let Some(names) = idempotent.filter(|i| !i.is_none()) {
            toolset = toolset.idempotent(convert::strings(names, "idempotent")?);
        }
        toolset
            .check_policy()
            .map_err(|e| errors::to_py(tools.py(), &e))?;
        Ok(Self { toolset })
    }

    /// The toolset's name.
    #[getter]
    fn name(&self) -> &str {
        self.toolset.name()
    }

    /// The calls received, in order (`ToolsetCall`: the bare tool name and the arguments).
    #[getter]
    fn calls<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        crate::rt::check_process()?;
        for call in self.toolset.calls() {
            list.append(
                Record::new(py)
                    .set("tool", call.tool.as_str())?
                    .set("arguments", convert::to_py(py, &call.arguments)?)?
                    .build("ToolsetCall")?,
            )?;
        }
        Ok(list)
    }

    fn __repr__(&self) -> String {
        format!("ScriptedToolset({:?})", self.toolset.name())
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMcpToolset>()?;
    m.add_class::<PyScriptedToolset>()?;
    Ok(())
}
