//! The inbox is a projection of existing open questions, never another queue.
//! A page belongs to one authenticated identity and one set of filters.

use super::{Engine, decode, invalid, question_team, root_of};
use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use stonetread_core::{
    AgentInstanceId, Author, Error, PendingQuestion, QuestionKind, QuestionRecord, QuestionStatus,
    Result, RunRef, ThreadId, store::QuestionSearch,
};
use time::UtcDateTime;

/// Visible questions in ascending creation order.
#[derive(Debug)]
pub struct QuestionPage {
    /// The questions on this page.
    pub items: Vec<PendingQuestion>,
    /// Pass to `after` for more. A partially filtered page can be empty.
    pub next: Option<String>,
    cursors: Vec<String>,
}

impl QuestionPage {
    /// Continue just after this zero-based item when combining several inboxes.
    /// The cursor alone never authorizes an operation.
    #[must_use]
    pub fn cursor_after(&self, index: usize) -> Option<&str> {
        self.cursors.get(index).map(String::as_str)
    }
}

/// Await directly for the first 30 items. Filters apply before the page limit.
#[must_use = "await the query to read questions"]
#[derive(Clone)]
pub struct QuestionsFor {
    engine: Engine,
    by: Author,
    query: QuestionSearch,
    after: Option<String>,
}

impl Engine {
    /// Query one authenticated respondent, optionally inside a specific scope.
    pub fn questions_for(&self, by: &Author) -> QuestionsFor {
        QuestionsFor {
            engine: self.clone(),
            by: by.clone(),
            query: QuestionSearch {
                responder: None,
                thread: None,
                run: None,
                task: None,
                agent_instance: None,
                kind: None,
                now: UtcDateTime::UNIX_EPOCH,
                after: None,
                recheck: vec![],
                limit: 30,
            },
            after: None,
        }
    }
}

impl QuestionsFor {
    /// Include the conversation and its delegated questions.
    pub fn thread(mut self, thread: &ThreadId) -> Self {
        self.query.thread = Some(thread.clone());
        self
    }
    /// Only questions asked by this exact run in its own journal.
    pub fn run(mut self, run: &RunRef) -> Self {
        self.query.run = Some(run.clone());
        self
    }
    /// Only this task, excluding children and follow-ups.
    pub fn task(mut self, task: &str) -> Self {
        self.query.task = Some(task.to_owned());
        self
    }
    /// Only this host-bound recipient, across roles and journals.
    pub fn agent_instance(mut self, instance: &AgentInstanceId) -> Self {
        self.query.agent_instance = Some(instance.clone());
        self
    }
    /// One of Approval, Input, or Retry.
    pub fn kind(mut self, kind: QuestionKind) -> Self {
        self.query.kind = Some(kind);
        self
    }
    /// At most 1–100 items per page.
    pub fn limit(mut self, count: usize) -> Self {
        self.query.limit = u32::try_from(count).unwrap_or(u32::MAX);
        self
    }
    /// Continue an earlier page for the same user and filters.
    pub fn after(mut self, cursor: &str) -> Self {
        self.after = Some(cursor.to_owned());
        self
    }

    async fn fetch(self) -> Result<QuestionPage> {
        let inner = &self.engine.inner;
        inner.open()?;
        self.by.validate()?;
        let mut query = self.query;
        if !(1..=100).contains(&query.limit)
            || query
                .task
                .as_ref()
                .is_some_and(|id| id.is_empty() || id.len() > 128)
            || matches!(
                query.kind,
                Some(QuestionKind::ClientTool | QuestionKind::Subagent)
            )
        {
            return Err(invalid("invalid question filter or page size"));
        }
        if let Some(thread) = &query.thread {
            thread.validate()?;
            inner.ensure_not_closed(thread).await?;
        }
        // A visibility hook may expand the audience. No arbitrary decision
        // callback can enumerate its potential approvers without a scope.
        if inner.questions.custom_question_policy() {
            if query.thread.is_none() && query.run.is_none() {
                return Err(invalid("custom question policies require a thread or run"));
            }
        } else {
            query.responder = Some(self.by.clone());
        }
        let key = serde_json::to_vec(&(
            self.by.id(),
            &query.thread,
            &query.run,
            &query.task,
            &query.agent_instance,
            query.kind,
        ))
        .map_err(|_| invalid("invalid question filters"))?;
        if let Some(token) = &self.after {
            query.after = Some(position(&key, token)?);
        }
        self.engine.read_question_page(&self.by, query, &key).await
    }
}

impl Engine {
    async fn read_question_page(
        &self,
        by: &Author,
        mut query: QuestionSearch,
        key: &[u8],
    ) -> Result<QuestionPage> {
        let count = query.limit as usize;
        query.limit += 1; // Look ahead by one visible item.
        let mut next = None;
        let mut selected = Vec::with_capacity(count);
        let store = &self.inner.store;
        query.now = store.now().await?;
        // Bound the work when many stale or hidden candidates precede the next page.
        'scan: for _ in 0..4 {
            let (candidates, scanned) = self.candidates(&query).await?;
            let full = scanned.is_some();
            for (order, q) in candidates {
                let at = (q.created_at, order);
                if !matches_query(&q, &query) {
                    query.after = Some(at);
                    continue;
                }
                let pending = q.to_pending();
                let host_call = q
                    .scope
                    .standalone_root()
                    .is_some_and(stonetread_core::ToolInvocation::is_root);
                if (!host_call || pending.default_may_answer(by))
                    && self.inner.questions.may_view_question(&pending, by).await
                {
                    if selected.len() == count {
                        next = query.after.map(|at| cursor(key, at));
                        break 'scan;
                    }
                    selected.push((order, pending));
                }
                query.after = Some(at);
            }
            if !full {
                next = None;
                break;
            }
            query.after = scanned;
            next = query.after.map(|at| cursor(key, at));
        }
        // A visibility callback or a delegated deadline check can race a
        // withdrawal, parent closure, expiration, archive, or scope deletion.
        if !selected.is_empty()
            && (self.inner.questions.custom_question_policy()
                || selected
                    .iter()
                    .any(|(_, q)| q.origin.is_delegated() || q.expires_at.is_some()))
        {
            query.now = store.now().await?;
            query.after = None;
            query.recheck = selected.iter().map(|(id, _)| *id).collect();
            let live = self
                .candidates(&query)
                .await?
                .0
                .into_iter()
                .collect::<HashMap<_, _>>();
            selected.retain(|(id, q)| live.get(id).is_some_and(|row| row.to_pending() == *q));
        }
        let (cursors, items) = selected
            .into_iter()
            .map(|(id, q)| (cursor(key, (q.created_at, id)), q))
            .unzip();
        Ok(QuestionPage {
            items,
            next,
            cursors,
        })
    }

    /// Most roots need only a read. The scheduler arbitrates a deadline
    /// transition before any pending card from that root can be offered.
    async fn candidates(
        &self,
        query: &QuestionSearch,
    ) -> Result<(Vec<(u64, QuestionRecord)>, Option<(UtcDateTime, u64)>)> {
        let mut batch = self.inner.store.question_candidates(query).await?;
        let mut teams = HashMap::new();
        let now = i64::try_from(query.now.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX);
        for row in batch.teams {
            let team = decode(&row)?;
            let (row, team) = if team.due(now) || !team.stops.is_empty() {
                question_team(&self.inner, &row.root).await?
            } else {
                (row, team)
            };
            if row.active {
                teams.insert(row.root, (row.thread, team));
            }
        }
        let scanned = if batch.items.len() >= query.limit as usize {
            batch.items.last().map(|(order, q)| (q.created_at, *order))
        } else {
            None
        };
        batch.items.retain(|(_, q)| {
            let origin = &q.body.origin;
            let Some(id) = &origin.task else { return true };
            let Some((thread, team)) = teams.get(root_of(id)) else {
                return false;
            };
            let Some(job) = team.jobs.get(id) else {
                return false;
            };
            origin.thread.as_ref() == Some(thread)
                && !job.view.status.is_terminal()
                && job.reference() == RunRef::new(&q.scope, &q.run_id)
                && job.view.agent == q.agent.as_str()
                && job.view.agent_instance == q.body.agent_instance
                && job.view.requested_by.as_deref() == q.body.requested_by.as_ref().map(Author::id)
        });
        Ok((batch.items, scanned))
    }
}

fn matches_query(q: &QuestionRecord, query: &QuestionSearch) -> bool {
    q.status == QuestionStatus::Pending
        && q.gates_call
        && q.is_interrupt()
        && q.expires_at.is_none_or(|t| t > query.now)
        && query.thread.as_ref().is_none_or(|id| {
            q.scope.conversation_id().or(q.body.origin.thread.as_ref()) == Some(id)
        })
        && query
            .run
            .as_ref()
            .is_none_or(|r| r.scope == q.scope && r.run_id == q.run_id)
        && query
            .task
            .as_ref()
            .is_none_or(|id| q.body.origin.task.as_ref() == Some(id))
        && query.kind.is_none_or(|kind| q.kind == kind)
        && query
            .agent_instance
            .as_ref()
            .is_none_or(|id| q.body.agent_instance.as_ref() == Some(id))
}

impl IntoFuture for QuestionsFor {
    type Output = Result<QuestionPage>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.fetch())
    }
}

// A stateless bookmark detects use on a different query. It is not a
// capability. All filters and authorization are applied anew on every call.
fn cursor(key: &[u8], (at, order): (UtcDateTime, u64)) -> String {
    let position = format!("{}.{order}", at.unix_timestamp_nanos());
    let tag = Sha256::new()
        .chain_update(key)
        .chain_update(position.as_bytes())
        .finalize();
    format!("{position}.{}", hex::encode(&tag[..16]))
}

fn position(key: &[u8], token: &str) -> Result<(UtcDateTime, u64)> {
    let bad = || Error::invalid_argument("question cursor does not match this query");
    let mut fields = token.split('.');
    let nanos = fields.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let at = UtcDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| bad())?;
    let order = fields.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let value = (at, order);
    if cursor(key, value) != token {
        return Err(bad());
    }
    Ok(value)
}
