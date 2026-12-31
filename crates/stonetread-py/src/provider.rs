//! Native Gemini, OpenAI-compatible services and `stonetread.testing` scripts.

use pyo3::exceptions::{PyAssertionError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyMapping, PyString};
use stonetread::model::ChatMessage;
use stonetread::testing::{Reply, ScriptedProvider, ScriptedRequest};
use stonetread::{
    Gemini, OpenAiCompatible, gemini, model::ModelError, openai, openai_responses, qwen_cloud,
};

use crate::bridge::type_name;
use crate::convert::{self, Record};
use crate::errors;
use crate::files::{self, PyFileRef};
use crate::policy::PyModelSpec;

/// A model server that speaks OpenAI Chat Completions or Responses.
#[pyclass(frozen, module = "stonetread", name = "OpenAiCompatible")]
pub(crate) struct PyOpenAiCompatible {
    pub(crate) provider: OpenAiCompatible,
}

fn with_models<P>(
    mut provider: P,
    models: Option<&Bound<'_, PyAny>>,
    register: impl Fn(P, String, stonetread::ModelSpec) -> P,
) -> PyResult<P> {
    let Some(models) = models.filter(|models| !models.is_none()) else {
        return Ok(provider);
    };
    let Ok(models) = models.cast::<PyMapping>() else {
        return Err(PyTypeError::new_err(format!(
            "models is a mapping of model name to ModelSpec, not {}",
            type_name(models)
        )));
    };
    let snapshot = PyDict::new(models.py());
    snapshot.update(models)?;
    for (name, spec) in snapshot.iter() {
        let name = convert::name(&name, "a key of models")?;
        let spec = spec.cast::<PyModelSpec>().map_err(|_| {
            PyTypeError::new_err(format!(
                "models[{name:?}] is a ModelSpec, not {}",
                type_name(&spec)
            ))
        })?;
        provider = register(provider, name, spec.get().value.clone());
    }
    Ok(provider)
}

#[pymethods]
impl PyOpenAiCompatible {
    /// A provider called `name` at `base_url`. By default, use `/chat/completions`.
    /// Set `responses=True` for `/responses`. The provider name stays the same.
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (name, base_url, api_key, *, models=None, max_retries=None, thinking_field=None, responses=false))]
    fn new(
        py: Python<'_>,
        name: String,
        base_url: String,
        api_key: String,
        models: Option<&Bound<'_, PyAny>>,
        #[pyo3(from_py_with = crate::convert::numeric)] max_retries: Option<u32>,
        thinking_field: Option<String>,
        responses: bool,
    ) -> PyResult<Self> {
        let _tokio = crate::rt::handle()?.enter();
        let mut provider = OpenAiCompatible::new(name, base_url, api_key)
            .map_err(|error| errors::to_py(py, &stonetread::Error::from(error)))?;
        if let Some(max_retries) = max_retries {
            provider = provider.max_retries(max_retries);
        }
        if responses {
            if thinking_field.is_some() {
                return Err(PyTypeError::new_err(
                    "thinking_field applies only to Chat Completions",
                ));
            }
            provider = provider.responses();
        }
        if let Some(field) = thinking_field {
            provider = provider.thinking_field(field);
        }
        Ok(Self {
            provider: with_models(provider, models, OpenAiCompatible::model)?,
        })
    }

    /// Enable the Responses image generation tool for one model on a copy.
    fn image_generation(&self, model: String) -> Self {
        Self {
            provider: self.provider.clone().image_generation(model),
        }
    }

    fn __repr__(&self) -> String {
        use stonetread::ModelProvider;
        format!("OpenAiCompatible({:?})", self.provider.name())
    }
}

fn environment_provider(
    py: Python<'_>,
    models: Option<&Bound<'_, PyAny>>,
    build: fn() -> Result<OpenAiCompatible, ModelError>,
) -> PyResult<PyOpenAiCompatible> {
    let _tokio = crate::rt::handle()?.enter();
    let provider = build().map_err(|error| errors::to_py(py, &stonetread::Error::from(error)))?;
    Ok(PyOpenAiCompatible {
        provider: with_models(provider, models, OpenAiCompatible::model)?,
    })
}

/// OpenAI Chat Completions, using `OPENAI_API_KEY`. Select a model with `openai:<model-id>`.
#[pyfunction]
#[pyo3(name = "openai", signature = (*, models=None))]
fn py_openai(py: Python<'_>, models: Option<&Bound<'_, PyAny>>) -> PyResult<PyOpenAiCompatible> {
    environment_provider(py, models, openai)
}

/// OpenAI Responses, using the same environment as `openai`. Select `openai-responses:<model-id>`.
#[pyfunction]
#[pyo3(name = "openai_responses", signature = (*, models=None))]
fn py_openai_responses(
    py: Python<'_>,
    models: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyOpenAiCompatible> {
    environment_provider(py, models, openai_responses)
}

/// Qwen Cloud, from the environment variables `QWEN_API_KEY` and, when set, `QWEN_BASE_URL`;
/// the provider is named `qwen`. Without a key: `ModelFailedError`.
#[pyfunction]
#[pyo3(name = "qwen_cloud", signature = (*, models=None))]
fn py_qwen_cloud(
    py: Python<'_>,
    models: Option<&Bound<'_, PyAny>>,
) -> PyResult<PyOpenAiCompatible> {
    environment_provider(py, models, qwen_cloud)
}

/// Native Gemini Developer API. Credentials are never included in repr.
#[pyclass(frozen, module = "stonetread", name = "Gemini")]
pub(crate) struct PyGemini {
    pub(crate) provider: Gemini,
}

impl PyGemini {
    fn build(
        py: Python<'_>,
        provider: Result<Gemini, ModelError>,
        models: Option<&Bound<'_, PyAny>>,
        retries: Option<u32>,
    ) -> PyResult<Self> {
        let mut provider = provider.map_err(|e| errors::to_py(py, &stonetread::Error::from(e)))?;
        if let Some(count) = retries {
            provider = provider.max_retries(count);
        }
        Ok(Self {
            provider: with_models(provider, models, Gemini::model)?,
        })
    }
}

#[pymethods]
impl PyGemini {
    #[new]
    #[pyo3(signature = (api_key, *, base_url=None, models=None, max_retries=None))]
    fn new(
        py: Python<'_>,
        api_key: &str,
        base_url: Option<&str>,
        models: Option<&Bound<'_, PyAny>>,
        #[pyo3(from_py_with = convert::numeric)] max_retries: Option<u32>,
    ) -> PyResult<Self> {
        let _tokio = crate::rt::handle()?.enter();
        let provider = match base_url {
            None => Gemini::new(api_key),
            Some(url) => Gemini::with_base_url(url, api_key),
        };
        Self::build(py, provider, models, max_retries)
    }

    #[allow(clippy::unused_self)] // A Python method. Never format a credential.
    fn __repr__(&self) -> &'static str {
        "Gemini()"
    }
}

#[pyfunction]
#[pyo3(name = "gemini", signature = (*, models=None, max_retries=None))]
fn py_gemini(
    py: Python<'_>,
    models: Option<&Bound<'_, PyAny>>,
    #[pyo3(from_py_with = convert::numeric)] max_retries: Option<u32>,
) -> PyResult<PyGemini> {
    let _tokio = crate::rt::handle()?.enter();
    PyGemini::build(py, gemini(), models, max_retries)
}

// ---- the scripted model (stonetread.testing) ----

/// A model that answers each request with the next reply of a script, for tests:
/// `Text`, `FileRef`, `Call` and `Reply` items. It keeps every request it received.
#[pyclass(frozen, module = "stonetread", name = "ScriptedProvider")]
pub(crate) struct PyScriptedProvider {
    pub(crate) provider: ScriptedProvider,
}

/// A deterministic point in a scripted model's event stream.
#[pyclass(frozen, module = "stonetread.testing", name = "Pause")]
pub(crate) struct PyPause {
    inner: stonetread::testing::Pause,
}

#[pymethods]
impl PyPause {
    #[new]
    fn new() -> Self {
        Self {
            inner: stonetread::testing::Pause::new(),
        }
    }
    fn entered<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let pause = self.inner.clone();
        errors::coroutine(
            py,
            async move {
                pause.entered().await;
                Ok(())
            },
            errors::none,
        )
    }
    fn release(&self) -> PyResult<()> {
        crate::rt::check_process()?;
        self.inner.release();
        Ok(())
    }
}

/// A script item as core's `Reply`.
fn reply_from_py(item: &Bound<'_, PyAny>) -> PyResult<Reply> {
    let py = item.py();
    if item.is_instance(&convert::record_class(py, "Reply")?)? {
        let parts: Vec<Bound<'_, PyAny>> = item.getattr("parts")?.extract()?;
        let Some((first, rest)) = parts.split_first() else {
            return Err(PyTypeError::new_err(
                "a Reply needs at least one part: Reply(Text(..)) or Reply(Call(..), Text(..))",
            ));
        };
        let mut reply = part(first, parts.len() == 1)?;
        for item in rest {
            reply = and_part(reply, item)?;
        }
        if let Some(reasoning) = convert::opt_string(&item.getattr("reasoning")?)? {
            reply = reply.reasoning(reasoning);
        }
        if let Some(pieces) = item.getattr("in_pieces")?.extract::<Option<usize>>()? {
            reply = reply.in_pieces(pieces);
        }
        if item.getattr("allow_unoffered")?.is_truthy()? {
            reply = reply.allow_unoffered();
        }
        if let Some((events, pause)) = item
            .getattr("_pause")?
            .extract::<Option<(usize, Py<PyPause>)>>()?
        {
            reply = reply.pause_after(events, pause.get().inner.clone());
        }
        return Ok(reply);
    }
    part(item, true)
}

/// A text, a pinned model file, or a call as a reply of its own.
fn part(item: &Bound<'_, PyAny>, alone: bool) -> PyResult<Reply> {
    let py = item.py();
    if let Ok(file) = item.cast::<PyFileRef>() {
        return Ok(Reply::file(file.get().0.clone()));
    }
    if item.is_instance(&convert::record_class(py, "Text")?)? {
        return Ok(Reply::text(convert::string(
            &item.getattr("text")?,
            "Text.text",
        )?));
    }
    if item.is_instance(&convert::record_class(py, "Call")?)? {
        let name: String = convert::string(&item.getattr("name")?, "Call.name")?;
        let arguments = item.getattr("arguments")?;
        if let Ok(raw) = arguments.cast::<PyString>() {
            if !alone {
                return Err(PyTypeError::new_err(
                    "a Call with str arguments must be its reply's only part",
                ));
            }
            return unoffered(item, Reply::call_raw(name, convert::text(raw)?));
        }
        let arguments = convert::to_json(&arguments, "Call.arguments")?;
        return unoffered(item, Reply::call(name, arguments));
    }
    Err(PyTypeError::new_err(format!(
        "a script item is a Text, FileRef, Call or Reply, not {}",
        type_name(item)
    )))
}

/// `Call(.., allow_unoffered=True)` as its reply's `allow_unoffered()`.
fn unoffered(call: &Bound<'_, PyAny>, reply: Reply) -> PyResult<Reply> {
    Ok(if call.getattr("allow_unoffered")?.is_truthy()? {
        reply.allow_unoffered()
    } else {
        reply
    })
}

/// A further part of a `Reply`.
fn and_part(reply: Reply, item: &Bound<'_, PyAny>) -> PyResult<Reply> {
    let py = item.py();
    if let Ok(file) = item.cast::<PyFileRef>() {
        return Ok(reply.and_file(file.get().0.clone()));
    }
    if item.is_instance(&convert::record_class(py, "Text")?)? {
        return Ok(reply.and_text(convert::string(&item.getattr("text")?, "Text.text")?));
    }
    if item.is_instance(&convert::record_class(py, "Call")?)? {
        let name: String = convert::string(&item.getattr("name")?, "Call.name")?;
        let arguments = item.getattr("arguments")?;
        if arguments.is_instance_of::<PyString>() {
            return Err(PyTypeError::new_err(
                "a Call with str arguments must be its reply's only part",
            ));
        }
        return Ok(reply.and_call(name, convert::to_json(&arguments, "Call.arguments")?));
    }
    Err(PyTypeError::new_err(format!(
        "a part of a Reply is a Text, FileRef or Call, not {}",
        type_name(item)
    )))
}

fn replies_from_py(script: &Bound<'_, PyAny>, what: &str) -> PyResult<Vec<Reply>> {
    let mut replies = Vec::new();
    for item in script.try_iter().map_err(|_| {
        PyTypeError::new_err(format!(
            "{what} is a list of Text, Call and Reply, not {}",
            type_name(script)
        ))
    })? {
        replies.push(reply_from_py(&item?)?);
    }
    Ok(replies)
}

fn chat_message_to_py<'py>(
    py: Python<'py>,
    message: &ChatMessage,
    parts: &[stonetread::ContentPart],
) -> PyResult<Bound<'py, PyAny>> {
    let (role, text, tool_call_id, calls) = match message {
        ChatMessage::System { content } => ("system", content, None, &[][..]),
        ChatMessage::User { content, .. } => ("user", content, None, &[][..]),
        ChatMessage::Assistant {
            content,
            tool_calls,
        } => ("assistant", content, None, tool_calls.as_slice()),
        ChatMessage::Tool {
            tool_call_id,
            content,
            ..
        } => ("tool", content, Some(tool_call_id.as_str()), &[][..]),
    };
    let tool_calls = PyList::empty(py);
    for call in calls {
        tool_calls.append(
            Record::new(py)
                .set("id", call.id.as_str())?
                .set("name", call.name.as_str())?
                .set("arguments", call.arguments.as_str())?
                .build("ToolCallRequest")?,
        )?;
    }
    Record::new(py)
        .set("role", role)?
        .set("text", text.as_str())?
        .set("parts", files::parts_to_py(py, parts)?)?
        .set("tool_call_id", tool_call_id)?
        .set("tool_calls", tool_calls)?
        .set("framework", convert::serialized(py, &message.framework())?)?
        .build("ChatMessage")
}

fn request_to_py<'py>(py: Python<'py>, request: &ScriptedRequest) -> PyResult<Bound<'py, PyAny>> {
    let messages = PyList::empty(py);
    // ScriptedRequest::messages skips leading system messages. Its part indices
    // still refer to the complete request, including those instructions.
    let offset = request.request.messages.len() - request.messages().len();
    for (index, message) in request.messages().iter().enumerate() {
        let parts = request
            .parts
            .get(&(index + offset))
            .map_or(&[][..], Vec::as_slice);
        messages.append(chat_message_to_py(py, message, parts)?)?;
    }
    Record::new(py)
        .set("instructions", request.instructions())?
        .set("messages", messages)?
        .set("tool_names", request.tool_names())?
        .build("ScriptedRequest")
}

#[pymethods]
impl PyScriptedProvider {
    /// A provider whose default script is `script`; `spec` is what it says about every model.
    #[new]
    #[pyo3(signature = (script=None, *, spec=None))]
    fn new(script: Option<&Bound<'_, PyAny>>, spec: Option<&PyModelSpec>) -> PyResult<Self> {
        crate::rt::handle()?;
        let mut provider = ScriptedProvider::new();
        if let Some(script) = script {
            for reply in replies_from_py(script, "script")? {
                provider = provider.then(reply);
            }
        }
        if let Some(spec) = spec {
            provider = provider.spec(spec.value.clone());
        }
        Ok(Self { provider })
    }

    /// A script of its own for one model: an agent with `model="scripted:<model>"` takes its
    /// replies from it, in order, never from the default script. Called again for the same
    /// model, it appends. Returns the provider, so calls chain.
    fn script<'py>(
        slf: Bound<'py, Self>,
        model: String,
        replies: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, Self>> {
        crate::rt::check_process()?;
        let replies = replies_from_py(replies, "replies")?;
        // Every clone shares the script: this one is dropped, the change stays.
        let _ = slf.get().provider.clone().script(model, replies);
        Ok(slf)
    }

    /// Appends one reply to the default script, also after the Runtime is built.
    fn queue(&self, reply: &Bound<'_, PyAny>) -> PyResult<()> {
        crate::rt::check_process()?;
        self.provider.queue(reply_from_py(reply)?);
        Ok(())
    }

    /// Appends one reply to a model's own script, also after the Runtime is built.
    fn queue_for(&self, model: &str, reply: &Bound<'_, PyAny>) -> PyResult<()> {
        crate::rt::check_process()?;
        self.provider.queue_for(model, reply_from_py(reply)?);
        Ok(())
    }

    /// Every request received, in order.
    #[getter]
    fn requests<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        crate::rt::check_process()?;
        let list = PyList::empty(py);
        for request in self.provider.requests() {
            list.append(request_to_py(py, &request)?)?;
        }
        Ok(list)
    }

    /// The requests for one model.
    fn requests_for<'py>(&self, py: Python<'py>, model: &str) -> PyResult<Bound<'py, PyList>> {
        crate::rt::check_process()?;
        let list = PyList::empty(py);
        for request in self.provider.requests_for(model) {
            list.append(request_to_py(py, &request)?)?;
        }
        Ok(list)
    }

    /// The replies not taken yet, in every script.
    #[getter]
    fn remaining(&self) -> PyResult<usize> {
        crate::rt::check_process()?;
        Ok(self.provider.remaining())
    }

    /// How many requests found their script empty (each was answered with a model error).
    #[getter]
    fn overdrawn(&self) -> PyResult<usize> {
        crate::rt::check_process()?;
        Ok(self.provider.overdrawn())
    }

    /// Raises `AssertionError` unless every reply was taken, no request found its script empty,
    /// and no scripted call named a tool its request did not offer (unless it allows that). A
    /// test ends with it.
    fn assert_done(&self) -> PyResult<()> {
        crate::rt::check_process()?;
        // The same text as core's `assert_done` panics with (api.md "테스트용").
        self.provider
            .check_done()
            .map_err(PyAssertionError::new_err)
    }

    fn __repr__(&self) -> PyResult<String> {
        crate::rt::check_process()?;
        Ok(format!(
            "ScriptedProvider(remaining={}, requests={})",
            self.provider.remaining(),
            self.provider.requests().len()
        ))
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyGemini>()?;
    m.add_function(wrap_pyfunction!(py_gemini, m)?)?;
    m.add_class::<PyOpenAiCompatible>()?;
    m.add_class::<PyPause>()?;
    m.add_class::<PyScriptedProvider>()?;
    m.add_function(wrap_pyfunction!(py_openai, m)?)?;
    m.add_function(wrap_pyfunction!(py_openai_responses, m)?)?;
    m.add_function(wrap_pyfunction!(py_qwen_cloud, m)?)?;
    Ok(())
}
