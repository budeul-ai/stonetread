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

#[cfg(test)]
mod tests {
    use super::*;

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
