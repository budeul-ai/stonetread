//! Read-side deletion checks shared with the SDK. A thread tombstone survives
//! the purge, even when the reader already has a copy of a private run.
use stonetread_core::{
    Error, ErrorCode, ExecutionScope, Result, RunRecord, RunRef, Store, ThreadId,
};

pub(crate) async fn is_deleted(store: &dyn Store, thread: &ThreadId) -> Result<bool> {
    let scope = ExecutionScope::from(thread);
    Ok(store
        .thread_heads(std::slice::from_ref(&scope))
        .await?
        .iter()
        .any(|head| head.scope == scope && head.deleted_at.is_some()))
}

/// Check after assembling the view. An empty, never-used conversation is
/// readable, as is an archived one. Avoid loading the shared state payload.
pub async fn ensure_thread(store: &dyn Store, thread: &ThreadId) -> Result<()> {
    if is_deleted(store, thread).await? {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{thread}` is deleted"),
        ));
    }
    Ok(())
}

/// Only persisted links connect a private run to a conversation. An independent
/// operation may share its textual ID with an unrelated deleted thread.
pub async fn ensure_run(store: &dyn Store, run: &RunRecord) -> Result<()> {
    let thread = run
        .scope
        .conversation_id()
        .or_else(|| run.request.team.as_ref().map(|link| &link.thread))
        .or_else(|| run.request.subagent_parent.as_ref()?.conversation_id());
    if let Some(thread) = thread {
        ensure_thread(store, thread).await?;
    }
    Ok(())
}

pub(crate) async fn read_run(store: &dyn Store, run: &RunRef) -> Result<RunRecord> {
    let record = store
        .run(run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))?;
    ensure_run(store, &record).await?;
    Ok(record)
}

impl crate::engine::Inner {
    /// Check tombstones before a missing question is mistaken for a normal
    /// closed one. The answer transaction repeats this check under lock.
    pub(crate) async fn ensure_not_closed(&self, thread: &ThreadId) -> Result<()> {
        if let Some(row) = self.store.thread(&ExecutionScope::from(thread)).await? {
            if row.deleted_at.is_some() {
                return Err(Error::new(ErrorCode::ThreadDeleted, "thread was deleted"));
            }
            if row.archived_at.is_some() {
                return Err(Error::new(ErrorCode::ThreadArchived, "thread was archived"));
            }
        }
        Ok(())
    }
}
