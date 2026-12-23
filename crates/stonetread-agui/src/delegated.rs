//! Private subagent questions are selected for one authenticated POST, never
//! appended to the conversation stream. The engine pins the stop before the
//! first event containing a question ID. Retries cannot broaden that set.
use std::sync::Arc;

use futures::future::BoxFuture;
use stonetread_core::{
    Author, Error, ErrorCode, ExecutionScope, PendingQuestion, QuestionKind, QuestionQuery,
    QuestionRecord, QuestionStatus, ResponseEnd, Result, RunId, RunRecord, RunRef, RunStatus,
    store::ResponseBoundary,
};

use crate::reads::SubscriptionReads;
use crate::wire;

/// The facade supplies the authenticated requester, read policy and engine
/// write for an AG-UI response. A subscription has no other access to writes.
#[doc(hidden)]
pub trait ResponsePolicy: Send + Sync {
    fn requester(&self) -> &Author;
    fn can_view<'a>(&'a self, question: &'a PendingQuestion) -> BoxFuture<'a, bool>;
    fn finish<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
        end: ResponseEnd,
    ) -> BoxFuture<'a, Result<ResponseEnd>>;
}

pub(crate) struct Delegated {
    request: RunId,
    policy: Arc<dyn ResponsePolicy>,
    through: u64,
    end: Option<ResponseEnd>,
    resume: Option<RunId>,
    // The normal terminal event of the final execution reached through a
    // delegation. Save it once the complete POST has no more targets.
    terminal: Option<ResponseEnd>,
}

/// One suspended child and its visible cards. The parked question belongs
/// to the *parent* and only describes the subagent, not the private call.
/// A queued POST from a different requester gets only a bare acknowledgement.
#[derive(Default)]
pub(crate) struct Suspension {
    pub(crate) parked: Option<PendingQuestion>,
    pub(crate) cards: Vec<ag_ui::Interrupt>,
}

impl Delegated {
    pub(crate) fn new(
        request: &RunId,
        policy: Arc<dyn ResponsePolicy>,
        boundary: &ResponseBoundary,
    ) -> Self {
        Self {
            request: request.clone(),
            policy,
            through: boundary.through_seq,
            end: boundary.end.clone(),
            resume: boundary.resume_parent.clone(),
            terminal: None,
        }
    }

    pub(crate) fn resumes(&self, run: &RunId) -> bool {
        self.resume.as_ref() == Some(run)
    }

    pub(crate) fn record_position(&mut self, id: &RunId, through: Option<u64>) {
        self.terminal = Some(ResponseEnd {
            parent: id.clone(),
            through_seq: through.unwrap_or(self.through),
            child: None,
            interrupts: Vec::new(),
        });
    }

    pub(crate) fn crossed_delegation(&self) -> bool {
        self.resume.is_some() || self.terminal.is_some()
    }

    pub(crate) fn needs_journal(&self, run: &RunRecord) -> bool {
        self.resume.is_some()
            || self
                .end
                .as_ref()
                .is_some_and(|e| e.parent == run.run_id && e.child.is_some())
    }

    pub(crate) async fn complete(&self, scope: &ExecutionScope) -> Result<()> {
        let Some(end) = &self.terminal else {
            return Ok(());
        };
        let selected = match &self.end {
            Some(saved) => saved.clone(),
            None => {
                self.policy
                    .finish(scope, &self.request, end.clone())
                    .await?
            }
        };
        if &selected != end {
            return Err(incomplete());
        }
        Ok(())
    }

    // Two connections can observe the same wire ID. Re-read after
    // observing a formerly queued turn or a parent with child questions:
    // the other connection may have sealed an end and a third request
    // answered the child while this stream was back-pressured.
    async fn refresh(&mut self, store: &SubscriptionReads, scope: &ExecutionScope) -> Result<()> {
        if self.end.is_none() {
            self.end = store
                .response_boundary(scope, &self.request)
                .await?
                .ok_or_else(incomplete)?
                .end;
        }
        Ok(())
    }

    /// An end recorded for a previously queued request precedes *all*
    /// of that request's own events, even if it has since finished.
    fn queued_at_end(&self, run: &RunRecord, end: &ResponseEnd) -> bool {
        end.through_seq == self.through
            && run.first_event_seq.is_none_or(|seq| seq > end.through_seq)
    }

    pub(crate) async fn before_run(
        &mut self,
        store: &SubscriptionReads,
        run: &RunRecord,
    ) -> Result<Option<Suspension>> {
        if run.first_event_seq.is_none_or(|seq| seq > self.through) {
            self.refresh(store, &run.scope).await?;
        }
        if let Some(end) = &self.end {
            return self.queued_end(store, run, end).await;
        }
        if run.status != RunStatus::Queued
            || run.requested_by.as_ref() != Some(self.policy.requester())
        {
            return Ok(None);
        }
        let parents = store
            .questions(
                &QuestionQuery::new(&run.scope)
                    .agent(run.agent.clone())
                    .kind(QuestionKind::Subagent)
                    .status(QuestionStatus::Pending),
            )
            .await?;
        if parents
            .iter()
            .any(|q| q.body.requested_by != run.requested_by)
        {
            // The other child may have asked after this POST was accepted.
            // The store checks the live wait while committing the ACK. Never
            // read that user's card or run their visibility hook here.
            let ack = ResponseEnd {
                parent: run.run_id.clone(),
                through_seq: self.through,
                child: None,
                interrupts: Vec::new(),
            };
            return match self.policy.finish(&run.scope, &self.request, ack).await {
                Ok(end) => self.queued_end(store, run, &end).await,
                Err(e) if e.code() == ErrorCode::QuestionNotPending => Ok(None),
                Err(e) => Err(e),
            };
        }
        let parked: Vec<_> = parents.iter().collect();
        self.choose(store, &run.scope, &parked, self.through).await
    }

    async fn queued_end(
        &self,
        store: &SubscriptionReads,
        run: &RunRecord,
        end: &ResponseEnd,
    ) -> Result<Option<Suspension>> {
        if !self.queued_at_end(run, end) {
            return Ok(None);
        }
        if end.child.is_some() {
            return self.render(store, &run.scope, end).await.map(Some);
        }
        Ok((end.parent == run.run_id && !self.crossed_delegation()).then(Suspension::default))
    }

    /// Replay this exact earlier end before consulting live question state.
    pub(crate) async fn replay(
        &mut self,
        store: &SubscriptionReads,
        run: &RunRecord,
    ) -> Result<Option<Suspension>> {
        self.refresh(store, &run.scope).await?;
        if let Some(end) = &self.end
            && end.child.is_some()
            && end.parent == run.run_id
        {
            return self.render(store, &run.scope, end).await.map(Some);
        }
        Ok(None)
    }

    /// The parent may be waiting for several children. Pick just one
    /// (journal, run) because a resume is one atomic batch in that journal.
    pub(crate) async fn choose(
        &self,
        store: &SubscriptionReads,
        scope: &ExecutionScope,
        parked: &[&QuestionRecord],
        through: u64,
    ) -> Result<Option<Suspension>> {
        if self.end.is_some() || parked.is_empty() {
            return Ok(None);
        }
        let mut candidates = Vec::new();
        for parent in parked {
            let Some(task) = parent.body.subagent.as_ref() else {
                continue;
            };
            if parent.status != QuestionStatus::Pending
                || parent.body.requested_by.as_ref() != Some(self.policy.requester())
            {
                continue;
            }
            let query = QuestionQuery::new(ExecutionScope::standalone(&task.run_id))
                .agent(task.agent.clone())
                .blocking(true)
                .status(QuestionStatus::Pending);
            for item in store.questions(&query).await? {
                if belongs(&item, parent) {
                    candidates.push((*parent, item));
                }
            }
        }
        if candidates.is_empty() {
            return Ok(None);
        }
        let now = store.now().await?;
        candidates.retain(|(parent, q)| {
            parent.expires_at.is_none_or(|end| end > now)
                && q.expires_at.is_some_and(|end| end > now)
        });
        candidates.sort_by(|(_, a), (_, b)| {
            (a.created_at, &a.question_id).cmp(&(b.created_at, &b.question_id))
        });
        let Some((fallback, first)) = candidates.first() else {
            return Ok(None);
        };
        // One owner's hidden question must not cover a second child's
        // visible question. If every card is private, seal an empty selection.
        let mut parent = *fallback;
        let mut selected = first;
        let mut cards = Vec::new();
        let mut interrupts = Vec::new();
        for (park, question) in &candidates {
            if !cards.is_empty()
                && (question.scope != selected.scope || question.run_id != selected.run_id)
            {
                continue;
            }
            let pending = question.to_pending();
            if self.policy.can_view(&pending).await {
                parent = park;
                selected = question;
                interrupts.push(question.question_id.clone());
                cards.push(wire::interrupt(&pending));
            }
        }
        let end = ResponseEnd {
            parent: parent.run_id.clone(),
            through_seq: through,
            child: Some(RunRef::new(&selected.scope, &selected.run_id)),
            interrupts,
        };
        let result = self.policy.finish(scope, &self.request, end.clone()).await;
        match result {
            // An answer or expiry committed before the end. Follow the
            // carrier on the next poll, never send that obsolete card.
            Err(error) if error.code() == ErrorCode::QuestionNotPending => Ok(None),
            Err(error) => Err(error),
            Ok(winner) if winner == end => Ok(Some(Suspension {
                parked: Some(parent.to_pending()),
                cards,
            })),
            Ok(winner) if winner.child.is_some() => {
                self.render(store, scope, &winner).await.map(Some)
            }
            Ok(_) => Ok(None),
        }
    }

    /// Recheck *read* authorization against the stored question. Do not try
    /// an invented answer. A user may be allowed to view and only reject.
    async fn render(
        &self,
        store: &SubscriptionReads,
        scope: &ExecutionScope,
        end: &ResponseEnd,
    ) -> Result<Suspension> {
        let child = end.child.as_ref().ok_or_else(incomplete)?;
        let root = child.scope.standalone_root().ok_or_else(incomplete)?;
        let parent = store
            .questions(
                &QuestionQuery::new(scope)
                    .run(&end.parent)
                    .kind(QuestionKind::Subagent),
            )
            .await?
            .into_iter()
            .find(|parent| {
                parent
                    .body
                    .subagent
                    .as_ref()
                    .is_some_and(|task| task.run_id == *root)
            })
            .ok_or_else(incomplete)?;
        let mut cards = Vec::new();
        if !end.interrupts.is_empty() {
            let rows = store
                .questions(
                    &QuestionQuery::new(&child.scope)
                        .run(&child.run_id)
                        .ids(&end.interrupts),
                )
                .await?;
            for id in &end.interrupts {
                let row = rows
                    .iter()
                    .find(|q| q.question_id == *id && belongs(q, &parent))
                    .ok_or_else(incomplete)?;
                let pending = row.to_pending();
                if self.policy.can_view(&pending).await {
                    cards.push(wire::interrupt(&pending));
                }
            }
            if cards.is_empty() {
                return Err(Error::new(
                    ErrorCode::AnswerNotAllowed,
                    "the requested card is no longer visible",
                ));
            }
        }
        Ok(Suspension {
            parked: Some(parent.to_pending()),
            cards,
        })
    }
}

fn incomplete() -> Error {
    Error::store("delegated response history is incomplete; refresh the conversation")
}

fn belongs(question: &QuestionRecord, parent: &QuestionRecord) -> bool {
    let Some(task) = &parent.body.subagent else {
        return false;
    };
    let origin = &question.body.origin;
    question.is_interrupt()
        && question.gates_call
        && question.agent == task.agent
        && question.scope.standalone_root() == Some(&task.run_id)
        && origin.subagent.as_ref() == Some(&task.run_id)
        && origin.task.is_none()
        && origin.thread.as_ref() == parent.scope.conversation_id()
        && question.body.requested_by == parent.body.requested_by
}
