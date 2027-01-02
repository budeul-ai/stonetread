//! Data both ways: JSON values, durations, authors, the enum strings,
//! and the records the runtime hands out and takes in.

use std::fmt::Write;
use std::time::Duration;

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyModule, PyString, PyTuple, PyType};
use serde_json::{Map, Number, Value};
use stonetread::{
    Activity, Author, CallOrigin, ClientToolResult, ContextAddition, ExecutionScope, FinishedRun,
    Grant, Instruction, Message, Outcome, PendingQuestion, QuestionKind, RememberOffer, Role,
    RunId, RunRef, RunResult, RunStart, RunStatus, RunSummary, RunsOn, StoredMessage, ThreadId,
    ToolCall, Usage,
};

use crate::bridge::type_name;
use crate::errors;
use crate::files;

static RECORDS: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
static TIMEDELTA: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static AUTHOR: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static MAPPING: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static SEQUENCE: PyOnceLock<Py<PyType>> = PyOnceLock::new();

// ---- JSON ----

/// The deepest nesting of lists and dicts a value from Python may have: core's limit, which the
/// store keeps as well (MySQL refuses deeper documents).
const DEEPEST: usize = stonetread::limits::MAX_JSON_DEPTH;

/// A Python value as JSON: `None`, `bool`, `int` (as `i64`, or `u64` when it does not
/// fit), finite `float`, `str`, `list` and `tuple`, `dict` with `str` keys, nested at most
/// [`DEEPEST`] lists and dicts deep. Anything else, and a list or dict that contains itself, is a
/// `TypeError` naming where it is, from `root` (`arguments['to'][2]: set is not JSON`). The walk
/// runs no Python code (a `list` subclass's `__iter__`, a `str` subclass's `__repr__`), so the
/// value cannot change under it.
pub(crate) fn to_json(obj: &Bound<'_, PyAny>, root: &str) -> PyResult<Value> {
    walk_json(obj, root, false)
}

pub(crate) fn tool_result_json(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    walk_json(obj, "the result", true)
}

fn walk_json(obj: &Bound<'_, PyAny>, root: &str, result_types: bool) -> PyResult<Value> {
    Walk {
        root,
        result_types,
        steps: Vec::new(),
        open: Vec::new(),
    }
    .value(obj)
}

/// One step of the path from the root: an index of a list or tuple, or a key of a dict.
enum Step {
    Index(usize),
    Key(String),
}

/// Where a conversion to JSON is: the steps from its root, and the lists and dicts it is inside,
/// to find a value that contains itself. The path is written out only for an error.
struct Walk<'a, 'py> {
    root: &'a str,
    result_types: bool,
    steps: Vec<Step>,
    open: Vec<Bound<'py, PyAny>>,
}

impl<'py> Walk<'_, 'py> {
    /// The path in Python's own form: `the result[0]['to'][2]`.
    fn path(&self, py: Python<'py>) -> String {
        let mut path = self.root.to_owned();
        for step in &self.steps {
            match step {
                Step::Index(i) => {
                    let _ = write!(path, "[{i}]");
                }
                Step::Key(key) => {
                    // Python's quoting, as the developer wrote the key; the repr of a plain
                    // `str`, so that no `__repr__` of a subclass runs.
                    let shown = PyString::new(py, key)
                        .repr()
                        .map_or_else(|_| format!("{key:?}"), |shown| shown.to_string());
                    let _ = write!(path, "[{shown}]");
                }
            }
        }
        path
    }

    fn refuse(&self, py: Python<'py>, why: impl std::fmt::Display) -> PyErr {
        PyTypeError::new_err(format!("{}: {why}", self.path(py)))
    }

    /// Steps into a list, tuple or dict: refused when it is already open (it contains itself) or
    /// when it would be one deeper than [`DEEPEST`].
    fn enter(&mut self, obj: &Bound<'py, PyAny>) -> PyResult<()> {
        if self.open.iter().any(|open| open.is(obj)) {
            return Err(self.refuse(obj.py(), "the value contains itself, so it is not JSON"));
        }
        if self.open.len() == DEEPEST {
            return Err(self.refuse(
                obj.py(),
                format_args!(
                    "the value is nested deeper than {DEEPEST} lists and dicts, so it is not JSON"
                ),
            ));
        }
        self.open.push(obj.clone());
        Ok(())
    }

    fn items(
        &mut self,
        items: impl ExactSizeIterator<Item = Bound<'py, PyAny>>,
    ) -> PyResult<Value> {
        let mut array = Vec::with_capacity(items.len());
        for (i, item) in items.enumerate() {
            self.steps.push(Step::Index(i));
            array.push(self.value(&item)?);
            self.steps.pop();
        }
        self.open.pop();
        Ok(Value::Array(array))
    }

    fn object(&mut self, py: Python<'py>, dict: &Bound<'py, PyDict>) -> PyResult<Value> {
        let mut map = Map::new();
        for (key, value) in dict.copy()?.iter() {
            let Ok(key) = key.cast::<PyString>() else {
                return Err(self.refuse(
                    py,
                    format_args!("a key of a JSON object is a str, not {}", type_name(&key)),
                ));
            };
            let normalized = text(key)?;
            if map.contains_key(&normalized) {
                return Err(self.refuse(
                    py,
                    "two object keys become equal after replacing invalid Unicode",
                ));
            }
            self.steps.push(Step::Key(normalized));
            let value = self.value(&value)?;
            if let Some(Step::Key(key)) = self.steps.pop() {
                map.insert(key, value);
            }
        }
        self.open.pop();
        Ok(Value::Object(map))
    }

    fn value(&mut self, obj: &Bound<'py, PyAny>) -> PyResult<Value> {
        let py = obj.py();
        if obj.is_none() {
            return Ok(Value::Null);
        }
        if let Ok(flag) = obj.cast::<PyBool>() {
            return Ok(Value::Bool(flag.is_true()));
        }
        if obj.is_instance_of::<PyInt>() {
            if let Ok(n) = obj.extract::<i64>() {
                return Ok(Value::from(n));
            }
            if let Ok(n) = obj.extract::<u64>() {
                return Ok(Value::from(n));
            }
            return Err(self.refuse(py, "the integer does not fit in 64 bits, so it is not JSON"));
        }
        if let Ok(float) = obj.cast::<PyFloat>() {
            let n = float.value();
            return Number::from_f64(n).map(Value::Number).ok_or_else(|| {
                // `nan`, `inf`: the repr of a plain float, as Python writes it.
                let shown = PyFloat::new(py, n)
                    .repr()
                    .map_or_else(|_| n.to_string(), |shown| shown.to_string());
                self.refuse(
                    py,
                    format_args!("{shown} is not JSON (only finite numbers are)"),
                )
            });
        }
        if let Ok(text) = obj.cast::<PyString>() {
            return Ok(Value::String(self::text(text)?));
        }
        // A shallow snapshot holds the child references while recursion runs outside the
        // container's lock. Track the original container's identity for cycle detection.
        if let Ok(list) = obj.cast::<PyList>() {
            self.enter(obj)?;
            return self.items(list.to_tuple().iter());
        }
        if let Ok(tuple) = obj.cast::<PyTuple>() {
            self.enter(obj)?;
            return self.items(tuple.iter());
        }
        if let Ok(dict) = obj.cast::<PyDict>() {
            self.enter(obj)?;
            return self.object(py, dict);
        }
        // Public JSON arguments accept collections.abc Mapping and Sequence as
        // their stubs declare. Keep the original on the cycle stack while taking
        // a shallow, owned snapshot for recursive conversion.
        let container = if obj.is_instance(MAPPING.import(py, "collections.abc", "Mapping")?)? {
            Some(py.get_type::<PyDict>())
        } else if !obj.is_instance_of::<pyo3::types::PyBytes>()
            && !obj.is_instance_of::<pyo3::types::PyByteArray>()
            && !obj.is_instance_of::<pyo3::types::PyMemoryView>()
            && obj.is_instance(SEQUENCE.import(py, "collections.abc", "Sequence")?)?
        {
            Some(py.get_type::<PyTuple>())
        } else {
            None
        };
        if let Some(container) = container {
            let snapshot = container.call1((obj,))?;
            self.enter(obj)?;
            // Count one container, not both the input and its normalized view.
            let normalized = if let Ok(tuple) = snapshot.cast::<PyTuple>() {
                self.items(tuple.iter())?
            } else {
                self.object(py, snapshot.cast::<PyDict>()?)?
            };
            return Ok(normalized);
        }
        if self.result_types {
            static TO_JSON: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
            self.enter(obj)?;
            let converted = TO_JSON
                .import(py, "stonetread._tool_result", "json_value")?
                .call1((obj,))
                .map_err(|error| self.refuse(py, error.value(py)))?;
            let value = self.value(&converted)?;
            self.open.pop();
            return Ok(value);
        }
        Err(self.refuse(py, format_args!("{} is not JSON", type_name(obj))))
    }
}

/// Preserve Unicode scalar values and replace each lone surrogate by U+FFFD.
pub(crate) fn text(obj: &Bound<'_, PyString>) -> PyResult<String> {
    if let Ok(text) = obj.to_str() {
        return Ok(text.to_owned());
    }
    // UTF-32 with surrogatepass preserves each original code point, including lone surrogates.
    let bytes = obj
        .py()
        .get_type::<PyString>()
        .call_method1("encode", (obj, "utf-32-le", "surrogatepass"))?;
    let (points, _) = bytes
        .cast::<pyo3::types::PyBytes>()?
        .as_bytes()
        .as_chunks::<4>();
    Ok(points
        .iter()
        .map(|point| {
            char::from_u32(u32::from_le_bytes(*point)).unwrap_or(char::REPLACEMENT_CHARACTER)
        })
        .collect())
}

pub(crate) fn to_json_object(obj: &Bound<'_, PyAny>, root: &str) -> PyResult<Map<String, Value>> {
    match to_json(obj, root)? {
        Value::Object(map) => Ok(map),
        _ => Err(PyTypeError::new_err(format!(
            "{root} is a dict, not {}",
            type_name(obj)
        ))),
    }
}

/// The deepest JSON value handed to Python: `serde_json`'s parser reads at most 128 levels, so
/// nothing a store, a model or an MCP server gives is deeper. A deeper value (built in Rust) is a
/// `TypeError` instead of a walk without end.
const DEEPEST_TO_PYTHON: usize = 128;

/// JSON as Python values: numbers as `int` when they are integers, else `float`.
pub(crate) fn to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    py_at(py, value, 0)
}

/// A JSON object as a `dict`.
pub(crate) fn map_to_py<'py>(
    py: Python<'py>,
    map: &Map<String, Value>,
) -> PyResult<Bound<'py, PyDict>> {
    dict_at(py, map, 0)
}

fn py_at<'py>(py: Python<'py>, value: &Value, depth: usize) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Bool(b) => b.into_bound_py_any(py)?,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into_bound_py_any(py)?
            } else if let Some(u) = n.as_u64() {
                u.into_bound_py_any(py)?
            } else {
                n.as_f64().unwrap_or(f64::NAN).into_bound_py_any(py)?
            }
        }
        Value::String(s) => s.into_bound_py_any(py)?,
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(py_at(py, item, deeper(depth)?)?)?;
            }
            list.into_any()
        }
        Value::Object(map) => dict_at(py, map, depth)?.into_any(),
    })
}

fn dict_at<'py>(
    py: Python<'py>,
    map: &Map<String, Value>,
    depth: usize,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for (key, value) in map {
        dict.set_item(key, py_at(py, value, deeper(depth)?)?)?;
    }
    Ok(dict)
}

fn deeper(depth: usize) -> PyResult<usize> {
    if depth < DEEPEST_TO_PYTHON {
        Ok(depth + 1)
    } else {
        Err(PyTypeError::new_err(format!(
            "a JSON value nested deeper than {DEEPEST_TO_PYTHON} arrays and objects is not \
             handed to Python"
        )))
    }
}

/// A `Serialize` value as Python, through `serde_json::Value` (no JSON text on the way).
pub(crate) fn serialized<'py>(
    py: Python<'py>,
    value: &impl serde::Serialize,
) -> PyResult<Bound<'py, PyAny>> {
    let value = serde_json::to_value(value)
        .map_err(|error| errors::to_py(py, &stonetread::Error::internal(error.to_string())))?;
    to_py(py, &value)
}

/// `PyO3` follows Python's bool-is-an-int convention. Public numeric settings
/// require an actual number, so that e.g. True cannot silently select one step.
pub(crate) fn numeric<'a, 'py, T>(value: &'a Bound<'py, PyAny>) -> PyResult<T>
where
    T: FromPyObject<'a, 'py>,
    T::Error: Into<PyErr>,
{
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err("a boolean is not a numeric setting"));
    }
    value.extract().map_err(Into::into)
}

// ---- durations ----

/// A duration from `int` or `float` seconds or a `datetime.timedelta`, finite and at least 0.
/// Negative or not finite: `InvalidArgumentError`; another type: `TypeError`. `what` names the
/// parameter.
pub(crate) fn duration(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Duration> {
    let py = obj.py();
    let timedelta = TIMEDELTA.import(py, "datetime", "timedelta")?;
    let secs: f64 = if obj.is_instance(timedelta)? {
        obj.call_method0("total_seconds")?.extract()?
    } else if (obj.is_instance_of::<PyInt>() && !obj.is_instance_of::<PyBool>())
        || obj.is_instance_of::<PyFloat>()
    {
        obj.extract().map_err(|_| {
            errors::invalid_argument(py, format!("{what}: the number of seconds is too large"))
        })?
    } else {
        return Err(PyTypeError::new_err(format!(
            "{what} is a number of seconds (int or float) or a datetime.timedelta, not {}",
            type_name(obj)
        )));
    };
    if !secs.is_finite() || secs < 0.0 {
        return Err(errors::invalid_argument(
            py,
            format!("{what} must be a finite number of seconds, at least 0, not {secs}"),
        ));
    }
    Duration::try_from_secs_f64(secs)
        .map_err(|error| errors::invalid_argument(py, format!("{what}: {error}")))
}

/// An optional duration: `None` stays `None`.
pub(crate) fn opt_duration(
    obj: Option<&Bound<'_, PyAny>>,
    what: &str,
) -> PyResult<Option<Duration>> {
    match obj {
        Some(obj) if !obj.is_none() => duration(obj, what).map(Some),
        _ => Ok(None),
    }
}

/// A duration handed out: `float` seconds.
pub(crate) fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

// ---- authors ----

/// An author from a `str`, or a `stonetread.Author` (a `str` subclass) with its name.
pub(crate) fn author(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Author> {
    let Ok(id) = obj.cast::<PyString>() else {
        return Err(PyTypeError::new_err(format!(
            "{what} is an author: a str such as \"user:1\" or a stonetread.Author, not {}",
            type_name(obj)
        )));
    };
    let author = Author::new(text(id)?);
    let class = AUTHOR.import(obj.py(), "stonetread._records", "Author")?;
    if obj.is_instance(class)?
        && let Some(name) = opt_string(&obj.getattr("name")?)?
    {
        return Ok(author.name(name));
    }
    Ok(author)
}

/// An optional author: `None` stays `None`.
pub(crate) fn opt_author(obj: Option<&Bound<'_, PyAny>>, what: &str) -> PyResult<Option<Author>> {
    match obj {
        Some(obj) if !obj.is_none() => author(obj, what).map(Some),
        _ => Ok(None),
    }
}

/// An author handed out: `stonetread.Author(id, name)`.
pub(crate) fn author_to_py<'py>(py: Python<'py>, author: &Author) -> PyResult<Bound<'py, PyAny>> {
    AUTHOR
        .import(py, "stonetread._records", "Author")?
        .call1((author.id(), author.display_name()))
}

/// An optional author handed out.
pub(crate) fn opt_author_to_py<'py>(
    py: Python<'py>,
    author: Option<&Author>,
) -> PyResult<Bound<'py, PyAny>> {
    match author {
        Some(author) => author_to_py(py, author),
        None => Ok(py.None().into_bound(py)),
    }
}

// ---- the enum strings ----

/// One of the lowercase strings an enum reads back as; another string is `InvalidArgumentError`.
pub(crate) fn choice<'a, T: Copy>(
    py: Python<'_>,
    what: &str,
    value: &str,
    options: &'a [(&'a str, T)],
) -> PyResult<T> {
    options
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, option)| *option)
        .ok_or_else(|| {
            let names: Vec<String> = options
                .iter()
                .map(|(name, _)| format!("{name:?}"))
                .collect();
            errors::invalid_argument(
                py,
                format!("{what} is one of {}, not {value:?}", names.join(", ")),
            )
        })
}

pub(crate) const ROLES: &[(&str, Role)] = &[
    ("system", Role::System),
    ("developer", Role::Developer),
    ("user", Role::User),
    ("assistant", Role::Assistant),
    ("tool", Role::Tool),
    ("reasoning", Role::Reasoning),
    ("activity", Role::Activity),
];

const RUNS_ON: &[(&str, RunsOn)] = &[
    ("server", RunsOn::Server),
    ("client", RunsOn::Client),
    ("toolset", RunsOn::Toolset),
];

/// A run status as its string.
pub(crate) fn run_status(status: RunStatus) -> &'static str {
    status.as_str()
}

/// A question kind as its string.
pub(crate) fn question_kind(kind: QuestionKind) -> &'static str {
    kind.as_str()
}

// ---- records ----

/// The record class `name` of `stonetread._records`, called with keyword arguments.
pub(crate) struct Record<'py> {
    py: Python<'py>,
    kwargs: Bound<'py, PyDict>,
}

impl<'py> Record<'py> {
    pub(crate) fn new(py: Python<'py>) -> Self {
        Self {
            py,
            kwargs: PyDict::new(py),
        }
    }

    /// One field.
    pub(crate) fn set(self, name: &str, value: impl IntoPyObject<'py>) -> PyResult<Self> {
        self.kwargs
            .set_item(name, value.into_bound_py_any(self.py)?)?;
        Ok(self)
    }

    fn run_scope(self, scope: &ExecutionScope, run: &RunId) -> PyResult<Self> {
        self.set("thread_id", conversation_id(scope))?.set(
            "root_run_id",
            scope
                .standalone_root()
                .filter(|root| *root != run)
                .map(RunId::as_str),
        )
    }

    /// The record.
    pub(crate) fn build(self, class: &str) -> PyResult<Bound<'py, PyAny>> {
        record_class(self.py, class)?.call((), Some(&self.kwargs))
    }
}

pub(crate) fn conversation_id(scope: &ExecutionScope) -> Option<&str> {
    scope.conversation_id().map(ThreadId::as_str)
}

/// A record class of `stonetread._records` (the module is looked up once).
pub(crate) fn record_class<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    let module =
        RECORDS.get_or_try_init(py, || py.import("stonetread._records").map(Bound::unbind))?;
    module.bind(py).getattr(name)
}

fn list<'py, T>(
    py: Python<'py>,
    items: impl IntoIterator<Item = T>,
    each: impl Fn(Python<'py>, T) -> PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    for item in items {
        list.append(each(py, item)?)?;
    }
    Ok(list)
}

/// `ToolCall`.
pub(crate) fn tool_call_to_py<'py>(
    py: Python<'py>,
    call: &ToolCall,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("id", call.id.as_str())?
        .set("name", call.name.as_str())?
        .set("arguments", call.arguments.as_str())?
        .set("runs_on", call.runs_on.as_str())?
        .set("toolset", call.toolset.as_deref())?
        .set("account", call.account.as_deref())?
        .set("target", call.target.clone().map(crate::tool::PyToolTarget))?
        .set(
            "account_owner",
            opt_author_to_py(py, call.account_owner.as_ref())?,
        )?
        .build("ToolCall")
}

fn message_fields<'py>(py: Python<'py>, message: &Message) -> PyResult<Record<'py>> {
    let activity = match &message.activity {
        Some(activity) => Record::new(py)
            .set("kind", activity.kind.as_str())?
            .set("content", map_to_py(py, &activity.content)?)?
            .build("Activity")?,
        None => py.None().into_bound(py),
    };
    Record::new(py)
        .set("id", message.id.as_str())?
        .set("role", message.role.as_str())?
        .set("author", opt_author_to_py(py, message.author.as_ref())?)?
        .set("content", message.content.as_str())?
        .set("parts", files::parts_to_py(py, &message.parts)?)?
        .set(
            "deliverables",
            files::files_to_py(py, &message.deliverables)?,
        )?
        .set(
            "tool_calls",
            list(py, &message.tool_calls, tool_call_to_py)?,
        )?
        .set(
            "tool_call_id",
            message
                .tool_call_id
                .as_ref()
                .map(stonetread::ToolCallId::as_str),
        )?
        .set("activity", activity)?
        .set("in_context", message.in_context)?
        .set("visible", message.visible)?
        .set(
            "for_agent",
            message.for_agent.as_ref().map(stonetread::AgentKey::as_str),
        )?
        .set(
            "allowed_by",
            message.allowed_by.map(stonetread::AllowedBy::as_str),
        )?
        .set(
            "approved_by",
            opt_author_to_py(py, message.approved_by.as_ref())?,
        )?
        .set("incomplete", message.incomplete)?
        .set(
            "question_id",
            message
                .question_id
                .as_ref()
                .map(stonetread::QuestionId::as_str),
        )?
        .set("metadata", map_to_py(py, &message.metadata)?)
}

/// `Message`.
pub(crate) fn message_to_py<'py>(
    py: Python<'py>,
    message: &Message,
) -> PyResult<Bound<'py, PyAny>> {
    message_fields(py, message)?.build("Message")
}

/// `StoredMessage`.
pub(crate) fn stored_message_to_py<'py>(
    py: Python<'py>,
    stored: &StoredMessage,
) -> PyResult<Bound<'py, PyAny>> {
    message_fields(py, &stored.message)?
        .set("seq", stored.seq)?
        .set(
            "run_id",
            stored.run_id.as_ref().map(stonetread::RunId::as_str),
        )?
        .set("created_at", stored.created_at)?
        .build("StoredMessage")
}

/// A list of `Message`s.
pub(crate) fn messages_to_py<'py>(
    py: Python<'py>,
    messages: &[Message],
) -> PyResult<Bound<'py, PyList>> {
    list(py, messages, message_to_py)
}

/// `RememberOffer`.
fn remember_offer_to_py<'py>(
    py: Python<'py>,
    offer: &RememberOffer,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("key", offer.key.as_str())?
        .set("any_requester", offer.any_requester)?
        .set("upto", <&'static str>::from(offer.upto))?
        .set("expires_in", offer.expires_in.map(secs))?
        .build("RememberOffer")
}

/// The runtime owns the path. Its Python representation is a tuple.
pub(crate) fn origin_to_py<'py>(
    py: Python<'py>,
    origin: &CallOrigin,
) -> PyResult<Bound<'py, PyAny>> {
    let path = origin.path.iter().map(stonetread::AgentKey::as_str);
    Record::new(py)
        .set("thread_id", origin.thread.as_ref().map(ThreadId::as_str))?
        .set("task_id", origin.task.as_deref())?
        .set(
            "subagent_run_id",
            origin.subagent.as_ref().map(RunId::as_str),
        )?
        .set("path", PyTuple::new(py, path)?)?
        .build("CallOrigin")
}

/// `PendingQuestion`.
pub(crate) fn pending_question_to_py<'py>(
    py: Python<'py>,
    question: &PendingQuestion,
) -> PyResult<Bound<'py, PyAny>> {
    let remember = match &question.remember {
        Some(offer) => remember_offer_to_py(py, offer)?,
        None => py.None().into_bound(py),
    };
    let response_schema = match &question.response_schema {
        Some(schema) => to_py(py, schema)?,
        None => py.None().into_bound(py),
    };
    Record::new(py)
        .set("id", question.id.as_str())?
        .set("kind", question_kind(question.kind))?
        .set("_run", run_ref_to_py(py, &question.run_ref())?)?
        .set("created_at", question.created_at)?
        .set(
            "agent_instance",
            question
                .agent_instance
                .as_ref()
                .map(stonetread::AgentInstanceId::as_str),
        )?
        .set("origin", origin_to_py(py, &question.origin)?)?
        .set("blocking", question.blocking)?
        .set("gates_call", question.gates_call)?
        .set("agent", question.agent.as_str())?
        .set("run_id", question.run_id.as_str())?
        .set(
            "requested_by",
            opt_author_to_py(py, question.requested_by.as_ref())?,
        )?
        .set("message", question.message.as_str())?
        .set("choices", PyTuple::new(py, &question.choices)?)?
        .set("response_schema", response_schema)?
        .set("tool", question.tool.as_deref())?
        .set("arguments", question.arguments.as_deref())?
        .set(
            "tool_call_id",
            question
                .tool_call_id
                .as_ref()
                .map(stonetread::ToolCallId::as_str),
        )?
        .set("toolset", question.toolset.as_deref())?
        .set("account", question.account.as_deref())?
        .set(
            "target",
            question.target.clone().map(crate::tool::PyToolTarget),
        )?
        .set(
            "account_owner",
            opt_author_to_py(py, question.account_owner.as_ref())?,
        )?
        .set("remember", remember)?
        .set("expires_at", question.expires_at)?
        .build("PendingQuestion")
}

/// A list of `PendingQuestion`s.
pub(crate) fn pending_questions_to_py<'py>(
    py: Python<'py>,
    questions: &[PendingQuestion],
) -> PyResult<Bound<'py, PyList>> {
    list(py, questions, pending_question_to_py)
}

/// `Usage`.
pub(crate) fn usage_to_py<'py>(py: Python<'py>, usage: &Usage) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("input_tokens", usage.input_tokens)?
        .set("output_tokens", usage.output_tokens)?
        .set("reasoning_tokens", usage.reasoning_tokens)?
        .set("cached_tokens", usage.cached_tokens)?
        .set("source", serialized(py, &usage.source)?)?
        .set("cache_read_tokens", usage.cache_read())?
        .set("cache_write_tokens", usage.cache_write())?
        .set("uncached_input_tokens", usage.uncached_input())?
        .set(
            "cache_writes_by_ttl",
            PyTuple::new(py, usage.cache_writes.by_ttl().collect::<Vec<_>>())?,
        )?
        .build("Usage")
}

/// Requester-scoped accounting, kept separate from private task snapshots.
fn run_usage_to_py(py: Python<'_>, run: stonetread::RunUsage) -> PyResult<Bound<'_, PyAny>> {
    let usage = run.usage.as_ref().map(|u| usage_to_py(py, u)).transpose()?;
    Record::new(py)
        .set("run_id", run.run_id.as_str())?
        .set("agent", run.agent.as_str())?
        .set("status", run.status.as_str())?
        .set("kind", serialized(py, &run.kind)?)?
        .set("task_id", run.task_id)?
        .set(
            "parent_run_id",
            run.parent_run_id.as_ref().map(RunId::as_str),
        )?
        .set("steps", run.steps)?
        .set("usage", usage)?
        .build("RunUsage")
}

pub(crate) fn task_usage_to_py(
    py: Python<'_>,
    task: stonetread::TaskUsage,
) -> PyResult<Bound<'_, PyAny>> {
    Record::new(py)
        .set("task_id", task.task_id)?
        .set("root_id", task.root_id)?
        .set("parent_id", task.parent_id)?
        .set("instance_id", task.instance_id)?
        .set("agent", task.agent.as_str())?
        .set("status", serialized(py, &task.status)?)?
        .set("usage", usage_to_py(py, &task.usage)?)?
        .set("subtree_usage", usage_to_py(py, &task.subtree_usage)?)?
        .set(
            "run_ids",
            PyTuple::new(py, task.run_ids.iter().map(RunId::as_str))?,
        )?
        .build("TaskUsage")
}

pub(crate) fn thread_usage_to_py(
    py: Python<'_>,
    view: stonetread::ThreadUsage,
) -> PyResult<Bound<'_, PyAny>> {
    Record::new(py)
        .set("thread_id", view.thread_id.as_str())?
        .set("usage", usage_to_py(py, &view.usage)?)?
        .set("active", view.active)?
        .set("runs", list(py, view.runs, run_usage_to_py)?.to_tuple())?
        .set("tasks", list(py, view.tasks, task_usage_to_py)?.to_tuple())?
        .build("ThreadUsage")
}

/// `RunSummary`.
pub(crate) fn run_summary_to_py<'py>(
    py: Python<'py>,
    summary: &RunSummary,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .run_scope(&summary.scope, &summary.run_id)?
        .set("run_id", summary.run_id.as_str())?
        .set("agent", summary.agent.as_str())?
        .set("request", summary.request.as_str())?
        .set("response", summary.response.as_str())?
        .set("finished_at", summary.finished_at)?
        .build("RunSummary")
}

/// An `Outcome` split as api.md says: its string, its interrupts, its error instance.
fn outcome_fields<'py>(
    py: Python<'py>,
    record: Record<'py>,
    outcome: &Outcome,
) -> PyResult<Record<'py>> {
    let (name, interrupts, error) = match outcome {
        Outcome::Succeeded => ("succeeded", &[][..], None),
        Outcome::Interrupted(interrupts) => ("interrupted", interrupts.as_slice(), None),
        Outcome::Cancelled => ("cancelled", &[][..], None),
        Outcome::Failed(error) => ("failed", &[][..], Some(error)),
    };
    let error = match error {
        Some(error) => errors::instance(py, error)?,
        None => py.None().into_bound(py),
    };
    record
        .set("outcome", name)?
        .set("interrupts", pending_questions_to_py(py, interrupts)?)?
        .set("error", error)
}

/// `RunResult`.
pub(crate) fn run_result_to_py<'py>(
    py: Python<'py>,
    result: &RunResult,
) -> PyResult<Bound<'py, PyAny>> {
    outcome_fields(py, Record::new(py), &result.outcome)?
        .set("text", result.text())?
        .set("attachments", files::files_to_py(py, result.attachments())?)?
        .set("messages", messages_to_py(py, &result.messages)?)?
        .set("usage", usage_to_py(py, &result.usage)?)?
        .set(
            "client_tool_calls",
            list(py, &result.client_tool_calls, tool_call_to_py)?,
        )?
        .set(
            "pending_questions",
            pending_questions_to_py(py, &result.pending_questions)?,
        )?
        .build("RunResult")
}

pub(crate) fn subagent_parent_to_py<'py>(
    py: Python<'py>,
    parent: Option<&stonetread::SubagentParent>,
) -> PyResult<Bound<'py, PyAny>> {
    let Some(parent) = parent else {
        return Ok(py.None().into_bound(py));
    };
    Record::new(py)
        .set(
            "run",
            run_ref_to_py(py, &RunRef::new(parent.scope(), parent.run_id().clone()))?,
        )?
        .set("tool_call_id", parent.tool_call_id().as_str())?
        .set("question_id", parent.question_id().as_str())?
        .set("context", serialized(py, &parent.context())?)?
        .build("SubagentParent")
}

/// `FinishedRun` (with `interrupts` and `error` as on `RunResult`).
pub(crate) fn finished_run_to_py<'py>(
    py: Python<'py>,
    run: &FinishedRun,
) -> PyResult<Bound<'py, PyAny>> {
    let summary = match &run.run_summary {
        Some(summary) => run_summary_to_py(py, summary)?,
        None => py.None().into_bound(py),
    };
    let record = Record::new(py)
        .set("run_id", run.run_id.as_str())?
        .run_scope(&run.scope, &run.run_id)?
        .set("agent", run.agent.as_str())?
        .set(
            "requested_by",
            opt_author_to_py(py, run.requested_by.as_ref())?,
        )?;
    outcome_fields(py, record, &run.outcome)?
        .set(
            "request",
            run.request
                .as_ref()
                .map(|r| run_ref_to_py(py, r))
                .transpose()?,
        )?
        .set("task_roots", PyTuple::new(py, &run.task_roots)?)?
        .set("run_summary", summary)?
        .set("usage", usage_to_py(py, &run.usage)?)?
        .set("started_at", run.started_at)?
        .set("finished_at", run.finished_at)?
        .set("text", run.text())?
        .set("attachments", files::files_to_py(py, run.attachments())?)?
        .set("messages", messages_to_py(py, run.messages())?)?
        .set("subagent_parent", subagent_parent_to_py(py, run.parent())?)?
        .build("FinishedRun")
}

pub(crate) fn team_to_py<'py>(
    py: Python<'py>,
    link: Option<&stonetread::task::TeamLink>,
) -> PyResult<Bound<'py, PyAny>> {
    let Some(team) = link else {
        return Ok(py.None().into_bound(py));
    };
    Record::new(py)
        .set("thread_id", team.thread.as_str())?
        .set("root_id", team.root.as_str())?
        .set("task_id", team.task.as_str())?
        .set("instance_id", team.instance.as_str())?
        .build("TeamLink")
}

/// `RunStart`.
pub(crate) fn run_start_to_py<'py>(
    py: Python<'py>,
    start: &RunStart,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .run_scope(start.scope(), start.run_id())?
        .set("run_id", start.run_id().as_str())?
        .set("agent", start.agent().as_str())?
        .set(
            "agent_instance",
            start
                .agent_instance()
                .map(stonetread::AgentInstanceId::as_str),
        )?
        .set("requested_by", opt_author_to_py(py, start.requested_by())?)?
        .set("attempt", start.attempt())?
        .set("restored_model", start.restored_model())?
        .set("team", team_to_py(py, start.team())?)?
        .set(
            "subagent_parent",
            subagent_parent_to_py(py, start.subagent_parent())?,
        )?
        .build("RunStart")
}

/// `RunRef`.
pub(crate) fn run_ref_to_py<'py>(py: Python<'py>, run: &RunRef) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .run_scope(&run.scope, &run.run_id)?
        .set("run_id", run.run_id.as_str())?
        .build("RunRef")
}

/// `Grant`.
pub(crate) fn grant_to_py<'py>(py: Python<'py>, grant: &Grant) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("id", grant.id.0)?
        .set("agent", grant.agent.as_str())?
        .set(
            "agent_instance",
            grant
                .agent_instance
                .as_ref()
                .map(stonetread::AgentInstanceId::as_str),
        )?
        .set("key", grant.key.as_str())?
        .set("account", grant.account.as_deref())?
        .set(
            "target",
            grant.target.clone().map(crate::tool::PyToolTarget),
        )?
        .set(
            "account_owner",
            opt_author_to_py(py, grant.account_owner.as_ref())?,
        )?
        .set(
            "requested_by",
            opt_author_to_py(py, grant.requested_by.as_ref())?,
        )?
        .set("any_requester", grant.any_requester)?
        .set("thread", grant.thread.as_ref().and_then(conversation_id))?
        .set(
            "root_run_id",
            grant
                .thread
                .as_ref()
                .and_then(ExecutionScope::standalone_root)
                .map(RunId::as_str),
        )?
        .set("granted_by", author_to_py(py, &grant.granted_by)?)?
        .set(
            "question_id",
            grant
                .question_id
                .as_ref()
                .map(stonetread::QuestionId::as_str),
        )?
        .set("created_at", grant.created_at)?
        .set("expires_at", grant.expires_at)?
        .set("revoked_at", grant.revoked_at)?
        .set(
            "revoked_by",
            opt_author_to_py(py, grant.revoked_by.as_ref())?,
        )?
        .build("Grant")
}

// ---- records handed in ----

/// An attribute that must be there, with a `TypeError` naming the record otherwise.
fn attr<'py>(obj: &Bound<'py, PyAny>, name: &str, what: &str) -> PyResult<Bound<'py, PyAny>> {
    obj.getattr_opt(name)?.ok_or_else(|| {
        PyTypeError::new_err(format!(
            "{what} is a stonetread.{what}, not {}: it has no attribute {name}",
            type_name(obj)
        ))
    })
}

pub(crate) fn text_arg(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    text(obj.cast::<PyString>()?)
}

pub(crate) fn opt_string(obj: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if obj.is_none() {
        Ok(None)
    } else {
        string(obj, "value").map(Some)
    }
}

pub(crate) fn string(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<String> {
    text(
        obj.cast::<PyString>().map_err(|_| {
            PyTypeError::new_err(format!("{what} is a str, not {}", type_name(obj)))
        })?,
    )
}

/// Also used for result selection, where the engine rechecks the actual task.
/// Answers never take an origin from Python.
pub(crate) fn origin_from_py(obj: &Bound<'_, PyAny>) -> PyResult<CallOrigin> {
    let field = |name| attr(obj, name, "CallOrigin");
    let mut origin = CallOrigin::default();
    origin.thread = opt_string(&field("thread_id")?)?.map(Into::into);
    origin.task = opt_string(&field("task_id")?)?;
    origin.subagent = opt_string(&field("subagent_run_id")?)?.map(Into::into);
    origin.path = strings(&field("path")?, "CallOrigin.path")?
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(origin)
}

fn remember_from_py(obj: &Bound<'_, PyAny>) -> PyResult<RememberOffer> {
    let field = |name| attr(obj, name, "RememberOffer");
    let mut offer = RememberOffer::new(text_arg(&field("key")?)?);
    offer.any_requester = field("any_requester")?.extract()?;
    offer.upto = choice(
        obj.py(),
        "RememberOffer.upto",
        &text_arg(&field("upto")?)?,
        crate::question::REMEMBER,
    )?;
    offer.expires_in = opt_duration(Some(&field("expires_in")?), "RememberOffer.expires_in")?;
    Ok(offer)
}

/// The policy only needs the question identity and its principals. In particular
/// no tool payload or response schema needs to round-trip for each visibility check.
pub(crate) fn question_identity(obj: &Bound<'_, PyAny>) -> PyResult<PendingQuestion> {
    let field = |name| attr(obj, name, "PendingQuestion");
    let kind = QuestionKind::parse(&text_arg(&field("kind")?)?)
        .ok_or_else(|| PyTypeError::new_err("invalid PendingQuestion.kind"))?;
    let mut q = PendingQuestion::new(
        text_arg(&field("id")?)?.into(),
        kind,
        text_arg(&field("agent")?)?.into(),
        text_arg(&field("run_id")?)?.into(),
    );
    q.origin = origin_from_py(&field("origin")?)?;
    q.agent_instance = opt_string(&field("agent_instance")?)?.map(Into::into);
    let run = field("_run")?;
    if !run.is_none() {
        let reference = run_ref_from_py(&run)?;
        if reference.run_id != q.run_id {
            return Err(PyTypeError::new_err("pending question run ID mismatch"));
        }
        q.scope = reference.scope;
    }
    let created = field("created_at")?;
    if !created.is_none() {
        q.created_at = created.extract()?;
    }
    q.blocking = field("blocking")?.extract()?;
    q.gates_call = field("gates_call")?.extract()?;
    q.requested_by = opt_author(
        Some(&field("requested_by")?),
        "PendingQuestion.requested_by",
    )?;
    q.account_owner = opt_author(
        Some(&field("account_owner")?),
        "PendingQuestion.account_owner",
    )?;
    Ok(q)
}

pub(crate) fn pending_question_from_py(obj: &Bound<'_, PyAny>) -> PyResult<PendingQuestion> {
    let field = |name| attr(obj, name, "PendingQuestion");
    let mut q = question_identity(obj)?;
    q.message = text_arg(&field("message")?)?;
    q.choices = strings(&field("choices")?, "PendingQuestion.choices")?;
    let schema = field("response_schema")?;
    if !schema.is_none() {
        q.response_schema = Some(to_json(&schema, "PendingQuestion.response_schema")?);
    }
    q.tool = opt_string(&field("tool")?)?;
    q.arguments = opt_string(&field("arguments")?)?;
    q.tool_call_id = opt_string(&field("tool_call_id")?)?.map(Into::into);
    q.toolset = opt_string(&field("toolset")?)?;
    q.account = opt_string(&field("account")?)?;
    q.target = field("target")?
        .extract::<Option<PyRef<'_, crate::tool::PyToolTarget>>>()?
        .map(|t| t.0.clone());
    let remember = field("remember")?;
    if !remember.is_none() {
        q.remember = Some(remember_from_py(&remember)?);
    }
    q.expires_at = field("expires_at")?.extract()?;
    Ok(q)
}

/// A `Message` record as core's `Message`.
pub(crate) fn message_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Message> {
    let py = obj.py();
    let what = "Message";
    let role: String = string(&attr(obj, "role", what)?, "Message.role")?;
    let role = choice(py, "Message.role", &role, ROLES)?;
    let mut tool_calls = Vec::new();
    for call in attr(obj, "tool_calls", what)?.try_iter()? {
        tool_calls.push(tool_call_from_py(&call?)?);
    }
    let activity = attr(obj, "activity", what)?;
    let activity = if activity.is_none() {
        None
    } else {
        Some(Activity::new(
            string(&attr(&activity, "kind", "Activity")?, "Activity.kind")?,
            to_json_object(&attr(&activity, "content", "Activity")?, "Activity.content")?,
        ))
    };
    let metadata = attr(obj, "metadata", what)?;
    let metadata = if metadata.is_none() {
        Map::new()
    } else {
        to_json_object(&metadata, "Message.metadata")?
    };
    Ok(Message {
        id: string(&attr(obj, "id", what)?, "Message.id")?.into(),
        role,
        author: opt_author(Some(&attr(obj, "author", what)?), "Message.author")?,
        content: string(&attr(obj, "content", what)?, "Message.content")?,
        parts: files::parts_from_py(&attr(obj, "parts", what)?)?,
        deliverables: files::files_from_py(&attr(obj, "deliverables", what)?)?,
        tool_calls,
        tool_call_id: opt_string(&attr(obj, "tool_call_id", what)?)?.map(Into::into),
        activity,
        in_context: attr(obj, "in_context", what)?.is_truthy()?,
        visible: attr(obj, "visible", what)?.is_truthy()?,
        for_agent: opt_string(&attr(obj, "for_agent", what)?)?.map(Into::into),
        incomplete: attr(obj, "incomplete", what)?.is_truthy()?,
        allowed_by: opt_string(&attr(obj, "allowed_by", what)?)?
            .map(|s| {
                stonetread::AllowedBy::parse(&s)
                    .ok_or_else(|| PyTypeError::new_err("invalid Message.allowed_by"))
            })
            .transpose()?,
        approved_by: opt_author(
            Some(&attr(obj, "approved_by", what)?),
            "Message.approved_by",
        )?,
        question_id: opt_string(&attr(obj, "question_id", what)?)?.map(Into::into),
        metadata,
    })
}

/// Messages from a sequence of `Message` records.
pub(crate) fn messages_from_py(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<Message>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{what} is a list of stonetread.Message, not a str: write [Message.user(..)]"
        )));
    }
    let mut messages = Vec::new();
    for message in obj.try_iter().map_err(|_| {
        PyTypeError::new_err(format!(
            "{what} is a list of stonetread.Message, not {}",
            type_name(obj)
        ))
    })? {
        messages.push(message_from_py(&message?)?);
    }
    Ok(messages)
}

fn tool_call_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ToolCall> {
    let py = obj.py();
    let what = "ToolCall";
    let runs_on = string(&attr(obj, "runs_on", what)?, "ToolCall.runs_on")?;
    let mut call = ToolCall::new(
        string(&attr(obj, "id", what)?, "ToolCall.id")?,
        string(&attr(obj, "name", what)?, "ToolCall.name")?,
        string(&attr(obj, "arguments", what)?, "ToolCall.arguments")?,
    )
    .runs_on(choice(py, "ToolCall.runs_on", &runs_on, RUNS_ON)?);
    call.toolset = opt_string(&attr(obj, "toolset", what)?)?;
    call.account = opt_string(&attr(obj, "account", what)?)?;
    call.target = attr(obj, "target", what)?
        .extract::<Option<PyRef<'_, crate::tool::PyToolTarget>>>()?
        .map(|t| t.0.clone());
    call.account_owner = opt_author(
        Some(&attr(obj, "account_owner", what)?),
        "ToolCall.account_owner",
    )?;
    Ok(call)
}

/// An `Instruction` record, or a `str` (source `agent`) where the agent's instructions go.
pub(crate) fn instruction_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Instruction> {
    let what = "Instruction";
    Ok(Instruction::new(
        string(&attr(obj, "source", what)?, "Instruction.source")?,
        string(&attr(obj, "text", what)?, "Instruction.text")?,
    ))
}

/// A `ContextAddition` record.
pub(crate) fn context_addition_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ContextAddition> {
    let what = "ContextAddition";
    let mut instructions = Vec::new();
    for item in attr(obj, "instructions", what)?.try_iter()? {
        instructions.push(instruction_from_py(&item?)?);
    }
    let messages = messages_from_py(&attr(obj, "messages", what)?, "ContextAddition.messages")?;
    Ok(ContextAddition::new()
        .instructions(instructions)
        .messages(messages))
}

/// A `ClientToolResult` record.
pub(crate) fn client_tool_result_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ClientToolResult> {
    let what = "ClientToolResult";
    let id = string(
        &attr(obj, "tool_call_id", what)?,
        "ClientToolResult.tool_call_id",
    )?;
    let content = to_json(&attr(obj, "content", what)?, "ClientToolResult.content")?;
    let mut result = ClientToolResult::new(id, content);
    if let Some(message_id) = opt_string(&attr(obj, "message_id", what)?)? {
        result = result.message_id(message_id);
    }
    Ok(result)
}

/// A `RunRef` record.
pub(crate) fn run_ref_from_py(obj: &Bound<'_, PyAny>) -> PyResult<RunRef> {
    let what = "RunRef";
    run_ref(
        opt_string(&attr(obj, "thread_id", what)?)?.as_deref(),
        &string(&attr(obj, "run_id", what)?, "RunRef.run_id")?,
        opt_string(&attr(obj, "root_run_id", what)?)?.as_deref(),
    )
}

pub(crate) fn run_ref(
    thread: Option<&str>,
    run_id: &str,
    root_run_id: Option<&str>,
) -> PyResult<RunRef> {
    match (thread, root_run_id) {
        (Some(thread), None) => Ok(RunRef::new(thread, run_id)),
        (None, None) => Ok(RunRef::threadless(run_id)),
        (None, Some(root)) => Ok(RunRef::standalone_child(root, run_id)),
        (Some(_), Some(_)) => Err(PyTypeError::new_err(
            "root_run_id applies only to independent runs",
        )),
    }
}

/// A str that names something (an id, a key): `TypeError` for anything else.
pub(crate) fn name(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<String> {
    string(obj, what)
}

/// The strings of a sequence (`TypeError` for a plain `str`, which would be read letter by
/// letter).
pub(crate) fn strings(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<String>> {
    if obj.is_instance_of::<PyString>() {
        return Err(PyTypeError::new_err(format!(
            "{what} is a list of str, not a str: write [{:?}]",
            obj.extract::<String>().unwrap_or_default()
        )));
    }
    let mut out = Vec::new();
    for item in obj.try_iter().map_err(|_| {
        PyTypeError::new_err(format!("{what} is a list of str, not {}", type_name(obj)))
    })? {
        out.push(string(&item?, what)?);
    }
    Ok(out)
}
