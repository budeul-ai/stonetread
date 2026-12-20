//! Optional interfaces for an application's versioned artifacts.
//!
//! The runtime never chooses a backend, stores file contents in team state,
//! or grants access based on a reference. Apps can inject their own implementation
//! through `RuntimeBuilder::data`. Authenticate the requesting principal and check
//! the containing task before resolving a reference.
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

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

/// One immutable text revision. The host decides how to persist and authorize it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Edition {
    pub reference: ArtifactRef,
    pub content: String,
    pub saved_by: String,
    pub approved_by: Option<String>,
}

/// Transactional building block for a host-owned `ArtifactStore`. Serialize this
/// together with the host's task state, then publish the new value after commit.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct RevisionLog {
    entries: Vec<(String, Edition)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevisionError {
    Invalid,
    KeyConflict,
    StaleRevision,
    Full,
}

impl RevisionLog {
    /// Check the idempotency key before the optimistic version. Zero means create.
    pub fn append(
        &mut self,
        write: ArtifactWrite<'_>,
        expected: Option<u32>,
    ) -> Result<ArtifactRef, RevisionError> {
        if [write.task, write.key, write.name, write.saved_by]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(RevisionError::Invalid);
        }
        if let Some((_, old)) = self
            .entries
            .iter()
            .find(|(key, e)| e.reference.task_id == write.task && key == write.key)
        {
            if old.reference.name != write.name
                || old.content != write.content
                || old.saved_by != write.saved_by
                || old.approved_by.as_deref() != write.approved_by
            {
                return Err(RevisionError::KeyConflict);
            }
            return Ok(old.reference.clone());
        }
        let current = self
            .read(write.task, write.name, None)
            .map_or(0, |e| e.reference.revision);
        if expected.is_some_and(|r| r != current) {
            return Err(RevisionError::StaleRevision);
        }
        let reference = ArtifactRef {
            task_id: write.task.into(),
            name: write.name.into(),
            revision: current.checked_add(1).ok_or(RevisionError::Full)?,
        };
        self.entries.push((
            write.key.into(),
            Edition {
                reference: reference.clone(),
                content: write.content.into(),
                saved_by: write.saved_by.into(),
                approved_by: write.approved_by.map(str::to_owned),
            },
        ));
        Ok(reference)
    }

    /// All editions belonging to this task, newest first.
    pub fn revisions(&self, task: &str) -> impl Iterator<Item = &Edition> {
        self.entries
            .iter()
            .rev()
            .map(|(_, e)| e)
            .filter(move |e| e.reference.task_id == task)
    }

    #[must_use]
    pub fn read(&self, task: &str, name: &str, revision: Option<u32>) -> Option<&Edition> {
        self.revisions(task).find(|e| {
            e.reference.name == name && revision.is_none_or(|r| e.reference.revision == r)
        })
    }

    /// UTF-8 bytes held in strings, excluding serialization and allocation overhead.
    #[must_use]
    pub fn size_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|(key, e)| {
                key.len()
                    + e.reference.name.len()
                    + e.content.len()
                    + e.reference.task_id.len()
                    + e.saved_by.len()
                    + e.approved_by.as_ref().map_or(0, String::len)
            })
            .sum()
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;
    #[test]
    fn retry_after_restore_and_exact_reads() {
        let a = ArtifactWrite {
            task: "t",
            key: "a",
            name: "draft",
            content: "one",
            saved_by: "editor",
            approved_by: None,
        };
        let mut log = RevisionLog::default();
        let first = log.append(a, Some(0)).unwrap();
        let mut log: RevisionLog =
            serde_json::from_str(&serde_json::to_string(&log).unwrap()).unwrap();
        let b = ArtifactWrite {
            key: "b",
            content: "two",
            ..a
        };
        assert_eq!(log.append(b, Some(0)), Err(RevisionError::StaleRevision));
        assert_eq!(log.append(b, Some(1)).unwrap().revision, 2);
        assert_eq!(log.append(a, Some(0)).unwrap(), first);
        assert_eq!(
            log.append(ArtifactWrite { key: "a", ..b }, None),
            Err(RevisionError::KeyConflict)
        );
        assert_eq!(log.read("t", "draft", Some(1)).unwrap().content, "one");
        assert!(log.read("t", "draft", Some(3)).is_none());
        assert!(log.read("other", "draft", None).is_none());
        assert_eq!(
            log.append(ArtifactWrite { task: "other", ..a }, Some(0))
                .unwrap()
                .revision,
            1
        );
        assert_eq!(
            log.revisions("t")
                .map(|e| e.reference.revision)
                .collect::<Vec<_>>(),
            [2, 1]
        );
        assert_eq!(log.read("t", "draft", None).unwrap().content, "two");
    }
}
