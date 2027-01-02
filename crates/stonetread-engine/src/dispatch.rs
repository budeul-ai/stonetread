//! A dispatch lives in the store. Handles only observe or stop it.
use crate::{Engine, engine::validate_messages, queue};
use stonetread_core::{
    CancelTarget, DispatchPlan, DispatchSnapshot, DispatchStatus, ExecutionScope, Message,
    MessageId, MessageQuery, Result, Role, ThreadId,
};

/// Reopenable with a thread ID and the original user message ID.
#[derive(Debug, Clone)]
pub struct DispatchHandle {
    engine: Engine,
    thread: ThreadId,
    id: MessageId,
    /// True if this handle was obtained from an existing admission.
    pub replayed: bool,
}
impl Engine {
    /// Admit one user message and all of its steps in a single transaction.
    #[tracing::instrument(name="stonetread.dispatch",skip_all,fields(steps=plan.agents().len()))]
    pub async fn dispatch(
        &self,
        thread: &ThreadId,
        message: Message,
        plan: DispatchPlan,
    ) -> Result<DispatchHandle> {
        self.inner.open()?;
        validate_messages(std::slice::from_ref(&message))?;
        crate::files::admit(
            &self.inner,
            &ExecutionScope::from(thread),
            message.author.as_ref(),
            None,
            std::slice::from_ref(&message),
        )
        .await?;
        let events = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
        let receipt = self
            .inner
            .store
            .record_dispatch(thread, message, plan, &events)
            .await?;
        if let Some(run) = receipt.queued {
            queue::admitted_handle(&self.inner, run, receipt.replayed).await?;
        }
        Ok(DispatchHandle {
            engine: self.clone(),
            thread: thread.clone(),
            id: receipt.snapshot.message_id,
            replayed: receipt.replayed,
        })
    }

    /// Reserve a plan for each new ordinary message, in the same transaction as replies.
    pub async fn dispatch_input(
        &self,
        thread: &ThreadId,
        incoming: crate::Incoming,
        by: &stonetread_core::Author,
        routes: std::collections::BTreeMap<MessageId, DispatchPlan>,
    ) -> Result<Vec<DispatchHandle>> {
        self.inner.open()?;
        if self
            .resume_untracked(&ExecutionScope::from(thread), &incoming, by)
            .await?
            .is_some()
        {
            return Ok(Vec::new());
        }
        let pending = Self::incoming_input(&ExecutionScope::from(thread), incoming, by)?;
        crate::files::admit(
            &self.inner,
            &ExecutionScope::from(thread),
            Some(by),
            None,
            &pending.messages,
        )
        .await?;
        let (input, _) = self.inner.questions.prepare(pending).await?;
        let events = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
        let batch = self
            .inner
            .store
            .dispatch_input(input, routes, &events)
            .await?;
        queue::start_continued(&self.inner, batch.continued).await;
        Ok(batch
            .messages
            .into_iter()
            .map(|m| DispatchHandle {
                engine: self.clone(),
                thread: thread.clone(),
                id: m.message.id,
                replayed: false,
            })
            .collect())
    }
    /// Locate a previously committed dispatch without resubmitting the input.
    pub async fn dispatch_handle(
        &self,
        thread: &ThreadId,
        id: MessageId,
    ) -> Result<DispatchHandle> {
        // An archived plan can still be reopened for explicit cancellation.
        if let Err(error) = self.inner.store.dispatch_snapshot(thread, &id).await
            && error.code() != stonetread_core::ErrorCode::ThreadArchived
        {
            return Err(error);
        }
        Ok(DispatchHandle {
            engine: self.clone(),
            thread: thread.clone(),
            id,
            replayed: true,
        })
    }
}
impl DispatchHandle {
    /// Original conversation.
    #[must_use]
    pub fn thread_id(&self) -> &ThreadId {
        &self.thread
    }
    /// Use this ID to resume watching after a restart.
    #[must_use]
    pub fn message_id(&self) -> &MessageId {
        &self.id
    }

    /// Read a plan. On success only, select the final step's last complete public answer.
    pub async fn snapshot(&self) -> Result<DispatchSnapshot> {
        let store = &self.engine.inner.store;
        let mut snapshot = store.dispatch_snapshot(&self.thread, &self.id).await?;
        if snapshot.status == DispatchStatus::Succeeded
            && let Some(run) = snapshot.steps.last().and_then(|s| s.run_id.clone())
        {
            let messages = store
                .messages(&MessageQuery::new(&self.thread).run(run))
                .await?;
            snapshot.final_message = messages.into_iter().rev().map(|m| m.message).find(|m| {
                m.visible
                    && m.for_agent.is_none()
                    && m.role == Role::Assistant
                    && !m.incomplete
                    && m.tool_calls.is_empty()
                    && m.has_content()
            });
            crate::visibility::ensure_thread(&**store, &self.thread).await?;
        }
        Ok(snapshot)
    }

    /// Wait for completion or a blocking input. Dropping this future leaves the plan running.
    pub async fn wait(&self) -> Result<DispatchSnapshot> {
        let mut waiter = crate::wait::Waiter::runs(&self.engine.inner);
        loop {
            waiter.begin();
            if let Some(snapshot) = waiter.read(self.snapshot()).await?
                && (snapshot.status.is_finished()
                    || snapshot.status == DispatchStatus::WaitingInput)
            {
                return Ok(snapshot);
            }
            waiter.pause().await?;
        }
    }

    /// Resolve and stop the current step atomically, even if the plan has just advanced.
    pub async fn cancel(&self) -> Result<()> {
        self.engine.inner.open()?;
        let outcome = self
            .engine
            .inner
            .questions
            .cancel(CancelTarget::Dispatch(
                ExecutionScope::from(&self.thread),
                self.id.clone(),
            ))
            .await?;
        self.engine.stopped(&outcome);
        // A step parked on sub-agents: their questions were closed with the plan, so their
        // runs stop too (subagents.md "중지와 기한").
        crate::subagents::stop_children(
            &self.engine.inner,
            crate::subagents::Stopped::Thread(&ExecutionScope::from(&self.thread)),
            &outcome.closed_questions,
        )
        .await;
        self.engine.inner.notify();
        Ok(())
    }
}
