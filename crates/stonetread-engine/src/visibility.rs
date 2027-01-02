//! Read-side deletion checks shared with the SDK. A thread tombstone survives
//! the purge, even when the reader already has a copy of a private run.
use crate::body::StoreReads;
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

/// Recheck the tombstones of a batch after all reads and policy callbacks.
/// Unused conversations do not have a head yet.
pub async fn ensure_threads(store: &dyn Store, threads: &[ThreadId]) -> Result<()> {
    if threads.is_empty() {
        return Ok(());
    }
    let mut scopes = threads.iter().map(ExecutionScope::from).collect::<Vec<_>>();
    scopes.sort_unstable();
    scopes.dedup();
    for head in store.thread_heads(&scopes).await? {
        if head.deleted_at.is_some() && scopes.binary_search(&head.scope).is_ok() {
            return Err(Error::new(
                ErrorCode::ThreadDeleted,
                format!("thread `{}` is deleted", head.scope),
            ));
        }
    }
    Ok(())
}

// A private journal is attached only through its persisted task or
// delegation. An unrelated conversation can have the same textual ID.
pub(crate) fn run_thread(run: &RunRecord) -> Option<&ThreadId> {
    run.scope
        .conversation_id()
        .or_else(|| run.request.team.as_ref().map(|link| &link.thread))
        .or_else(|| run.request.subagent_parent.as_ref()?.conversation_id())
}

/// Recheck the owning conversation after assembling a result, including
/// when the run itself comes from a private execution scope.
pub async fn ensure_run(store: &dyn Store, run: &RunRecord) -> Result<()> {
    if let Some(thread) = run_thread(run) {
        ensure_thread(store, thread).await?;
    }
    Ok(())
}

// Long reads (wait and messages) check the owning thread after assembling
// their view. Match the exact identity first without a second Run lookup.
pub(crate) async fn load_record(store: &StoreReads, run: &RunRef) -> Result<Option<RunRecord>> {
    run.scope.validate()?;
    run.run_id.validate()?;
    let Some(record) = store.run(run).await? else {
        return Ok(None);
    };
    if record.scope != run.scope || record.run_id != run.run_id {
        return Err(Error::store("unexpected run identity"));
    }
    Ok(Some(record))
}

pub(crate) async fn find_run(store: &StoreReads, run: &RunRef) -> Result<Option<RunRecord>> {
    let Some(record) = load_record(store, run).await? else {
        return Ok(None);
    };
    store.ensure_visible(&record).await?;
    Ok(Some(record))
}

pub(crate) async fn read_run(store: &StoreReads, run: &RunRef) -> Result<RunRecord> {
    find_run(store, run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))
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
