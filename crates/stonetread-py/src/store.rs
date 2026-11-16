//! The stores (phase 9 brief 3.4): `MemoryStore()` and `MysqlStore(url)`.

use std::sync::Arc;

use pyo3::prelude::*;
use stonetread::{MemoryStore, MysqlStore};
use tokio::sync::OnceCell;

use crate::errors::{self, Failure};

/// The store in memory, for tests and small demos. Two Runtimes given the same `MemoryStore`
/// share its state, as two processes share one database.
#[pyclass(frozen, module = "stonetread", name = "MemoryStore")]
pub(crate) struct PyMemoryStore {
    pub(crate) store: MemoryStore,
}

#[pymethods]
impl PyMemoryStore {
    #[new]
    fn new() -> Self {
        let _tokio = pyo3_async_runtimes::tokio::get_runtime().enter();
        Self {
            store: MemoryStore::new(),
        }
    }

    #[allow(clippy::unused_self)] // a Python method
    fn __repr__(&self) -> &'static str {
        "MemoryStore()"
    }
}

/// The store on MySQL. It connects when the Runtime starts (or at `migrate()`), and keeps that
/// pool for the Runtime: a constructor cannot await.
#[pyclass(frozen, module = "stonetread", name = "MysqlStore")]
pub(crate) struct PyMysqlStore {
    url: String,
    connected: Arc<OnceCell<MysqlStore>>,
}

impl PyMysqlStore {
    /// The store, connected once (`MysqlStore::connect`); later calls reuse the pool.
    pub(crate) async fn connected(
        url: &str,
        cell: &OnceCell<MysqlStore>,
    ) -> stonetread::Result<MysqlStore> {
        cell.get_or_try_init(|| MysqlStore::connect(url))
            .await
            .cloned()
    }

    /// The URL and the cell the connection is kept in.
    pub(crate) fn parts(&self) -> (String, Arc<OnceCell<MysqlStore>>) {
        (self.url.clone(), self.connected.clone())
    }
}

#[pymethods]
impl PyMysqlStore {
    #[new]
    fn new(url: String) -> Self {
        Self {
            url,
            connected: Arc::new(OnceCell::new()),
        }
    }

    /// Applies the schema migrations not applied yet (connecting first if needed). Several
    /// processes may call it at once; they run one after the other.
    fn migrate<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let (url, cell) = self.parts();
        errors::coroutine(
            py,
            async move {
                let store = Self::connected(&url, &cell).await?;
                store.migrate().await.map_err(Failure::from)
            },
            errors::none,
        )
    }

    fn __repr__(&self) -> String {
        format!("MysqlStore({:?})", redacted(&self.url))
    }
}

/// The URL without its password, for a `repr` that may end up in a log.
fn redacted(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "...".to_owned();
    };
    match rest.split_once('@') {
        Some((credentials, host)) => {
            let user = credentials.split(':').next().unwrap_or_default();
            format!("{scheme}://{user}:***@{host}")
        }
        None => url.to_owned(),
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMemoryStore>()?;
    m.add_class::<PyMysqlStore>()?;
    Ok(())
}
