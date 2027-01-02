//! Eager stream registration and one native read per Python stream item.

use std::sync::Arc;
use std::time::Duration;

use futures::{Stream, StreamExt};
use http::{HeaderMap, HeaderValue};
use pyo3::exceptions::{PyStopAsyncIteration, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};
use stonetread::{
    Author, RunRef, ThreadId, agui, agui::RunTextCursor, agui::RunTextEvent, agui::RunTextStream,
    agui::Subscribe, agui::Subscription, agui::ThreadWatch, task::TaskWatch,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::convert::{self, Record};
use crate::errors::{self, Failure};
use crate::runtime::Facade;

const KEEP_ALIVE: Duration = Duration::from_secs(15);
const KEEP_ALIVE_COMMENT: &[u8] = b": keep-alive\n\n";

fn stop() -> Failure {
    Failure::Python(PyStopAsyncIteration::new_err(()))
}

struct StreamState<S> {
    stream: Mutex<Option<S>>,
    closed: CancellationToken,
}

impl<S: Send + 'static> StreamState<S> {
    fn new(stream: Option<S>) -> Arc<Self> {
        Arc::new(Self {
            stream: Mutex::new(stream),
            closed: CancellationToken::new(),
        })
    }

    fn open<'py>(
        self: &Arc<Self>,
        py: Python<'py>,
        open: impl Future<Output = stonetread::Result<S>> + Send + 'static,
    ) -> PyResult<Bound<'py, PyAny>> {
        let state = self.clone();
        errors::awaitable(
            py,
            async move {
                let mut slot = state.stream.lock().await;
                tokio::select! {
                    biased;
                    () = state.closed.cancelled() => Err(stop()),
                    stream = open => {
                        *slot = Some(stream?);
                        Ok(())
                    }
                }
            },
            errors::none,
        )
    }

    async fn next<T>(&self) -> Result<T, Failure>
    where
        S: Stream<Item = stonetread::Result<T>> + Unpin,
    {
        let mut slot = self.stream.lock().await;
        let stream = slot.as_mut().ok_or_else(stop)?;
        let next = tokio::select! {
            biased;
            () = self.closed.cancelled() => None,
            next = stream.next() => next,
        };
        match next {
            Some(Ok(item)) => Ok(item),
            Some(Err(error)) => {
                slot.take();
                Err(error.into())
            }
            None => {
                slot.take();
                Err(stop())
            }
        }
    }

    fn close<'py>(self: &Arc<Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        crate::rt::check_process()?;
        self.closed.cancel();
        let state = self.clone();
        errors::awaitable(
            py,
            async move {
                state.stream.lock().await.take();
                Ok(())
            },
            errors::none,
        )
    }

    fn abandon(self: &Arc<Self>) {
        if crate::rt::forked() {
            // The copied subscription may hold locks owned by threads absent from this child.
            std::mem::forget(self.clone());
        } else {
            self.closed.cancel();
        }
    }
}

pub(crate) type Opening<'py, S> = (S, Bound<'py, PyAny>);

/// Shared by standalone frame and SSE streams and an already opened atomic response.
#[pyclass(frozen, module = "stonetread._native")]
pub(crate) struct ResponseSubscription {
    state: Arc<StreamState<Subscription>>,
}

impl ResponseSubscription {
    pub(crate) fn new(stream: Subscription) -> Self {
        Self {
            state: StreamState::new(Some(stream)),
        }
    }

    pub(crate) fn open<'py>(
        py: Python<'py>,
        facade: Arc<Facade>,
        thread: &str,
        at: Subscribe,
    ) -> PyResult<Opening<'py, Self>> {
        let thread = ThreadId::parse(thread).map_err(|error| errors::to_py(py, &error))?;
        let state = StreamState::new(None);
        let opening = state.open(py, async move {
            agui::subscribe(&facade.get()?, &thread, at).await
        })?;
        Ok((Self { state }, opening))
    }

    pub(crate) fn task(
        py: Python<'_>,
        facade: Arc<Facade>,
        thread: ThreadId,
        task_id: String,
        by: Author,
        after: Option<u64>,
    ) -> PyResult<Opening<'_, Self>> {
        let at = after.map_or_else(Subscribe::beginning, Subscribe::after);
        let state = StreamState::new(None);
        let opening = state.open(py, async move {
            agui::subscribe_task(&facade.get()?, &thread, &task_id, &by, at).await
        })?;
        Ok((Self { state }, opening))
    }
}

impl Drop for ResponseSubscription {
    fn drop(&mut self) {
        self.state.abandon();
    }
}

#[pymethods]
impl ResponseSubscription {
    fn next_frame<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        errors::awaitable(py, async move { state.next().await }, |py, frame| {
            Record::new(py)
                .set("seq", frame.seq)?
                .set(
                    "event",
                    convert::serialized(
                        py,
                        &serde_json::from_str::<serde_json::Value>(&frame.text())
                            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?,
                    )?,
                )?
                .build("Frame")
        })
    }

    fn next_sse<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        errors::awaitable(
            py,
            async move {
                match tokio::time::timeout(KEEP_ALIVE, state.next()).await {
                    Err(_) => Ok(KEEP_ALIVE_COMMENT.to_vec()),
                    Ok(Ok(frame)) => Ok(agui::frame(&frame).into_bytes()),
                    Ok(Err(Failure::Facade(error))) => {
                        tracing::warn!(%error, "a subscription failed; its SSE stream ends");
                        Err(stop())
                    }
                    Ok(Err(error)) => Err(error),
                }
            },
            |py, bytes: Vec<u8>| Ok(PyBytes::new(py, &bytes).into_any()),
        )
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.state.close(py)
    }
}

fn run_text_event_to_py(py: Python<'_>, event: RunTextEvent) -> PyResult<Bound<'_, PyAny>> {
    let mut record = Record::new(py);
    if let Some(cursor) = event.cursor() {
        let value = Record::new(py)
            .set(
                "run",
                convert::run_ref_to_py(py, &RunRef::new(&cursor.scope, &cursor.run_id))?,
            )?
            .set("seq", cursor.seq)?
            .build("RunTextCursor")?;
        record = record.set("cursor", value)?;
    }
    match event {
        RunTextEvent::Start { message_id, .. } => record
            .set("kind", "start")?
            .set("message_id", message_id.as_str())?,
        RunTextEvent::Delta {
            message_id, delta, ..
        } => record
            .set("kind", "delta")?
            .set("message_id", message_id.as_str())?
            .set("delta", delta)?,
        RunTextEvent::End {
            message_id,
            incomplete,
            ..
        } => record
            .set("kind", "end")?
            .set("message_id", message_id.as_str())?
            .set("incomplete", incomplete)?,
        RunTextEvent::Finished { status } => record
            .set("kind", "finished")?
            .set("status", status.as_str())?,
    }
    .build("RunTextEvent")
}

#[pyclass(frozen, module = "stonetread._native")]
pub(crate) struct RunTextSubscription {
    state: Arc<StreamState<RunTextStream>>,
}

impl RunTextSubscription {
    pub(crate) fn open(
        py: Python<'_>,
        facade: Arc<Facade>,
        run: RunRef,
        by: Author,
        after: Option<RunTextCursor>,
    ) -> PyResult<Opening<'_, Self>> {
        let state = StreamState::new(None);
        let opening = state.open(py, async move {
            agui::subscribe_run_text(&facade.get()?, &run, &by, after.as_ref()).await
        })?;
        Ok((Self { state }, opening))
    }
}

impl Drop for RunTextSubscription {
    fn drop(&mut self) {
        self.state.abandon();
    }
}

#[pymethods]
impl RunTextSubscription {
    fn next_event<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        errors::awaitable(py, async move { state.next().await }, run_text_event_to_py)
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.state.close(py)
    }
}

#[pyclass(frozen, module = "stonetread._native")]
pub(crate) struct WatchSubscription {
    state: Arc<StreamState<ThreadWatch>>,
}

impl WatchSubscription {
    pub(crate) fn open<'py>(
        py: Python<'py>,
        facade: Arc<Facade>,
        threads: &[String],
    ) -> PyResult<Opening<'py, Self>> {
        let threads = threads
            .iter()
            .map(|thread| ThreadId::parse(thread).map_err(|error| errors::to_py(py, &error)))
            .collect::<PyResult<Vec<_>>>()?;
        let state = StreamState::new(None);
        let opening = state.open(
            py,
            async move { agui::watch(&facade.get()?, threads).await },
        )?;
        Ok((Self { state }, opening))
    }
}

impl Drop for WatchSubscription {
    fn drop(&mut self) {
        self.state.abandon();
    }
}

#[pymethods]
impl WatchSubscription {
    fn next_update<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        errors::awaitable(py, async move { state.next().await }, |py, update| {
            Record::new(py)
                .set("thread_id", update.thread_id.as_str())?
                .set("last_event_seq", update.last_event_seq)?
                .set("deleted", update.deleted)?
                .build("ThreadUpdated")
        })
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.state.close(py)
    }
}

/// Owner validation, filtering and change detection belong to the Rust task watch.
#[pyclass(frozen, module = "stonetread._native")]
pub(crate) struct TaskSubscription {
    state: Arc<StreamState<TaskWatch>>,
}

impl TaskSubscription {
    pub(crate) fn open(
        py: Python<'_>,
        facade: Arc<Facade>,
        thread: ThreadId,
        by: Author,
        task_id: Option<String>,
    ) -> PyResult<Opening<'_, Self>> {
        let state = StreamState::new(None);
        let opening = state.open(py, async move {
            let runtime = facade.get()?;
            match task_id {
                Some(id) => runtime.watch_task(&thread, &id, &by).await,
                None => runtime.watch_tasks(&thread, &by).await,
            }
        })?;
        Ok((Self { state }, opening))
    }
}

impl Drop for TaskSubscription {
    fn drop(&mut self) {
        self.state.abandon();
    }
}

#[pymethods]
impl TaskSubscription {
    fn next_tasks<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        errors::awaitable(
            py,
            async move { state.next().await },
            crate::tasks::snapshots_to_py,
        )
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.state.close(py)
    }
}

/// Parse an ASGI Last-Event-ID header value using the Rust SSE parser.
#[pyfunction]
#[pyo3(signature = (header))]
fn last_event_id(header: Option<&Bound<'_, PyAny>>) -> PyResult<Option<u64>> {
    let Some(header) = header else {
        return Ok(None);
    };
    let bytes = if let Ok(bytes) = header.cast::<PyBytes>() {
        bytes.as_bytes()
    } else if let Ok(text) = header.cast::<PyString>() {
        let Ok(text) = text.to_str() else {
            return Ok(None);
        };
        text.as_bytes()
    } else {
        return Err(PyTypeError::new_err(
            "Last-Event-ID must be str, bytes or None",
        ));
    };
    let Ok(value) = HeaderValue::from_bytes(bytes) else {
        return Ok(None);
    };
    let mut headers = HeaderMap::new();
    headers.insert("last-event-id", value);
    Ok(agui::last_event_id(&headers))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ResponseSubscription>()?;
    m.add_class::<RunTextSubscription>()?;
    m.add_class::<WatchSubscription>()?;
    m.add_class::<TaskSubscription>()?;
    m.add_function(wrap_pyfunction!(last_event_id, m)?)?;
    Ok(())
}
