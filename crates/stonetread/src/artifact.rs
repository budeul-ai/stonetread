//! Optional interfaces for an application's versioned artifacts.
//!
//! The runtime never chooses a backend, stores file contents in team state,
//! or grants access based on a reference. Apps can inject their own implementation
//! through `RuntimeBuilder::data`. A binary store can also implement [`FileArtifacts`]
//! and register [`ArtifactFiles`] with [`crate::RuntimeBuilder::file_store`].
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::files::{FileContext, FilePurpose, FileStore, FileWrite};
use crate::{Error, FileRef, MAX_FILE_BYTES};

/// An immutable, application-scoped edition. The task identifier belongs to
/// the app and may also represent a conversation. A reference is not a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactRef {
    pub task_id: String,
    pub name: String,
    pub revision: u32,
}

/// The app derives the idempotency key and attribution from the authorized
/// tool context. The default payload is text. Binary backends may use `[u8]`.
pub struct ArtifactWrite<'a, Content: ?Sized = str> {
    pub task: &'a str,
    pub key: &'a str,
    pub name: &'a str,
    pub content: &'a Content,
    pub saved_by: &'a str,
    pub approved_by: Option<&'a str>,
}

impl<Content: ?Sized> Copy for ArtifactWrite<'_, Content> {}
impl<Content: ?Sized> Clone for ArtifactWrite<'_, Content> {
    fn clone(&self) -> Self {
        *self
    }
}

/// Host-provided storage. Commit a receipt and edition together. The same
/// task and key replay the original reference only for an identical write.
pub trait ArtifactStore<Content: ?Sized = str>: Send + Sync {
    type Artifact;
    /// The error returned by the configured storage backend.
    type StorageError;

    fn save<'a>(
        &'a self,
        write: ArtifactWrite<'a, Content>,
    ) -> BoxFuture<'a, Result<ArtifactRef, Self::StorageError>>;

    /// The most recent edition of each name in the authorized task.
    fn list<'a>(
        &'a self,
        task: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Self::Artifact>, Self::StorageError>>;

    /// An explicit revision must never fall back to the latest on a miss.
    fn read<'a>(
        &'a self,
        task: &'a str,
        name: &'a str,
        revision: Option<u32>,
    ) -> BoxFuture<'a, Result<Option<Self::Artifact>, Self::StorageError>>;
}

/// The host's authorized destination and attribution for a private binary write.
pub struct ArtifactTarget {
    /// Stable object ID. Never reuse it for a replacement with the same name.
    pub id: String,
    /// The destination validated for this request.
    pub task_id: String,
    /// The principal the host records as the writer.
    pub saved_by: String,
    /// A separate approver if the host verified one.
    pub approved_by: Option<String>,
}

/// Opt a binary artifact store into the runtime's file operations.
/// The application owns the mapping between object IDs and artifact editions.
pub trait FileArtifacts: ArtifactStore<[u8]> {
    /// Check the current principal, scope, purpose and all metadata against
    /// the pinned object ID and revision. The edition must carry the file's
    /// name and exact revision. Do not select the latest version by name.
    fn authorize_file<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, crate::Result<ArtifactRef>>;

    /// Return the stored object's own metadata and bytes.
    fn unpack(artifact: Self::Artifact) -> crate::Result<(FileRef, Vec<u8>)>;

    /// Authorize a private write. Preserve the ID and media type with the
    /// edition and receipt in [`ArtifactStore::save`]. The default is read-only.
    fn prepare_write<'a>(
        &'a self,
        _cx: &'a FileContext,
        _write: FileWrite<'a>,
    ) -> BoxFuture<'a, crate::Result<ArtifactTarget>> {
        Box::pin(async { Err(unavailable()) })
    }

    /// Resolve a lost save reply by its original key and authorized scope.
    /// Without a receipt, the runtime cannot confirm the write.
    fn lookup<'a>(
        &'a self,
        _cx: &'a FileContext,
        _key: &'a str,
    ) -> BoxFuture<'a, crate::Result<Option<FileRef>>> {
        Box::pin(async { Ok(None) })
    }
}

/// Supply a binary [`ArtifactStore`] to [`crate::RuntimeBuilder::file_store`].
///
/// ```
/// use stonetread::{Runtime, RuntimeBuilder, artifact::{ArtifactFiles, FileArtifacts}};
///
/// fn with_artifacts(store: impl FileArtifacts + 'static) -> RuntimeBuilder {
///     Runtime::builder().file_store(ArtifactFiles::new(store))
/// }
/// ```
pub struct ArtifactFiles<S>(S);

fn unavailable() -> Error {
    Error::invalid_argument("artifact unavailable or access denied")
}

impl<S: FileArtifacts> ArtifactFiles<S> {
    /// Use the host's existing store, authorization checks and receipts.
    pub fn new(store: S) -> Self {
        Self(store)
    }

    async fn edition(&self, cx: &FileContext, file: &FileRef) -> crate::Result<ArtifactRef> {
        file.validate()?;
        let edition = self
            .0
            .authorize_file(cx, file)
            .await
            .map_err(|_| unavailable())?;
        if edition.task_id.is_empty()
            || edition.revision != file.revision
            || edition.name != file.name
        {
            return Err(unavailable());
        }
        Ok(edition)
    }
}

impl<S: FileArtifacts + 'static> FileStore for ArtifactFiles<S> {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { self.edition(cx, file).await.map(|_| ()) })
    }

    fn read<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, crate::Result<Vec<u8>>> {
        Box::pin(async move {
            let edition = self.edition(cx, file).await?;
            let artifact = self
                .0
                .read(&edition.task_id, &edition.name, Some(edition.revision))
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?;
            let (stored, bytes) = S::unpack(artifact).map_err(|_| unavailable())?;
            if stored != *file || bytes.len() as u64 != file.size {
                return Err(unavailable());
            }
            Ok(bytes)
        })
    }

    fn save<'a>(
        &'a self,
        cx: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, crate::Result<FileRef>> {
        Box::pin(async move {
            if cx.purpose != FilePurpose::Save || write.bytes.len() > MAX_FILE_BYTES {
                return Err(unavailable());
            }
            FileRef::validate_metadata(write.name, write.mime_type)?;
            let target = self
                .0
                .prepare_write(cx, write)
                .await
                .map_err(|_| unavailable())?;
            FileRef::validate_id(&target.id)?;
            if target.task_id.is_empty() {
                return Err(unavailable());
            }
            let saved = self
                .0
                .save(ArtifactWrite {
                    task: &target.task_id,
                    key: write.key,
                    name: write.name,
                    content: write.bytes,
                    saved_by: &target.saved_by,
                    approved_by: target.approved_by.as_deref(),
                })
                .await
                .map_err(|_| unavailable())?;
            let file = FileRef::new(
                target.id,
                saved.revision,
                write.name,
                write.mime_type,
                write.bytes.len() as u64,
            )?;
            if saved.task_id != target.task_id || saved != self.edition(cx, &file).await? {
                return Err(unavailable());
            }
            Ok(file)
        })
    }

    fn lookup<'a>(
        &'a self,
        cx: &'a FileContext,
        key: &'a str,
    ) -> BoxFuture<'a, crate::Result<Option<FileRef>>> {
        Box::pin(async move {
            if cx.purpose != FilePurpose::Save {
                return Err(unavailable());
            }
            let file = self.0.lookup(cx, key).await.map_err(|_| unavailable())?;
            if let Some(file) = &file {
                self.authorize(cx, file).await?;
            }
            Ok(file)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{Author, RunStart, model::ModelToolContext};

    fn pinned() -> FileRef {
        FileRef::new("object-7", 0, "report.csv", "text/csv", 2).unwrap()
    }

    fn edition() -> ArtifactRef {
        ArtifactRef {
            task_id: "task-1".into(),
            name: pinned().name,
            revision: 0,
        }
    }

    struct Archive {
        stored: Option<(FileRef, Vec<u8>)>,
        key: Mutex<Option<String>>,
        lose_reply: bool,
    }

    impl ArtifactStore<[u8]> for Archive {
        type Artifact = (FileRef, Vec<u8>);
        type StorageError = ();

        fn save<'a>(
            &'a self,
            write: ArtifactWrite<'a, [u8]>,
        ) -> BoxFuture<'a, Result<ArtifactRef, ()>> {
            Box::pin(async move {
                assert_eq!(write.task, "task-1");
                assert_eq!(write.name, "report.csv");
                assert_eq!(
                    (write.saved_by, write.approved_by),
                    ("editor", Some("owner"))
                );
                assert!(!write.key.is_empty());
                assert!(self.key.lock().unwrap().replace(write.key.into()).is_none());
                if self.lose_reply {
                    Err(())
                } else {
                    assert_eq!(write.content, b"12");
                    Ok(edition())
                }
            })
        }

        fn list<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<Self::Artifact>, ()>> {
            panic!("never list the latest editions")
        }

        fn read<'a>(
            &'a self,
            task: &'a str,
            name: &'a str,
            revision: Option<u32>,
        ) -> BoxFuture<'a, Result<Option<Self::Artifact>, ()>> {
            assert_eq!((task, name, revision), ("task-1", "report.csv", Some(0)));
            Box::pin(async move { Ok(self.stored.clone()) })
        }
    }

    impl FileArtifacts for Archive {
        fn authorize_file<'a>(
            &'a self,
            cx: &'a FileContext,
            file: &'a FileRef,
        ) -> BoxFuture<'a, crate::Result<ArtifactRef>> {
            Box::pin(async move {
                if cx.by != Author::user("owner") || file != &pinned() {
                    return Err(Error::invalid_argument("private backend detail"));
                }
                Ok(edition())
            })
        }

        fn unpack(artifact: Self::Artifact) -> crate::Result<(FileRef, Vec<u8>)> {
            Ok(artifact)
        }

        fn prepare_write<'a>(
            &'a self,
            cx: &'a FileContext,
            write: FileWrite<'a>,
        ) -> BoxFuture<'a, crate::Result<ArtifactTarget>> {
            assert_eq!(cx.by, Author::user("owner"));
            assert_eq!(write.mime_type, "text/csv");
            Box::pin(async {
                Ok(ArtifactTarget {
                    task_id: edition().task_id,
                    id: pinned().id,
                    saved_by: "editor".into(),
                    approved_by: Some("owner".into()),
                })
            })
        }

        fn lookup<'a>(
            &'a self,
            _: &'a FileContext,
            key: &'a str,
        ) -> BoxFuture<'a, crate::Result<Option<FileRef>>> {
            assert_eq!(self.key.lock().unwrap().as_deref(), Some(key));
            Box::pin(async { Ok(Some(pinned())) })
        }
    }

    #[tokio::test]
    async fn binary_reads_require_current_access_and_the_exact_pinned_object() {
        let mut store = ArtifactFiles::new(Archive {
            stored: Some((pinned(), b"12".to_vec())),
            key: Mutex::default(),
            lose_reply: false,
        });
        let mut cx = FileContext::new(
            &"thread".into(),
            &Author::user("owner"),
            None,
            FilePurpose::Read,
        );
        assert_eq!(store.read(&cx, &pinned()).await.unwrap(), b"12");
        for replacement in [
            Some((
                FileRef {
                    id: "replacement".into(),
                    ..pinned()
                },
                b"12".to_vec(),
            )),
            Some((
                FileRef {
                    revision: 1,
                    ..pinned()
                },
                b"12".to_vec(),
            )),
            Some((pinned(), b"123".to_vec())),
            None,
        ] {
            store.0.stored = replacement;
            assert!(store.read(&cx, &pinned()).await.is_err());
        }
        cx.by = Author::user("another");
        let denied = store.authorize(&cx, &pinned()).await.unwrap_err();
        assert!(!denied.message().contains("private backend detail"));
    }

    #[tokio::test]
    async fn binary_writes_forward_the_original_key_and_reconcile_lost_acknowledgements() {
        for (lost, bytes, succeeds) in [
            (false, b"12", true),
            (true, b"12", true),
            (true, b"99", false),
        ] {
            let store = Arc::new(ArtifactFiles::new(Archive {
                stored: Some((pinned(), b"12".to_vec())),
                key: Mutex::default(),
                lose_reply: lost,
            }));
            let start = RunStart::new(
                "thread".into(),
                "run".into(),
                "editor".into(),
                Some(Author::user("owner")),
                1,
            );
            let cx =
                ModelToolContext::for_step(Arc::new(start)).with_files(store.clone(), "mock", 1);
            let saved = cx
                .save_file(0, "report.csv", "text/csv", bytes.to_vec())
                .await;
            assert_eq!(saved.ok(), succeeds.then(pinned));
            assert!(store.0.key.lock().unwrap().is_some());
        }
    }

    /// `derive` would ask the content itself to be `Copy`, which text is not.
    #[test]
    fn a_text_write_can_be_reused_for_a_retry() {
        let write = ArtifactWrite {
            task: "task",
            key: "call",
            name: "draft",
            content: "text",
            saved_by: "editor",
            approved_by: None,
        };
        let retry = write;
        assert_eq!((write.key, write.content), (retry.key, retry.content));
    }
}
