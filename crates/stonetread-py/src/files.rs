//! Only pinned references cross message and tool boundaries. Bytes are exchanged
//! separately with the application's file store for one authorized operation.

use futures::future::BoxFuture;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyMemoryView, PySequence, PyString, PyTuple, PyType,
};
use stonetread::files::{FileContext, FilePurpose, FileStore, FileWrite, ProviderFile};
use stonetread::{ContentPart, Error, FileRef, Result, ToolOutput};

use crate::bridge::{self, Hook};
use crate::convert::Record;
use crate::runtime::Handed;
use crate::{convert, errors};

/// An immutable file revision. Possession of a reference grants no access.
#[derive(PartialEq, Eq, Hash)]
#[pyclass(frozen, module = "stonetread", eq, hash, name = "FileRef")]
pub(crate) struct PyFileRef(pub(crate) FileRef);

#[pymethods]
impl PyFileRef {
    #[new]
    fn new(
        py: Python<'_>,
        id: String,
        #[pyo3(from_py_with = convert::numeric)] revision: u32,
        name: String,
        mime_type: String,
        #[pyo3(from_py_with = convert::numeric)] size: u64,
    ) -> PyResult<Self> {
        FileRef::new(id, revision, name, mime_type, size)
            .map(Self)
            .map_err(|error| errors::to_py(py, &error))
    }

    #[getter]
    fn id(&self) -> &str {
        &self.0.id
    }
    #[getter]
    fn revision(&self) -> u32 {
        self.0.revision
    }
    #[getter]
    fn name(&self) -> &str {
        &self.0.name
    }
    #[getter]
    fn mime_type(&self) -> &str {
        &self.0.mime_type
    }
    #[getter]
    fn size(&self) -> u64 {
        self.0.size
    }
}

fn file_ref(value: &Bound<'_, PyAny>) -> PyResult<FileRef> {
    value
        .cast::<PyFileRef>()
        .map(|v| v.get().0.clone())
        .map_err(|_| PyTypeError::new_err("expected a FileRef"))
}

fn ordered<'py>(values: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    if values.is_instance_of::<PyString>()
        || values.is_instance_of::<PyBytes>()
        || values.is_instance_of::<PyByteArray>()
        || values.is_instance_of::<PyMemoryView>()
    {
        return Err(PyTypeError::new_err("expected a sequence of parts"));
    }
    // Snapshot mutable sequences before conversion, including on free-threaded Python.
    values.cast::<PySequence>()?.to_tuple()
}

pub(crate) fn files_from_py(values: &Bound<'_, PyAny>) -> PyResult<Vec<FileRef>> {
    ordered(values)?
        .iter()
        .map(|item| file_ref(&item))
        .collect()
}

pub(crate) fn files_to_py<'py, 'a>(
    py: Python<'py>,
    files: impl IntoIterator<Item = &'a FileRef>,
) -> PyResult<Bound<'py, PyTuple>> {
    let refs: Vec<_> = files.into_iter().cloned().map(PyFileRef).collect();
    PyTuple::new(py, refs)
}

pub(crate) fn parts_from_py(values: &Bound<'_, PyAny>) -> PyResult<Vec<ContentPart>> {
    ordered(values)?
        .iter()
        .map(|item| {
            if let Ok(text) = item.cast::<PyString>() {
                Ok(ContentPart::Text(convert::text(text)?))
            } else {
                file_ref(&item).map(ContentPart::File)
            }
        })
        .collect()
}

pub(crate) fn parts_to_py<'py>(
    py: Python<'py>,
    parts: &[ContentPart],
) -> PyResult<Bound<'py, PyTuple>> {
    let values = parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => Ok(PyString::new(py, text).into_any()),
            ContentPart::File(file) => Ok(Bound::new(py, PyFileRef(file.clone()))?.into_any()),
        })
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(py, values)
}

/// A tool result with independent selections for the answer and the next model call.
#[derive(PartialEq)]
#[pyclass(frozen, module = "stonetread", eq, name = "ToolOutput")]
pub(crate) struct PyToolOutput(pub(crate) ToolOutput);

#[pymethods]
impl PyToolOutput {
    #[new]
    #[pyo3(signature = (content, *, attachments=None, model_files=None))]
    fn new(
        #[pyo3(from_py_with = convert::text_arg)] content: String,
        attachments: Option<&Bound<'_, PyAny>>,
        model_files: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let mut output = ToolOutput::new(content);
        if let Some(files) = attachments {
            for file in files_from_py(files)? {
                output = output.attachment(file);
            }
        }
        if let Some(files) = model_files {
            for file in files_from_py(files)? {
                output = output.model_file(file);
            }
        }
        Ok(Self(output))
    }
    #[getter]
    fn content(&self) -> &str {
        &self.0.content
    }
    #[getter]
    fn attachments<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        files_to_py(py, &self.0.attachments)
    }
    #[getter]
    fn model_files<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        files_to_py(py, &self.0.model_files)
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyFileRef>()?;
    m.add_class::<PyToolOutput>()
}

fn context<'py>(py: Python<'py>, cx: &FileContext) -> PyResult<Bound<'py, PyAny>> {
    let purpose = match cx.purpose {
        FilePurpose::Admit => "admit",
        FilePurpose::Delegate => "delegate",
        FilePurpose::Model => "model",
        FilePurpose::Save => "save",
        FilePurpose::Publish => "publish",
        FilePurpose::Read => "read",
        _ => return Err(PyTypeError::new_err("unrecognized file operation")),
    };
    Record::new(py)
        .set("purpose", purpose)?
        .set("by", convert::author_to_py(py, &cx.by)?)?
        .set("agent", cx.agent.as_ref().map(stonetread::AgentKey::as_str))?
        .set("thread_id", convert::conversation_id(&cx.scope))?
        .set(
            "root_run_id",
            cx.scope.standalone_root().map(stonetread::RunId::as_str),
        )?
        .set("run_id", cx.run_id.as_ref().map(stonetread::RunId::as_str))?
        .set("team", convert::team_to_py(py, cx.team.as_ref())?)?
        .set(
            "tool_call_id",
            cx.tool_call_id.as_ref().map(stonetread::ToolCallId::as_str),
        )?
        .set("model", cx.model.as_deref())?
        .build("FileContext")
}

pub(crate) struct FileAdapter {
    authorize: Hook,
    read: Hook,
    save: Option<Hook>,
    resolve: Option<Hook>,
    import: Option<Hook>,
    lookup: Option<Hook>,
}

impl FileAdapter {
    pub(crate) fn bind(store: &Bound<'_, PyAny>, handed: &mut Handed) -> PyResult<Self> {
        if store.is_instance_of::<PyType>() {
            return Err(PyTypeError::new_err("file_store requires a store instance"));
        }
        let mut hook = |name: &str| -> PyResult<Option<Hook>> {
            let Some(method) = store.getattr_opt(name)? else {
                return Ok(None);
            };
            if !method.is_callable() {
                return Err(PyTypeError::new_err(format!(
                    "file_store.{name} must be callable"
                )));
            }
            Ok(Some(handed.hook(Hook::new(&method)?)))
        };
        Ok(Self {
            authorize: hook("authorize")?
                .ok_or_else(|| PyTypeError::new_err("file_store requires authorize(ctx, file)"))?,
            read: hook("read")?
                .ok_or_else(|| PyTypeError::new_err("file_store requires read(ctx, file)"))?,
            save: hook("save")?,
            resolve: hook("resolve")?,
            import: hook("import_file")?,
            lookup: hook("lookup")?,
        })
    }
}

/// Store exceptions and unexpected results can contain private bytes or URLs.
/// Never include them in a model error, persisted result, or log message.
fn call<'a, T, A, K>(
    hook: Option<&'a Hook>,
    cx: &FileContext,
    argument: A,
    take: K,
) -> BoxFuture<'a, Result<T>>
where
    T: Send + 'static,
    A: for<'py> FnOnce(Python<'py>) -> PyResult<Bound<'py, PyAny>> + Send + 'static,
    K: for<'py> FnOnce(&Bound<'py, PyAny>) -> PyResult<T> + Send + 'static,
{
    let cx = cx.clone();
    Box::pin(async move {
        let denied = || Error::invalid_argument("file unavailable or access denied");
        bridge::call_python(
            hook.ok_or_else(denied)?,
            move |py| PyTuple::new(py, [context(py, &cx)?, argument(py)?]),
            move |_, result| result.and_then(|value| take(&value)).ok(),
        )
        .await
        .map_err(|_| denied())?
        .ok_or_else(denied)
    })
}

impl FileStore for FileAdapter {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<()>> {
        let file = PyFileRef(file.clone());
        call(
            Some(&self.authorize),
            cx,
            move |py| Ok(Bound::new(py, file)?.into_any()),
            |value| {
                if value.cast::<PyBool>()?.is_true() {
                    Ok(())
                } else {
                    Err(PyTypeError::new_err("file access denied"))
                }
            },
        )
    }

    fn read<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        let size = file.size;
        let file = PyFileRef(file.clone());
        call(
            Some(&self.read),
            cx,
            move |py| Ok(Bound::new(py, file)?.into_any()),
            move |value| {
                let bytes = value.cast::<PyBytes>()?.as_bytes();
                if bytes.len() as u64 != size {
                    return Err(PyTypeError::new_err("unexpected file size"));
                }
                Ok(bytes.to_vec())
            },
        )
    }

    fn resolve<'a>(&'a self, cx: &'a FileContext, id: &'a str) -> BoxFuture<'a, Result<FileRef>> {
        let id = id.to_owned();
        call(
            self.resolve.as_ref(),
            cx,
            move |py| Ok(PyString::new(py, &id).into_any()),
            file_ref,
        )
    }

    fn save<'a>(
        &'a self,
        cx: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        let key = write.key.to_owned();
        let name = write.name.to_owned();
        let mime_type = write.mime_type.to_owned();
        let bytes = write.bytes.to_vec();
        call(
            self.save.as_ref(),
            cx,
            move |py| {
                Record::new(py)
                    .set("key", key)?
                    .set("name", name)?
                    .set("mime_type", mime_type)?
                    .set("bytes", PyBytes::new(py, &bytes))?
                    .build("FileWrite")
            },
            file_ref,
        )
    }

    fn import<'a>(
        &'a self,
        cx: &'a FileContext,
        source: ProviderFile<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        let key = source.key.to_owned();
        let provider = source.provider.to_owned();
        let id = source.id.to_owned();
        let container_id = source.container_id.map(str::to_owned);
        let name = source.name.to_owned();
        call(
            self.import.as_ref(),
            cx,
            move |py| {
                Record::new(py)
                    .set("key", key)?
                    .set("provider", provider)?
                    .set("id", id)?
                    .set("container_id", container_id)?
                    .set("name", name)?
                    .build("ProviderFile")
            },
            file_ref,
        )
    }

    fn lookup<'a>(
        &'a self,
        cx: &'a FileContext,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<FileRef>>> {
        let Some(hook) = self.lookup.as_ref() else {
            return Box::pin(async { Ok(None) });
        };
        let key = key.to_owned();
        call(
            Some(hook),
            cx,
            move |py| Ok(PyString::new(py, &key).into_any()),
            |value| {
                if value.is_none() {
                    Ok(None)
                } else {
                    file_ref(value).map(Some)
                }
            },
        )
    }
}
