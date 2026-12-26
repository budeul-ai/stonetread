//! Conversation-wide lifecycle. Foreground cancellation leaves independent
//! task trees alone. Archival preserves reads, while deletion fences them
//! before the first chunk of the purge.
use super::Engine;
use crate::{body::RunSignals, settings::PURGE_ROWS};
use stonetread_core::{CancelTarget, ErrorCode, ExecutionScope, Result};

impl Engine {
    /// api.md `cancel_thread`: every run of the thread. A thread that does not exist yet is
    /// `Ok(())`: there is nothing to stop.
    pub async fn cancel_thread(&self, scope: &ExecutionScope) -> Result<()> {
        self.cancel_foreground(scope).await?;
        self.stop_teams(scope.validate_conversation()?).await
    }

    /// Stop the foreground and blocking delegations without stopping independent tasks.
    pub async fn cancel_foreground(&self, scope: &ExecutionScope) -> Result<()> {
        self.inner.open()?;
        scope.validate_conversation()?;
        let outcome = match self
            .inner
            .questions
            .cancel(CancelTarget::Thread(scope.clone()))
            .await
        {
            Ok(outcome) => outcome,
            // A thread that does not exist yet has nothing to stop.
            Err(error) if error.code() == ErrorCode::ThreadNotFound => {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        self.stopped(&outcome);
        crate::subagents::stop_children(
            &self.inner,
            crate::subagents::Stopped::Thread(scope),
            &outcome.closed_questions,
        )
        .await;
        Ok(())
    }

    /// api.md `archive_thread`: no run starts in it any more.
    pub async fn archive_thread(&self, scope: &ExecutionScope) -> Result<()> {
        self.inner.open()?;
        let thread = scope.validate_conversation()?;
        // The store closes the parked calls with the thread (core K6); nothing carries an
        // archived thread on, so their sub-agents are stopped.
        let outcome = self.inner.questions.archive_thread(scope).await?;
        self.stop_teams(thread).await?;
        crate::subagents::stop_children(
            &self.inner,
            crate::subagents::Stopped::Thread(scope),
            &outcome.closed_questions,
        )
        .await;
        Ok(())
    }

    /// api.md `delete_thread`: marks the thread and stops it, then purges its contents in
    /// chunks until nothing is left. Called again on a deleted thread, it purges what is left
    /// (storage.md "보관과 삭제"). The purge starts only once the mark succeeded: on a thread
    /// that is not deleted it would be refused.
    pub async fn delete_thread(&self, scope: &ExecutionScope) -> Result<()> {
        self.inner.open()?;
        let thread = scope.validate_conversation()?;
        // A delete can be retried after any chunk. Once marked, neither a
        // task revision nor the original set of linked runs is required.
        if crate::visibility::is_deleted(&*self.inner.store, thread).await? {
            return self.purge_deleted(scope).await;
        }
        // The runs held here in the thread lose their writes to the delete: they say so (D30).
        // Marked before the mark is stored, so no write fenced out by it is told otherwise.
        let held: Vec<RunSignals> = self
            .inner
            .lease
            .runs()
            .iter()
            .filter(|run| &run.scope == scope)
            .filter_map(|run| self.inner.lease.signals(run))
            .collect();
        let mark = |deleted| {
            for signals in &held {
                signals.mark_thread_deleted(deleted);
            }
        };
        // Another worker can complete the mark during the stop scan.
        if let Err(error) = self.stop_teams(thread).await
            && error.code() != ErrorCode::ThreadDeleted
        {
            return Err(error);
        }
        let children = crate::subagents::waiting_children(&self.inner, scope).await;
        mark(true);
        let outcome = match self.inner.questions.delete_thread(scope).await {
            Ok(outcome) => outcome,
            Err(error) => {
                mark(false);
                return Err(error);
            }
        };
        self.stopped(&outcome);
        for child in children {
            crate::subagents::stop_child(&self.inner, &child).await;
        }
        self.purge_deleted(scope).await
    }

    async fn purge_deleted(&self, scope: &ExecutionScope) -> Result<()> {
        while self.inner.store.purge_thread(scope, PURGE_ROWS).await? {}
        Ok(())
    }
}
