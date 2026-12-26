//! Observe only the turn reserved for one private input.
use super::{TaskHandle, TaskInputKey, TaskInputReceipt, TaskInputStatus, root_of};
use crate::visibility;
use serde::{Deserialize, Serialize};
use stonetread_core::{
    Author, ExecutionScope, MessageQuery, Result, Role, RunId, RunRef, RunStatus,
};

/// A receipt and the facts still available for its original reservation.
/// Several inputs can share a run. Its output cannot establish which inputs
/// the model used, whether a request succeeded, or whether a tool had an effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TaskInputObservation {
    /// The same scheduler record returned by [`TaskHandle::input_receipt`].
    pub receipt: TaskInputReceipt,
    /// The reserved run's own status, if admitted and still retained.
    pub run_status: Option<RunStatus>,
    /// A successful run has a complete, nonempty assistant answer in its journal.
    /// An intermediate tool call, a partial message and another run never count.
    pub has_output: bool,
}

impl TaskHandle {
    /// Observe one steering message or event as the original requester.
    /// The application authenticates the caller and checks conversation access.
    ///
    /// Returns `None` for an unknown key. A missing or pruned run leaves the
    /// receipt intact with no status and `has_output == false`. This read never
    /// follows a continuation, retries an input or returns any message content.
    /// A store must support requester-scoped task journals for scheduled inputs.
    pub async fn input_observation(
        &self,
        by: &Author,
        key: TaskInputKey,
    ) -> Result<Option<TaskInputObservation>> {
        let store = self.inner.store.as_ref();
        visibility::ensure_thread(store, &self.thread).await?;
        let Some(receipt) = self.input_receipt(by, key).await? else {
            return Ok(None);
        };
        let (run_status, has_output) = match (&receipt.status, &receipt.run_id) {
            (TaskInputStatus::Scheduled, Some(run)) => self.observe_input_run(by, run).await?,
            _ => (None, false),
        };
        // Deletion can race the private journal and message reads.
        visibility::ensure_thread(store, &self.thread).await?;
        Ok(Some(TaskInputObservation {
            receipt,
            run_status,
            has_output,
        }))
    }

    async fn observe_input_run(
        &self,
        by: &Author,
        run: &RunId,
    ) -> Result<(Option<RunStatus>, bool)> {
        let store = self.inner.store.as_ref();
        let Some(journal) = store.task_journal(&self.thread, &self.id, by).await? else {
            return Ok((None, false));
        };
        // A different task may have reused this very instance.
        if !journal.run_ids.contains(run) {
            return Ok((None, false));
        }
        let scope = ExecutionScope::standalone(&RunId::from(&journal.instance_id));
        let Some(record) = store.run(&RunRef::new(&scope, run)).await? else {
            return Ok((None, false));
        };
        if record.scope != scope
            || &record.run_id != run
            || record.requested_by.as_ref() != Some(by)
            || record.request.team.as_ref().is_none_or(|link| {
                link.thread != self.thread
                    || link.task != self.id
                    || link.root != root_of(&self.id)
                    || link.instance != journal.instance_id
            })
        {
            return Ok((None, false));
        }
        let has_output = record.status == RunStatus::Succeeded
            && store
                .messages(&MessageQuery::new(&scope).run(run).roles([Role::Assistant]))
                .await?
                .iter()
                .any(|m| {
                    m.run_id.as_ref() == Some(run)
                        && m.role == Role::Assistant
                        && m.is_public_task_text()
                });
        Ok((Some(record.status), has_output))
    }
}
