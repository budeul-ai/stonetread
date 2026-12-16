//! Waiting is a caller-side admission condition. No queued conversation input,
//! worker lease, or execution slot exists until every required task succeeds.
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use stonetread_core::{Author, MessageId, Result, ThreadId};

use super::{Engine, Inner, TaskHandle, TaskSnapshot, TaskStatus, decode, invalid, load, root_of};

impl AsRef<str> for TaskHandle {
    fn as_ref(&self) -> &str {
        self.id()
    }
}

impl Engine {
    /// Wait for this requester's tasks. The returned snapshots follow input order.
    pub async fn wait_tasks(
        &self,
        thread: &ThreadId,
        ids: &[String],
        by: &Author,
    ) -> Result<Vec<TaskSnapshot>> {
        wait_for_tasks(&self.inner, thread, ids, by, false).await
    }
}

pub(crate) async fn wait_for_tasks(
    inner: &Inner,
    thread: &ThreadId,
    ids: &[String],
    by: &Author,
    require_success: bool,
) -> Result<Vec<TaskSnapshot>> {
    thread.validate()?;
    by.validate()?;
    let mut seen = HashSet::new();
    let mut pending = BTreeMap::<_, Vec<_>>::new();
    for (index, id) in ids.iter().enumerate() {
        MessageId::from(id).validate()?;
        if !seen.insert(id) {
            return Err(invalid("duplicate task in wait list"));
        }
        pending.entry(root_of(id)).or_default().push((index, id));
    }
    let mut results = vec![None; ids.len()];
    let mut changed = inner.changed.subscribe();
    while !pending.is_empty() {
        inner.open()?;
        changed.mark_unchanged();
        // One read per unresolved tree. A terminal snapshot never needs polling again.
        let mut remaining = BTreeMap::new();
        for (root, entries) in pending {
            let row = load(inner, root).await?;
            let team = decode(&row)?;
            if &row.thread != thread || team.by.id() != by.id() {
                return Err(invalid("unknown task"));
            }
            let mut unfinished = Vec::new();
            for (index, id) in entries {
                let task = &team.job(id)?.view;
                if task.status.is_terminal() {
                    if require_success && task.status != TaskStatus::Completed {
                        return Err(invalid(&format!(
                            "required task {id} ended with {:?}",
                            task.status
                        )));
                    }
                    results[index] = Some(task.clone());
                } else {
                    unfinished.push((index, id));
                }
            }
            if !unfinished.is_empty() {
                remaining.insert(root, unfinished);
            }
        }
        pending = remaining;
        if !pending.is_empty() {
            let _ = tokio::time::timeout(Duration::from_millis(500), changed.changed()).await;
        }
    }
    Ok(results.into_iter().flatten().collect())
}
