//! Data both ways (phase 9 brief section 4): JSON values, durations, authors, the enum strings,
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
    Activity, Author, ClientToolResult, ContextAddition, FinishedRun, Grant, Instruction, Message,
    Outcome, PendingQuestion, QuestionKind, RememberOffer, Role, RunRef, RunResult, RunStart,
    RunStatus, RunSummary, RunsOn, StoredMessage, ToolCall, Usage,
};

use crate::bridge::type_name;
use crate::errors;

static RECORDS: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
static TIMEDELTA: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static AUTHOR: PyOnceLock<Py<PyType>> = PyOnceLock::new();

// ---- JSON ----

/// The deepest nesting of lists and dicts a value from Python may have: core's limit, which the
/// store keeps as well (MySQL refuses deeper documents).
const DEEPEST: usize = stonetread::limits::MAX_JSON_DEPTH;

/// A Python value as JSON (brief 4): `None`, `bool`, `int` (as `i64`, or `u64` when it does not
/// fit), finite `float`, `str`, `list` and `tuple`, `dict` with `str` keys, nested at most
/// [`DEEPEST`] lists and dicts deep. Anything else, and a list or dict that contains itself, is a
/// `TypeError` naming where it is, from `root` (`arguments['to'][2]: set is not JSON`). The walk
/// runs no Python code (a `list` subclass's `__iter__`, a `str` subclass's `__repr__`), so the
/// value cannot change under it.
pub(crate) fn to_json(obj: &Bound<'_, PyAny>, root: &str) -> PyResult<Value> {
    Walk {
        root,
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
        obj: &Bound<'py, PyAny>,
        items: impl ExactSizeIterator<Item = Bound<'py, PyAny>>,
    ) -> PyResult<Value> {
        self.enter(obj)?;
        let mut array = Vec::with_capacity(items.len());
        for (i, item) in items.enumerate() {
            self.steps.push(Step::Index(i));
            array.push(self.value(&item)?);
            self.steps.pop();
        }
        self.open.pop();
        Ok(Value::Array(array))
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
            return Ok(Value::String(text.to_str()?.to_owned()));
        }
        // By index, not through `__iter__`: a subclass's iteration is not the value's content.
        if let Ok(list) = obj.cast::<PyList>() {
            return self.items(obj, list.iter());
        }
        if let Ok(tuple) = obj.cast::<PyTuple>() {
            return self.items(obj, tuple.iter());
        }
        if let Ok(dict) = obj.cast::<PyDict>() {
            self.enter(obj)?;
            let mut map = Map::new();
            for (key, value) in dict.iter() {
                let Ok(key) = key.cast::<PyString>() else {
                    return Err(self.refuse(
                        py,
                        format_args!("a key of a JSON object is a str, not {}", type_name(&key)),
                    ));
                };
                self.steps.push(Step::Key(key.to_str()?.to_owned()));
                let value = self.value(&value)?;
                if let Some(Step::Key(key)) = self.steps.pop() {
                    map.insert(key, value);
                }
            }
            self.open.pop();
            return Ok(Value::Object(map));
        }
        Err(self.refuse(py, format_args!("{} is not JSON", type_name(obj))))
    }
}

/// A JSON object from a Python `dict` (`TypeError` for anything else).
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

// ---- durations (brief 3.1, 4) ----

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

// ---- authors (brief 3.2, 4) ----

/// An author from a `str`, or a `stonetread.Author` (a `str` subclass) with its name.
pub(crate) fn author(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<Author> {
    let Ok(id) = obj.cast::<PyString>() else {
        return Err(PyTypeError::new_err(format!(
            "{what} is an author: a str such as \"user:1\" or a stonetread.Author, not {}",
            type_name(obj)
        )));
    };
    let author = Author::new(id.to_str()?);
    let class = AUTHOR.import(obj.py(), "stonetread._records", "Author")?;
    if obj.is_instance(class)?
        && let Some(name) = obj.getattr("name")?.extract::<Option<String>>()?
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

// ---- the enum strings (brief 4) ----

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

// ---- records (brief 3.2, 4) ----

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

    /// The record.
    pub(crate) fn build(self, class: &str) -> PyResult<Bound<'py, PyAny>> {
        record_class(self.py, class)?.call((), Some(&self.kwargs))
    }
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
        .set("expires_in", offer.expires_in.map(secs))?
        .build("RememberOffer")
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
        .build("Usage")
}

/// `RunSummary`.
pub(crate) fn run_summary_to_py<'py>(
    py: Python<'py>,
    summary: &RunSummary,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("thread_id", summary.thread_id.as_str())?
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

/// `FinishedRun` (with `interrupts` and `error` as on `RunResult`, ruling 7.42).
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
        .set("thread_id", run.thread_id.as_str())?
        .set("agent", run.agent.as_str())?
        .set(
            "requested_by",
            opt_author_to_py(py, run.requested_by.as_ref())?,
        )?;
    outcome_fields(py, record, &run.outcome)?
        .set("run_summary", summary)?
        .set("usage", usage_to_py(py, &run.usage)?)?
        .set("started_at", run.started_at)?
        .set("finished_at", run.finished_at)?
        .set("text", run.text())?
        .set("messages", messages_to_py(py, run.messages())?)?
        .build("FinishedRun")
}

/// `RunStart`.
pub(crate) fn run_start_to_py<'py>(
    py: Python<'py>,
    start: &RunStart,
) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("thread_id", start.thread_id().as_str())?
        .set("run_id", start.run_id().as_str())?
        .set("agent", start.agent().as_str())?
        .set("requested_by", opt_author_to_py(py, start.requested_by())?)?
        .set("attempt", start.attempt())?
        .build("RunStart")
}

/// `RunRef`.
pub(crate) fn run_ref_to_py<'py>(py: Python<'py>, run: &RunRef) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("thread_id", run.thread_id.as_str())?
        .set("run_id", run.run_id.as_str())?
        .build("RunRef")
}

/// `Grant`.
pub(crate) fn grant_to_py<'py>(py: Python<'py>, grant: &Grant) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("id", grant.id.0)?
        .set("agent", grant.agent.as_str())?
        .set("key", grant.key.as_str())?
        .set("account", grant.account.as_deref())?
        .set(
            "requested_by",
            opt_author_to_py(py, grant.requested_by.as_ref())?,
        )?
        .set("any_requester", grant.any_requester)?
        .set(
            "thread",
            grant.thread.as_ref().map(stonetread::ThreadId::as_str),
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

fn opt_string(obj: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if obj.is_none() {
        Ok(None)
    } else {
        obj.extract().map(Some)
    }
}

fn string(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<String> {
    obj.extract()
        .map_err(|_| PyTypeError::new_err(format!("{what} is a str, not {}", type_name(obj))))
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
        Some(Activity {
            kind: string(&attr(&activity, "kind", "Activity")?, "Activity.kind")?,
            content: to_json_object(&attr(&activity, "content", "Activity")?, "Activity.content")?,
        })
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
        tool_calls,
        tool_call_id: opt_string(&attr(obj, "tool_call_id", what)?)?.map(Into::into),
        activity,
        in_context: attr(obj, "in_context", what)?.is_truthy()?,
        visible: attr(obj, "visible", what)?.is_truthy()?,
        for_agent: opt_string(&attr(obj, "for_agent", what)?)?.map(Into::into),
        incomplete: attr(obj, "incomplete", what)?.is_truthy()?,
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
    Ok(ToolCall {
        id: string(&attr(obj, "id", what)?, "ToolCall.id")?.into(),
        name: string(&attr(obj, "name", what)?, "ToolCall.name")?,
        arguments: string(&attr(obj, "arguments", what)?, "ToolCall.arguments")?,
        runs_on: choice(py, "ToolCall.runs_on", &runs_on, RUNS_ON)?,
        toolset: opt_string(&attr(obj, "toolset", what)?)?,
        account: opt_string(&attr(obj, "account", what)?)?,
        account_owner: opt_author(
            Some(&attr(obj, "account_owner", what)?),
            "ToolCall.account_owner",
        )?,
    })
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
    Ok(ContextAddition {
        instructions,
        messages,
    })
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
    Ok(RunRef {
        thread_id: string(&attr(obj, "thread_id", what)?, "RunRef.thread_id")?.into(),
        run_id: string(&attr(obj, "run_id", what)?, "RunRef.run_id")?.into(),
    })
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
