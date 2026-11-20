//! The policies and model settings: native classes over core's values,
//! with `__repr__` and `__eq__` (core's `PartialEq`). Each is checked by core when it is made,
//! so a value core refuses is an `InvalidArgumentError` at the line that wrote it.

use std::fmt::Write;

use pyo3::prelude::*;
use pyo3::types::PyDict;
use stonetread::model::Thinking;
use stonetread::{Compaction, ContextPolicy, ModelParams, ModelSpec, OutputSpeed, SummaryPolicy};

use crate::convert;
use crate::errors;

fn checked(py: Python<'_>, result: stonetread::Result<()>) -> PyResult<()> {
    result.map_err(|error| errors::to_py(py, &error))
}

fn repr_f32(value: f32) -> String {
    // The shortest text that reads back as the same f32 ("0.8", not "0.800000011920929").
    format!("{value}")
}

// ---- Compaction ----

/// How a long conversation is shortened before a model request: `Compaction.auto(..)` or
/// `Compaction.off()`.
#[pyclass(frozen, module = "stonetread", eq, name = "Compaction")]
#[derive(PartialEq)]
pub(crate) struct PyCompaction {
    pub(crate) value: Compaction,
}

#[pymethods]
impl PyCompaction {
    /// Summarize the oldest messages when the context reaches `trigger_at` of the model's
    /// window, keeping the `keep_recent` latest; `summary_model` writes the summary.
    #[staticmethod]
    #[pyo3(signature = (*, trigger_at=None, keep_recent=None, summary_model=None))]
    fn auto(
        py: Python<'_>,
        #[pyo3(from_py_with = crate::convert::numeric)] trigger_at: Option<f32>,
        #[pyo3(from_py_with = crate::convert::numeric)] keep_recent: Option<u32>,
        summary_model: Option<String>,
    ) -> PyResult<Self> {
        let mut value = Compaction::auto();
        if let Some(fraction) = trigger_at {
            value = value.trigger_at(fraction);
        }
        if let Some(messages) = keep_recent {
            value = value.keep_recent(messages);
        }
        if let Some(model) = summary_model {
            value = value.summary_model(model);
        }
        checked(py, value.validate())?;
        Ok(Self { value })
    }

    /// No compaction.
    #[staticmethod]
    fn off() -> Self {
        Self {
            value: Compaction::Off,
        }
    }

    /// `"auto"`, `"off"` or `"custom"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match &self.value {
            Compaction::Off => "off",
            Compaction::Auto { .. } => "auto",
            _ => "custom",
        }
    }

    /// The fraction of the window that starts a compaction (`None` unless `auto`).
    #[getter]
    fn trigger_at(&self) -> Option<f32> {
        match &self.value {
            Compaction::Auto { trigger_at, .. } => Some(*trigger_at),
            _ => None,
        }
    }

    /// How many recent messages are kept as they are (`None` unless `auto`).
    #[getter]
    fn keep_recent(&self) -> Option<u32> {
        match &self.value {
            Compaction::Auto { keep_recent, .. } => Some(*keep_recent),
            _ => None,
        }
    }

    /// The model that writes the summary (`None`: the agent's).
    #[getter]
    fn summary_model(&self) -> Option<&str> {
        match &self.value {
            Compaction::Auto { summary_model, .. } => summary_model.as_deref(),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        match &self.value {
            Compaction::Off => "Compaction.off()".to_owned(),
            Compaction::Auto {
                trigger_at,
                keep_recent,
                summary_model,
            } => {
                let mut text = format!(
                    "Compaction.auto(trigger_at={}, keep_recent={keep_recent}",
                    repr_f32(*trigger_at)
                );
                if let Some(model) = summary_model {
                    let _ = write!(text, ", summary_model={model:?}");
                }
                text.push(')');
                text
            }
            other => format!("Compaction({other:?})"),
        }
    }
}

// ---- SummaryPolicy ----

/// How a finished run's summary is made for later runs: `SummaryPolicy.cut(..)` or
/// `SummaryPolicy.off()`.
#[pyclass(frozen, module = "stonetread", eq, name = "SummaryPolicy")]
#[derive(PartialEq)]
pub(crate) struct PySummaryPolicy {
    pub(crate) value: SummaryPolicy,
}

#[pymethods]
impl PySummaryPolicy {
    /// The request and the response, each cut to so many characters.
    #[staticmethod]
    #[pyo3(signature = (*, request_chars=None, response_chars=None))]
    fn cut(
        py: Python<'_>,
        #[pyo3(from_py_with = crate::convert::numeric)] request_chars: Option<u32>,
        #[pyo3(from_py_with = crate::convert::numeric)] response_chars: Option<u32>,
    ) -> PyResult<Self> {
        let mut value = SummaryPolicy::cut();
        if let Some(chars) = request_chars {
            value = value.request_chars(chars);
        }
        if let Some(chars) = response_chars {
            value = value.response_chars(chars);
        }
        checked(py, value.validate())?;
        Ok(Self { value })
    }

    /// No run summaries.
    #[staticmethod]
    fn off() -> Self {
        Self {
            value: SummaryPolicy::Off,
        }
    }

    /// `"cut"`, `"off"` or `"custom"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match &self.value {
            SummaryPolicy::Off => "off",
            SummaryPolicy::Cut { .. } => "cut",
            _ => "custom",
        }
    }

    /// How many characters of the request are kept (`None` unless `cut`).
    #[getter]
    fn request_chars(&self) -> Option<u32> {
        match &self.value {
            SummaryPolicy::Cut { request_chars, .. } => Some(*request_chars),
            _ => None,
        }
    }

    /// How many characters of the response are kept (`None` unless `cut`).
    #[getter]
    fn response_chars(&self) -> Option<u32> {
        match &self.value {
            SummaryPolicy::Cut { response_chars, .. } => Some(*response_chars),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        match &self.value {
            SummaryPolicy::Off => "SummaryPolicy.off()".to_owned(),
            SummaryPolicy::Cut {
                request_chars,
                response_chars,
            } => format!(
                "SummaryPolicy.cut(request_chars={request_chars}, response_chars={response_chars})"
            ),
            other => format!("SummaryPolicy({other:?})"),
        }
    }
}

// ---- ContextPolicy ----

/// What a run reads of its thread: the compaction and the run summary policies. A field left
/// out takes core's default.
#[pyclass(frozen, module = "stonetread", eq, name = "ContextPolicy")]
#[derive(PartialEq)]
pub(crate) struct PyContextPolicy {
    pub(crate) value: ContextPolicy,
}

#[pymethods]
impl PyContextPolicy {
    #[new]
    #[pyo3(signature = (compaction=None, run_summary=None, *, tool_result_limit=None))]
    fn new(
        py: Python<'_>,
        compaction: Option<&PyCompaction>,
        run_summary: Option<&PySummaryPolicy>,
        #[pyo3(from_py_with = crate::convert::numeric)] tool_result_limit: Option<usize>,
    ) -> PyResult<Self> {
        let mut value = ContextPolicy::new();
        if let Some(compaction) = compaction {
            value = value.compaction(compaction.value.clone());
        }
        if let Some(run_summary) = run_summary {
            value = value.run_summary(run_summary.value.clone());
        }
        if let Some(bytes) = tool_result_limit {
            value = value.tool_result_limit(bytes);
        }
        checked(py, value.validate())?;
        Ok(Self { value })
    }

    #[getter]
    fn tool_result_limit(&self) -> usize {
        self.value.tool_result_limit
    }

    /// The compaction policy.
    #[getter]
    fn compaction(&self) -> PyCompaction {
        PyCompaction {
            value: self.value.compaction.clone(),
        }
    }

    /// The run summary policy.
    #[getter]
    fn run_summary(&self) -> PySummaryPolicy {
        PySummaryPolicy {
            value: self.value.run_summary.clone(),
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "ContextPolicy(compaction={}, run_summary={}, tool_result_limit={})",
            self.compaction().__repr__(),
            self.run_summary().__repr__(),
            self.tool_result_limit()
        )
    }
}

// ---- OutputSpeed ----

/// How fast text is sent to the screens: `OutputSpeed.unlimited()` or
/// `OutputSpeed.chars_per_sec(chars, max_lag=..)`.
#[pyclass(frozen, module = "stonetread", eq, name = "OutputSpeed")]
#[derive(PartialEq)]
pub(crate) struct PyOutputSpeed {
    pub(crate) value: OutputSpeed,
}

#[pymethods]
impl PyOutputSpeed {
    /// As fast as the model writes.
    #[staticmethod]
    fn unlimited() -> Self {
        Self {
            value: OutputSpeed::Unlimited,
        }
    }

    /// At most `chars` characters a second; the text may fall behind the model by `max_lag`
    /// (seconds or a `timedelta`) before it catches up.
    #[staticmethod]
    #[pyo3(signature = (chars, *, max_lag=None))]
    fn chars_per_sec(
        py: Python<'_>,
        #[pyo3(from_py_with = crate::convert::numeric)] chars: f64,
        max_lag: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut value = OutputSpeed::chars_per_sec(chars);
        if let Some(lag) = convert::opt_duration(max_lag, "max_lag")? {
            value = value.max_lag(lag);
        }
        checked(py, value.validate())?;
        Ok(Self { value })
    }

    /// `"unlimited"` or `"chars_per_sec"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match self.value {
            OutputSpeed::Unlimited => "unlimited",
            OutputSpeed::CharsPerSec { .. } => "chars_per_sec",
        }
    }

    /// Characters a second (`None` when unlimited).
    #[getter]
    fn chars(&self) -> Option<f64> {
        match self.value {
            OutputSpeed::Unlimited => None,
            OutputSpeed::CharsPerSec { chars_per_sec, .. } => Some(chars_per_sec),
        }
    }

    /// How far the text may fall behind, in seconds (`None` when unlimited).
    #[getter]
    fn max_lag(&self) -> Option<f64> {
        match self.value {
            OutputSpeed::Unlimited => None,
            OutputSpeed::CharsPerSec { max_lag, .. } => Some(convert::secs(max_lag)),
        }
    }

    fn __repr__(&self) -> String {
        match self.value {
            OutputSpeed::Unlimited => "OutputSpeed.unlimited()".to_owned(),
            OutputSpeed::CharsPerSec {
                chars_per_sec,
                max_lag,
            } => format!(
                "OutputSpeed.chars_per_sec({chars_per_sec}, max_lag={})",
                convert::secs(max_lag)
            ),
        }
    }
}

// ---- ModelParams, ModelSpec ----

/// What is sent with each model request. `None` leaves a parameter to the model; `extra` is
/// sent as it is.
#[pyclass(frozen, module = "stonetread", eq, name = "ModelParams")]
#[derive(PartialEq)]
pub(crate) struct PyModelParams {
    pub(crate) value: ModelParams,
}

#[pymethods]
impl PyModelParams {
    #[new]
    #[pyo3(signature = (*, temperature=None, top_p=None, max_tokens=None, thinking=None, extra=None))]
    fn new(
        #[pyo3(from_py_with = crate::convert::numeric)] temperature: Option<f32>,
        #[pyo3(from_py_with = crate::convert::numeric)] top_p: Option<f32>,
        #[pyo3(from_py_with = crate::convert::numeric)] max_tokens: Option<u32>,
        thinking: Option<bool>,
        extra: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let extra = match extra {
            Some(extra) if !extra.is_none() => convert::to_json_object(extra, "extra")?,
            _ => serde_json::Map::new(),
        };
        let mut value = ModelParams::new();
        value.temperature = temperature;
        value.top_p = top_p;
        value.max_tokens = max_tokens;
        value.thinking = thinking;
        value.extra = extra;
        Ok(Self { value })
    }

    #[getter]
    fn temperature(&self) -> Option<f32> {
        self.value.temperature
    }

    #[getter]
    fn top_p(&self) -> Option<f32> {
        self.value.top_p
    }

    #[getter]
    fn max_tokens(&self) -> Option<u32> {
        self.value.max_tokens
    }

    #[getter]
    fn thinking(&self) -> Option<bool> {
        self.value.thinking
    }

    #[getter]
    fn extra<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        convert::map_to_py(py, &self.value.extra)
    }

    fn __repr__(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.value.temperature {
            parts.push(format!("temperature={}", repr_f32(t)));
        }
        if let Some(p) = self.value.top_p {
            parts.push(format!("top_p={}", repr_f32(p)));
        }
        if let Some(m) = self.value.max_tokens {
            parts.push(format!("max_tokens={m}"));
        }
        if let Some(t) = self.value.thinking {
            parts.push(format!("thinking={}", if t { "True" } else { "False" }));
        }
        if !self.value.extra.is_empty() {
            parts.push(format!(
                "extra={}",
                serde_json::Value::Object(self.value.extra.clone())
            ));
        }
        format!("ModelParams({})", parts.join(", "))
    }
}

const THINKING: &[(&str, Thinking)] = &[
    ("optional", Thinking::Optional),
    ("always", Thinking::Always),
    ("never", Thinking::Never),
];

fn thinking_name(thinking: Thinking) -> &'static str {
    THINKING
        .iter()
        .find(|(_, value)| *value == thinking)
        .map_or("optional", |(name, _)| *name)
}

/// What a provider knows about one model: its context window, its output speed, whether it
/// thinks, and the parameters sent with it.
#[pyclass(frozen, module = "stonetread", eq, name = "ModelSpec")]
#[derive(PartialEq)]
pub(crate) struct PyModelSpec {
    pub(crate) value: ModelSpec,
}

#[pymethods]
impl PyModelSpec {
    #[new]
    #[pyo3(signature = (*, context_window=None, output_speed=None, thinking=None, params=None))]
    fn new(
        py: Python<'_>,
        #[pyo3(from_py_with = crate::convert::numeric)] context_window: Option<u32>,
        output_speed: Option<&PyOutputSpeed>,
        thinking: Option<&str>,
        params: Option<&PyModelParams>,
    ) -> PyResult<Self> {
        let mut value = ModelSpec::new();
        if let Some(tokens) = context_window {
            value = value.context_window(tokens);
        }
        if let Some(speed) = output_speed {
            value = value.output_speed(speed.value);
        }
        if let Some(thinking) = thinking {
            value = value.thinking(convert::choice(py, "thinking", thinking, THINKING)?);
        }
        if let Some(params) = params {
            value = value.params(params.value.clone());
        }
        checked(py, value.validate())?;
        Ok(Self { value })
    }

    #[getter]
    fn context_window(&self) -> u32 {
        self.value.context_window
    }

    #[getter]
    fn output_speed(&self) -> Option<PyOutputSpeed> {
        self.value.output_speed.map(|value| PyOutputSpeed { value })
    }

    #[getter]
    fn thinking(&self) -> &'static str {
        thinking_name(self.value.thinking)
    }

    #[getter]
    fn params(&self) -> PyModelParams {
        PyModelParams {
            value: self.value.params.clone(),
        }
    }

    fn __repr__(&self) -> String {
        let mut text = format!(
            "ModelSpec(context_window={}, thinking={:?}",
            self.value.context_window,
            thinking_name(self.value.thinking)
        );
        if let Some(speed) = self.output_speed() {
            let _ = write!(text, ", output_speed={}", speed.__repr__());
        }
        if self.value.params != ModelParams::default() {
            let _ = write!(text, ", params={}", self.params().__repr__());
        }
        text.push(')');
        text
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyCompaction>()?;
    m.add_class::<PySummaryPolicy>()?;
    m.add_class::<PyContextPolicy>()?;
    m.add_class::<PyOutputSpeed>()?;
    m.add_class::<PyModelParams>()?;
    m.add_class::<PyModelSpec>()?;
    Ok(())
}
