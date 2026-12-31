use super::{PyChecked, PyStored, optional, stored};
use crate::{errors, store::PyMysqlStore};
use pyo3::{prelude::*, types::PyList};
use std::sync::Arc;
use stonetread::{
    AgentKey, Author, RunStart,
    definition::{
        AgentRead, AgentRevision, AgentSource, AgentStore, MemoryAgents, RunDefinitionRead,
    },
    store::MysqlStore,
};

fn revision_type(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    py.import("stonetread._definitions")?
        .getattr("AgentRevision")
}

fn as_revision<'py>(class: &Bound<'py, PyAny>, row: AgentRevision) -> PyResult<Bound<'py, PyAny>> {
    class.call1((
        row.key.as_str(),
        row.revision,
        row.spec.map(super::PySpec),
        row.changed_by,
        time::OffsetDateTime::from(row.changed_at),
    ))
}

#[derive(Clone)]
enum Backend {
    Memory(MemoryAgents),
    Mysql(String, Arc<tokio::sync::OnceCell<MysqlStore>>),
}
#[pyclass(frozen, module = "stonetread.definition", name = "AgentStore")]
#[derive(Clone)]
pub(crate) struct PyAgents(Backend);

impl PyAgents {
    pub(crate) fn memory(agents: MemoryAgents) -> Self {
        Self(Backend::Memory(agents))
    }
    pub(crate) fn mysql(store: &PyMysqlStore) -> Self {
        let (url, cell) = store.parts();
        Self(Backend::Mysql(url, cell))
    }
    async fn store(&self) -> stonetread::Result<Box<dyn AgentStore>> {
        match &self.0 {
            Backend::Memory(agents) => Ok(Box::new(agents.clone())),
            Backend::Mysql(url, cell) => {
                Ok(Box::new(PyMysqlStore::connected(url, cell).await?.agents()))
            }
        }
    }
}
impl AgentSource for PyAgents {
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move { self.store().await?.get_for_run(start).await })
    }
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move { self.store().await?.get(key).await })
    }
}
#[pymethods]
impl PyAgents {
    #[new]
    fn new() -> Self {
        Self::memory(MemoryAgents::new())
    }
    fn get<'py>(&self, py: Python<'py>, key: String) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                Ok(AgentSource::get(&this, &key.into())
                    .await
                    .map_err(stonetread::Error::from)?)
            },
            optional,
        )
    }
    /// Install immutable drafts in order. A retry reuses identical revisions.
    fn install<'py>(
        &self,
        py: Python<'py>,
        drafts: Vec<Py<PyChecked>>,
        by: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        let checked = drafts.into_iter().map(|v| v.get().0.clone()).collect();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .install(checked, &Author::new(by))
                    .await?)
            },
            |py, rows| {
                let out = PyList::empty(py);
                for row in rows {
                    out.append(stored(py, row)?)?;
                }
                Ok(out.into_any())
            },
        )
    }
    fn create<'py>(
        &self,
        py: Python<'py>,
        agent: &PyChecked,
        by: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        let checked = agent.0.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .create(checked, &Author::new(by))
                    .await?)
            },
            stored,
        )
    }
    fn update<'py>(
        &self,
        py: Python<'py>,
        agent: &PyChecked,
        expected: String,
        by: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        let checked = agent.0.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .update(checked, &expected, &Author::new(by))
                    .await?)
            },
            stored,
        )
    }
    fn delete<'py>(
        &self,
        py: Python<'py>,
        key: String,
        expected: String,
        by: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .delete(&key.into(), &expected, &Author::new(by))
                    .await?)
            },
            errors::none,
        )
    }
    #[pyo3(signature=(after=None,limit=50))]
    fn list<'py>(
        &self,
        py: Python<'py>,
        after: Option<String>,
        limit: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .list(after.map(AgentKey::from).as_ref(), limit)
                    .await?)
            },
            |py, rows| {
                let out = PyList::empty(py);
                for row in rows {
                    out.append(Bound::new(py, PyStored(row))?)?;
                }
                Ok(out.into_any())
            },
        )
    }
    /// Read exact revisions in input order. Missing and retired keys give None.
    fn active_revisions<'py>(
        &self,
        py: Python<'py>,
        pins: Vec<(String, String)>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                let pins = pins
                    .into_iter()
                    .map(|(key, id)| (key.into(), id))
                    .collect::<Vec<_>>();
                Ok(this.store().await?.active_revisions(&pins).await?)
            },
            |py, rows| {
                let out = PyList::empty(py);
                for row in rows {
                    out.append(optional(py, row)?)?;
                }
                Ok(out.into_any())
            },
        )
    }
    /// Read the exact revision. A missing revision returns None. A deletion has spec=None.
    fn get_revision<'py>(
        &self,
        py: Python<'py>,
        key: String,
        revision: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .get_revision(&key.into(), &revision)
                    .await?)
            },
            |py, row| match row {
                Some(r) => as_revision(&revision_type(py)?, r),
                None => Ok(py.None().into_bound(py)),
            },
        )
    }
    #[pyo3(signature=(key,before=None,limit=50))]
    fn history<'py>(
        &self,
        py: Python<'py>,
        key: String,
        before: Option<String>,
        limit: u32,
    ) -> PyResult<Bound<'py, PyAny>> {
        let this = self.clone();
        errors::coroutine(
            py,
            async move {
                Ok(this
                    .store()
                    .await?
                    .history(&key.into(), before.as_deref(), limit)
                    .await?)
            },
            |py, rows| {
                let out = PyList::empty(py);
                let revision = revision_type(py)?;
                for row in rows {
                    out.append(as_revision(&revision, row)?)?;
                }
                Ok(out.into_any())
            },
        )
    }
}
