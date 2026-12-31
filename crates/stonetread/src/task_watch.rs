//! Coalescing, owner-scoped task snapshots backed by the thread's existing watch.
use std::fmt;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::{Stream, StreamExt, stream};
use stonetread_engine::Engine;

use crate::{Author, Error, ErrorCode, Result, Runtime, TaskSnapshot, ThreadId};

/// The latest tasks of one requester, including their workers and finished tasks.
/// The initial snapshot can be empty. Rapid changes may appear in a single update.
/// Errors (including thread deletion and shutdown) are yielded once, then the watch ends.
/// Dropping a watch only stops observation.
pub struct TaskWatch {
    updates: stream::BoxStream<'static, Result<Vec<TaskSnapshot>>>,
}

impl fmt::Debug for TaskWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskWatch").finish_non_exhaustive()
    }
}

impl TaskWatch {
    /// Cancel safe. The watch retains a pending read even if this future is dropped.
    pub async fn next(&mut self) -> Option<Result<Vec<TaskSnapshot>>> {
        self.updates.next().await
    }
}

impl Stream for TaskWatch {
    type Item = Result<Vec<TaskSnapshot>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.updates.poll_next_unpin(cx)
    }
}

fn deleted(thread: &ThreadId) -> Error {
    Error::new(
        ErrorCode::ThreadDeleted,
        format!("thread `{thread}` is deleted"),
    )
}

async fn owned(engine: &Engine, thread: &ThreadId, by: &Author) -> Result<Vec<TaskSnapshot>> {
    let mut tasks = engine.tasks(thread).await?;
    tasks.retain(|task| task.requested_by.as_deref() == Some(by.id()));
    Ok(tasks)
}

impl Runtime {
    /// Follow one authenticated requester's private task status, progress and results.
    /// The application must check access to the conversation and authenticate `by`.
    /// Each call registers before reading the first snapshot. Reconnect by calling again.
    /// File access is checked on every delivery. A denial ends the watch with an error.
    pub async fn watch_tasks(&self, thread: &ThreadId, by: &Author) -> Result<TaskWatch> {
        by.validate()?;
        let watch = crate::agui::watch(self, [thread]).await?;
        let engine = self.task_watch_engine();
        let first = owned(&engine, thread, by).await?;
        engine.check_task_files(thread, by, &first).await?;
        let state = (watch, engine, by.clone(), first, Some(thread.clone()));
        // Keep the consumed notification and its snapshot read in the same stream
        // state, so select! cancellation cannot skip the final transition.
        let changes = stream::try_unfold(
            state,
            |(mut watch, engine, owner, previous, initial)| async move {
                if let Some(thread) = initial {
                    // The first poll can follow registration by an arbitrary interval.
                    engine.check_task_files(&thread, &owner, &previous).await?;
                    return Ok(Some((
                        previous.clone(),
                        (watch, engine, owner, previous, None),
                    )));
                }
                while let Some(change) = watch.next().await {
                    let change = change?;
                    if change.deleted {
                        return Err(deleted(&change.thread_id));
                    }
                    let next = owned(&engine, &change.thread_id, &owner).await?;
                    if next != previous {
                        engine
                            .check_task_files(&change.thread_id, &owner, &next)
                            .await?;
                        return Ok(Some((next.clone(), (watch, engine, owner, next, None))));
                    }
                }
                Ok(None)
            },
        );
        Ok(TaskWatch {
            updates: changes.boxed(),
        })
    }
}
