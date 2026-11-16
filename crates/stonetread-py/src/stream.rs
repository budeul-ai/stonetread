//! The native iterators behind `subscribe`, `sse` and `watch` (phase 9 brief 2.11). Each await
//! hands over every item that is ready, up to 64: the first awaited, the rest taken with
//! `now_or_never`. They read the facade's streams through `futures::Stream` (`StreamExt::next`),
//! which keeps its state in the stream, so a dropped `__anext__` loses nothing (8.G17).

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, Stream, StreamExt};
use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyList};
use stonetread::{
    Error, Frame, Subscribe, Subscription, ThreadId, ThreadUpdated, ThreadWatch, agui,
};
use tokio::sync::Mutex;

use crate::convert::{self, Record};
use crate::errors::{self, Failure};
use crate::runtime::Facade;

/// The most items handed over by one await.
const BATCH: usize = 64;

/// The silence after which `sse()` sends a comment, as the Rust `agui::sse` does (phase 6 2.9).
const KEEP_ALIVE: Duration = Duration::from_secs(15);

const KEEP_ALIVE_COMMENT: &[u8] = b": keep-alive\n\n";

/// Where a native iterator is: not opened yet (the facade stream opens at the first
/// `__anext__`), open, ending with an error that is raised next, or ended.
enum State<S> {
    Unopened,
    Open(Pin<Box<S>>),
    Failed(Error),
    Ended,
}

fn stop() -> Failure {
    Failure::Python(PyStopAsyncIteration::new_err(()))
}

/// Takes the first item (already awaited) and every ready one after it, up to `BATCH`. Returns
/// the items and the state that follows.
fn ready_after<S, T>(stream: &mut Pin<Box<S>>, first: T) -> (Vec<T>, Option<State<S>>)
where
    S: Stream<Item = stonetread::Result<T>>,
{
    let mut items = vec![first];
    while items.len() < BATCH {
        match stream.next().now_or_never() {
            Some(Some(Ok(item))) => items.push(item),
            // The items before the error are handed over; the error is raised next.
            Some(Some(Err(error))) => return (items, Some(State::Failed(error))),
            Some(None) => return (items, Some(State::Ended)),
            None => break,
        }
    }
    (items, None)
}

/// The next batch of a stream behind `state`, opening it with `open` the first time.
async fn next_batch<S, T, O, F>(state: &Mutex<State<S>>, open: O) -> Result<Vec<T>, Failure>
where
    S: Stream<Item = stonetread::Result<T>> + Send,
    O: FnOnce() -> F,
    F: Future<Output = stonetread::Result<S>>,
{
    let mut guard = state.lock().await;
    if matches!(*guard, State::Unopened) {
        *guard = State::Open(Box::pin(open().await?));
    }
    let stream = match &mut *guard {
        State::Open(stream) => stream,
        State::Failed(_) => {
            let State::Failed(error) = std::mem::replace(&mut *guard, State::Ended) else {
                return Err(stop());
            };
            return Err(Failure::Facade(error));
        }
        State::Unopened | State::Ended => return Err(stop()),
    };
    match stream.next().await {
        None => {
            *guard = State::Ended;
            Err(stop())
        }
        Some(Err(error)) => {
            *guard = State::Ended;
            Err(Failure::Facade(error))
        }
        Some(Ok(first)) => {
            let (items, next) = ready_after(stream, first);
            if let Some(next) = next {
                *guard = next;
            }
            Ok(items)
        }
    }
}

fn frame_to_py<'py>(py: Python<'py>, frame: &Frame) -> PyResult<Bound<'py, PyAny>> {
    Record::new(py)
        .set("seq", frame.seq)?
        .set("event", convert::serialized(py, &frame.event)?)?
        .build("Frame")
}

fn checked_thread(py: Python<'_>, thread: &str) -> PyResult<ThreadId> {
    ThreadId::parse(thread).map_err(|error| errors::to_py(py, &error))
}

/// The frames of a subscription, in batches (`Runtime.subscribe` yields them one by one).
#[pyclass(frozen, module = "stonetread", name = "SubscriptionBatches")]
pub(crate) struct SubscriptionBatches {
    facade: Arc<Facade>,
    thread: ThreadId,
    at: Subscribe,
    state: Arc<Mutex<State<Subscription>>>,
}

impl SubscriptionBatches {
    pub(crate) fn new(facade: Arc<Facade>, thread: &str, at: Subscribe) -> PyResult<Self> {
        Python::attach(|py| {
            Ok(Self {
                facade,
                thread: checked_thread(py, thread)?,
                at,
                state: Arc::new(Mutex::new(State::Unopened)),
            })
        })
    }
}

#[pymethods]
impl SubscriptionBatches {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        let facade = self.facade.clone();
        let thread = self.thread.clone();
        let at = self.at;
        errors::awaitable(
            py,
            async move {
                next_batch(&state, || async move {
                    facade.get()?.subscribe(&thread, at).await
                })
                .await
            },
            |py, frames: Vec<Frame>| {
                let list = PyList::empty(py);
                for frame in &frames {
                    list.append(frame_to_py(py, frame)?)?;
                }
                Ok(list.into_any())
            },
        )
    }
}

/// The same frames as SSE text: per await, every ready frame written as the Rust `Sse` writes it
/// (`agui::frame`), or a keep-alive comment after 15 s without one.
#[pyclass(frozen, module = "stonetread", name = "SseChunks")]
pub(crate) struct SseChunks {
    facade: Arc<Facade>,
    thread: ThreadId,
    at: Subscribe,
    state: Arc<Mutex<State<Subscription>>>,
}

impl SseChunks {
    pub(crate) fn new(facade: Arc<Facade>, thread: &str, at: Subscribe) -> PyResult<Self> {
        Python::attach(|py| {
            Ok(Self {
                facade,
                thread: checked_thread(py, thread)?,
                at,
                state: Arc::new(Mutex::new(State::Unopened)),
            })
        })
    }
}

async fn next_chunk(
    state: &Mutex<State<Subscription>>,
    facade: Arc<Facade>,
    thread: ThreadId,
    at: Subscribe,
) -> Result<Vec<u8>, Failure> {
    let mut guard = state.lock().await;
    if matches!(*guard, State::Unopened) {
        *guard = State::Open(Box::pin(facade.get()?.subscribe(&thread, at).await?));
    }
    let stream = match &mut *guard {
        State::Open(stream) => stream,
        State::Failed(_) => {
            let State::Failed(error) = std::mem::replace(&mut *guard, State::Ended) else {
                return Err(stop());
            };
            return Err(Failure::Facade(error));
        }
        State::Unopened | State::Ended => return Err(stop()),
    };
    // A dropped `next()` loses nothing: the subscription keeps its state (8.G17).
    let Ok(next) = tokio::time::timeout(KEEP_ALIVE, stream.next()).await else {
        return Ok(KEEP_ALIVE_COMMENT.to_vec());
    };
    match next {
        None => {
            *guard = State::Ended;
            Err(stop())
        }
        Some(Err(error)) => {
            *guard = State::Ended;
            Err(Failure::Facade(error))
        }
        Some(Ok(first)) => {
            let (frames, next) = ready_after(stream, first);
            if let Some(next) = next {
                *guard = next;
            }
            let mut text = String::new();
            for frame in &frames {
                text.push_str(&agui::frame(frame));
            }
            Ok(text.into_bytes())
        }
    }
}

#[pymethods]
impl SseChunks {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        let facade = self.facade.clone();
        let thread = self.thread.clone();
        let at = self.at;
        errors::awaitable(
            py,
            async move { next_chunk(&state, facade, thread, at).await },
            |py, chunk: Vec<u8>| Ok(PyBytes::new(py, &chunk).into_any()),
        )
    }
}

/// The updates of watched threads, in batches (`Runtime.watch` yields them one by one).
#[pyclass(frozen, module = "stonetread", name = "WatchBatches")]
pub(crate) struct WatchBatches {
    facade: Arc<Facade>,
    threads: Vec<ThreadId>,
    state: Arc<Mutex<State<ThreadWatch>>>,
}

impl WatchBatches {
    pub(crate) fn new(facade: Arc<Facade>, threads: &[String]) -> PyResult<Self> {
        Python::attach(|py| {
            let threads = threads
                .iter()
                .map(|thread| checked_thread(py, thread))
                .collect::<PyResult<_>>()?;
            Ok(Self {
                facade,
                threads,
                state: Arc::new(Mutex::new(State::Unopened)),
            })
        })
    }
}

#[pymethods]
impl WatchBatches {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let state = self.state.clone();
        let facade = self.facade.clone();
        let threads = self.threads.clone();
        errors::awaitable(
            py,
            async move {
                next_batch(&state, || async move { facade.get()?.watch(threads).await }).await
            },
            |py, updates: Vec<ThreadUpdated>| {
                let list = PyList::empty(py);
                for update in &updates {
                    list.append(
                        Record::new(py)
                            .set("thread_id", update.thread_id.as_str())?
                            .set("last_event_seq", update.last_event_seq)?
                            .build("ThreadUpdated")?,
                    )?;
                }
                Ok(list.into_any())
            },
        )
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<SubscriptionBatches>()?;
    m.add_class::<SseChunks>()?;
    m.add_class::<WatchBatches>()?;
    Ok(())
}
