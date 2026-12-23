//! Resolve questions in private journals through their original conversation.
//! A follow-up can reuse a journal, and a question ID is unique only in its scope.

use std::collections::HashSet;
use std::time::Duration;

use stonetread_core::{
    Answer, Author, Error, ErrorCode, ExecutionScope, PendingQuestion, QuestionKind, QuestionQuery,
    QuestionRecord, QuestionStatus, Result, RunRef, ThreadId,
};

use super::{Engine, Inner, TaskHandle, TaskStatus, invalid, question_team, root_of};
use crate::handle::RunHandle;

impl Engine {
    /// Tool approvals, policy inputs and retries visible to `by`, including
    /// delegated jobs. The caller authenticates the viewer and authorizes
    /// access to this conversation or its approval inbox.
    pub async fn questions_for(
        &self,
        thread: &ThreadId,
        by: &Author,
    ) -> Result<Vec<PendingQuestion>> {
        self.inner.open()?;
        thread.validate()?;
        by.validate()?;
        self.inner.ensure_not_closed(thread).await?;
        let store = &self.inner.store;
        let mut questions = store
            .questions(&QuestionQuery::new(thread).status(QuestionStatus::Pending))
            .await?;
        if store.supports_delegated_approvals() {
            let private = store.delegated_questions(thread, &[]).await?;
            // A stop or timeout can end the parent's wait before the
            // sweeper closes the parked question or cancels the child.
            let mut parked = HashSet::new();
            if private.iter().any(|q| q.body.origin.subagent.is_some()) {
                let now = store.now().await?;
                for q in &questions {
                    if q.kind == QuestionKind::Subagent
                        && q.expires_at.is_none_or(|end| end > now)
                        && let Some(child) = &q.body.subagent
                    {
                        parked.insert(child.run_id.clone());
                    }
                }
            }
            let mut teams = std::collections::HashMap::new();
            for q in private {
                let origin = &q.body.origin;
                if origin.thread.as_ref() != Some(thread) {
                    continue;
                }
                if let Some(id) = &origin.task {
                    // Only read teams with outstanding questions. A completed
                    // or cancelled task cannot offer a new decision.
                    let root = root_of(id);
                    let team = match teams.entry(root.to_owned()) {
                        std::collections::hash_map::Entry::Occupied(team) => team.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let (row, team) = question_team(&self.inner, root).await?;
                            if row.thread != *thread || !row.active {
                                continue;
                            }
                            entry.insert(team)
                        }
                    };
                    let Some(job) = team.jobs.get(id) else {
                        continue;
                    };
                    if job.view.status.is_terminal()
                        || job.reference() != RunRef::new(&q.scope, &q.run_id)
                        || job.view.agent != q.agent.as_str()
                        || job.view.requested_by.as_deref()
                            != q.body.requested_by.as_ref().map(Author::id)
                    {
                        continue;
                    }
                } else if !origin
                    .subagent
                    .as_ref()
                    .is_some_and(|id| parked.contains(id))
                {
                    continue;
                }
                questions.push(q);
            }
        }
        let visible = visible_questions(&self.inner, questions, by).await?;
        if !visible.is_empty() {
            self.inner.ensure_not_closed(thread).await?;
        }
        Ok(visible)
    }

    /// Classify the whole submission before any write. Include closed rows so
    /// receipt replay can identify the original request even after it ran.
    pub(crate) async fn delegated_answers(
        &self,
        thread: &ThreadId,
        answers: &[Answer],
    ) -> Result<Option<Vec<QuestionRecord>>> {
        let store = &self.inner.store;
        if answers.is_empty() || !store.supports_delegated_approvals() {
            return Ok(None);
        }
        let ids: Vec<_> = answers.iter().map(|a| a.question_id.clone()).collect();
        let private = store.delegated_questions(thread, &ids).await?;
        let Some(first) = private.first() else {
            return Ok(None);
        };
        if private
            .iter()
            .any(|q| q.scope != first.scope || q.run_id != first.run_id)
            || !store
                .questions(&QuestionQuery::new(thread).ids(&ids))
                .await?
                .is_empty()
        {
            return Err(invalid(
                "delegated answers must belong to a single asking run",
            ));
        }
        let found: HashSet<_> = private.iter().map(|q| &q.question_id).collect();
        if let Some(missing) = ids.iter().find(|id| !found.contains(id)) {
            return Err(Error::question_not_pending(missing));
        }
        if found.len() != ids.len() {
            return Err(invalid("duplicate delegated answer"));
        }
        Ok(Some(private))
    }

    /// Return the waiting parent only for a child Run. The submitter must not
    /// be able to redirect a reply by changing a card's origin on the wire.
    pub(crate) async fn answer_parent(
        &self,
        question: &QuestionRecord,
    ) -> Result<Option<RunHandle>> {
        let origin = &question.body.origin;
        let Some(root) = &origin.subagent else {
            return Ok(None);
        };
        let run = RunRef::new(&question.scope, &question.run_id);
        let parent = self
            .inner
            .store
            .run(&run)
            .await?
            .and_then(|record| record.request.subagent_parent)
            .filter(|parent| {
                run.scope.standalone_root() == Some(root)
                    && parent.conversation_id() == origin.thread.as_ref()
            })
            .ok_or_else(|| Error::question_not_pending(&question.question_id))?;
        let target = RunRef::new(parent.scope(), parent.run_id());
        self.run_handle(&target).await.map(Some)
    }
}

impl Inner {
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

impl TaskHandle {
    /// Wait for visible tool questions from this task and its descendants, or
    /// return `None` once the task has ended. A still-open question is returned
    /// again until answered. Dropping the future leaves all work intact.
    pub async fn wait_for_questions(&self, by: &Author) -> Result<Option<Vec<PendingQuestion>>> {
        by.validate()?;
        let mut changed = self.inner.changed.subscribe();
        loop {
            self.inner.open()?;
            changed.mark_unchanged();
            let (row, team) = question_team(&self.inner, root_of(&self.id)).await?;
            if row.thread != self.thread {
                return Err(invalid("unknown task"));
            }
            if team.job(&self.id)?.view.status.is_terminal() {
                return Ok(None);
            }
            let mut questions = Vec::new();
            let mut pending = vec![self.id.clone()];
            while let Some(id) = pending.pop() {
                let job = team.job(&id)?;
                if job.view.status == TaskStatus::WaitingInput {
                    let run = job.reference();
                    let query = QuestionQuery::new(run.scope)
                        .run(run.run_id)
                        .status(QuestionStatus::Pending);
                    let found = self.inner.store.questions(&query).await?;
                    questions.extend(found.into_iter().filter(|q| {
                        let origin = &q.body.origin;
                        origin.thread.as_ref() == Some(&self.thread)
                            && origin.task.as_ref() == Some(&id)
                            && origin.subagent.is_none()
                            && q.body.requested_by.as_ref() == Some(&team.by)
                    }));
                }
                pending.extend(team.children(&id));
            }
            let visible = visible_questions(&self.inner, questions, by).await?;
            if !visible.is_empty() {
                self.inner.ensure_not_closed(&self.thread).await?;
                return Ok(Some(visible));
            }
            // Other workers do not share this watch. Recheck their commits
            // and changes to application visibility policy too.
            let _ = tokio::time::timeout(Duration::from_millis(500), changed.changed()).await;
        }
    }
}

async fn visible_questions(
    inner: &Inner,
    mut questions: Vec<QuestionRecord>,
    by: &Author,
) -> Result<Vec<PendingQuestion>> {
    questions.retain(|q| q.status == QuestionStatus::Pending && q.gates_call && q.is_interrupt());
    if questions.is_empty() {
        return Ok(Vec::new());
    }
    questions.sort_unstable_by(|a, b| {
        (a.created_at, &a.question_id).cmp(&(b.created_at, &b.question_id))
    });
    let now = inner.store.now().await?;
    let mut visible = Vec::new();
    for question in questions {
        if question.expires_at.is_some_and(|end| end <= now) {
            continue;
        }
        let pending = question.to_pending();
        if inner.questions.may_view_question(&pending, by).await {
            visible.push(pending);
        }
    }
    // An asynchronous policy check can run past the expiration time.
    if visible.iter().any(|q| q.expires_at.is_some()) {
        let now = inner.store.now().await?;
        visible.retain(|q| q.expires_at.is_none_or(|end| end > now));
    }
    Ok(visible)
}
