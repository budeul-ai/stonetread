//! The stores: `MemoryStore()` and `MysqlStore(url)`.

use std::sync::Arc;

use pyo3::prelude::*;
use stonetread::{MemoryStore, store::MysqlStore};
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
    fn agents(&self) -> crate::definition::PyAgents {
        crate::definition::PyAgents::memory(self.store.agents())
    }

    #[new]
    fn new() -> PyResult<Self> {
        let _tokio = crate::rt::handle()?.enter();
        Ok(Self {
            store: MemoryStore::new(),
        })
    }

    #[allow(clippy::unused_self)] // a Python method
    fn __repr__(&self) -> &'static str {
        "MemoryStore()"
    }
}

/// The store on MySQL. It connects when the Runtime starts (or at `migrate()`), and keeps that
/// pool for the Runtime: a constructor cannot await.
#[pyclass(frozen, module = "stonetread.store", name = "MysqlStore")]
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
    fn agents(&self) -> crate::definition::PyAgents {
        crate::definition::PyAgents::mysql(self)
    }

    #[new]
    fn new(url: String) -> PyResult<Self> {
        crate::rt::handle()?;
        Ok(Self {
            url,
            connected: Arc::new(OnceCell::new()),
        })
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

    #[allow(clippy::unused_self)] // Python method.
    fn __repr__(&self) -> &'static str {
        "MysqlStore(...)"
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyMemoryStore>()?;
    m.add_class::<PyMysqlStore>()?;
    Ok(())
}
