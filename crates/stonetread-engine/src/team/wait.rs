//! Waiting is a caller-side admission condition. No queued conversation input,
//! worker lease, or execution slot exists until every required task succeeds.
use std::collections::{BTreeMap, HashSet};
use stonetread_core::{Author, MessageId, Result, ThreadId};

use super::{Engine, Inner, TaskHandle, TaskSnapshot, TaskStatus, decode, invalid, load, root_of};
use crate::wait::Waiter;

impl AsRef<str> for TaskHandle {
    fn as_ref(&self) -> &str {
        self.id()
    }
}

impl TaskHandle {
    /// Wait for this task, independently of other work in the conversation.
    /// As with [`Self::snapshot`], this is a trusted host view.
    pub async fn wait(&self) -> Result<TaskSnapshot> {
        let mut waiter = Waiter::tasks(&self.inner);
        loop {
            waiter.begin();
            if let Some(view) = waiter.read(self.snapshot()).await?
                && view.status.is_terminal()
            {
                return Ok(view);
            }
            waiter.pause().await?;
        }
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
        let tasks = wait_for_tasks(&self.inner, thread, ids, by, false).await?;
        self.check_task_files(thread, by, &tasks).await?;
        Ok(tasks)
    }

    /// Recheck files after filtering for the requester, just before delivering
    /// a snapshot. A watch can contain many answers, each with its own limit.
    #[doc(hidden)]
    pub async fn check_task_files(
        &self,
        thread: &ThreadId,
        by: &Author,
        tasks: &[TaskSnapshot],
    ) -> Result<()> {
        let mut checked = false;
        for task in tasks {
            let files: Vec<_> = task.attachments().cloned().collect();
            if !files.is_empty() {
                self.check_file_access(thread, by, &files).await?;
                checked = true;
            }
        }
        if checked {
            // The thread may have been deleted while the host checked access.
            crate::visibility::ensure_thread(&*self.inner.store, thread).await?;
        }
        Ok(())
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
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut waiter = Waiter::tasks(inner);
    loop {
        inner.open()?;
        waiter.begin();
        // One read per unresolved tree. A terminal snapshot never needs polling again.
        let mut remaining = BTreeMap::new();
        for (root, entries) in pending {
            let Some(row) = waiter.read(load(inner, root)).await? else {
                remaining.insert(root, entries);
                continue;
            };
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
        let visible = waiter
            .read(crate::visibility::ensure_thread(&*inner.store, thread))
            .await?;
        if pending.is_empty() && visible.is_some() {
            return Ok(results.into_iter().flatten().collect());
        }
        waiter.pause().await?;
    }
}
