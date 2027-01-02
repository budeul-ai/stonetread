//! The inbox is a projection of existing open questions, never another queue.
//! A page belongs to one authenticated identity and one set of filters.

use super::{Engine, Team, decode, invalid, question_team, root_of, state::Job};
use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use stonetread_core::{
    AgentInstanceId, Author, Error, PendingQuestion, QuestionKind, QuestionRecord, QuestionStatus,
    Result, RunRef, ThreadId, store::QuestionSearch,
};
use time::UtcDateTime;

type Teams = HashMap<String, (ThreadId, u64, Team)>;

/// Host-only provenance for the original task requester. Never an authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QuestionTaskContext {
    /// Root task that owns the asking task.
    pub root_id: String,
    /// Root admission key, when recorded by the submitting worker.
    pub root_request_id: Option<String>,
    /// Same sorted report sources as `TaskHandle::context_agents`.
    pub context_agents: Vec<stonetread_core::AgentKey>,
}

// Bind the entire immutable projection, including journal, run and question.
// Keeping an extra copy of its potentially large arguments is unnecessary.
fn card_key(q: &PendingQuestion) -> Option<[u8; 32]> {
    Some(Sha256::digest(serde_json::to_vec(q).ok()?).into())
}

/// Visible questions in ascending creation order.
#[derive(Debug)]
pub struct QuestionPage {
    /// The questions on this page.
    pub items: Vec<PendingQuestion>,
    /// Pass to `after` for more. A partially filtered page can be empty.
    pub next: Option<String>,
    cursors: Vec<String>,
    contexts: HashMap<[u8; 32], QuestionTaskContext>,
}

impl QuestionPage {
    /// Return this exact card's task provenance at the final page check, without I/O.
    /// Only the original requester gets it. Ordinary runs and other approvers get
    /// `None`. Recheck current access before disclosure or an answer.
    #[must_use]
    pub fn task_context(&self, question: &PendingQuestion) -> Option<&QuestionTaskContext> {
        question.origin.task.as_ref()?;
        self.contexts.get(&card_key(question)?)
    }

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
        let mut teams = Teams::new();
        let store = &self.inner.store;
        query.now = store.now().await?;
        // Bound the work when many stale or hidden candidates precede the next page.
        'scan: for _ in 0..4 {
            let (candidates, scanned) = self.candidates(&query, &mut teams).await?;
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
                .candidates(&query, &mut teams)
                .await?
                .0
                .into_iter()
                .collect::<HashMap<_, _>>();
            selected.retain(|(id, q)| live.get(id).is_some_and(|row| row.to_pending() == *q));
        }
        let contexts = task_contexts(&selected, by, &teams)?;
        let (cursors, items) = selected
            .into_iter()
            .map(|(id, q)| (cursor(key, (q.created_at, id)), q))
            .unzip();
        Ok(QuestionPage {
            items,
            next,
            cursors,
            contexts,
        })
    }

    /// Most roots need only a read. The scheduler arbitrates a deadline
    /// transition before any pending card from that root can be offered.
    async fn candidates(
        &self,
        query: &QuestionSearch,
        previous: &mut Teams,
    ) -> Result<(Vec<(u64, QuestionRecord)>, Option<(UtcDateTime, u64)>)> {
        let mut teams = HashMap::new();
        let mut batch = if query.recheck.is_empty() {
            self.inner.store.question_candidates(query).await?
        } else {
            let known = previous
                .iter()
                .map(|(root, (thread, version, _))| (root.clone(), (thread.clone(), *version)))
                .collect::<BTreeMap<_, _>>();
            let (result, unchanged) = self.inner.store.recheck_questions(query, &known).await?;
            for root in unchanged {
                if let Some(team) = previous.remove(&root) {
                    teams.insert(root, team);
                }
            }
            previous.clear();
            result
        };
        for row in batch.teams {
            if row.active {
                let team = decode(&row)?;
                teams.insert(row.root, (row.thread, row.version, team));
            }
        }
        for root in take_overdue(&mut teams, query, &batch.items) {
            let (row, team) = question_team(&self.inner, &root).await?;
            if row.active {
                teams.insert(row.root, (row.thread, row.version, team));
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
            let Some((thread, _, team)) = teams.get(root_of(id)) else {
                return false;
            };
            let Some(job) = team.jobs.get(id) else {
                return false;
            };
            current_question(job, thread, q)
        });
        previous.extend(teams);
        Ok((batch.items, scanned))
    }
}

fn current_question(job: &Job, thread: &ThreadId, q: &QuestionRecord) -> bool {
    q.body.origin.thread.as_ref() == Some(thread)
        && !job.view.status.is_terminal()
        && job.reference() == RunRef::new(&q.scope, &q.run_id)
        && job.view.agent == q.agent.as_str()
        && job.view.agent_instance == q.body.agent_instance
        && job.view.requested_by.as_deref() == q.body.requested_by.as_ref().map(Author::id)
}

// A revision check confirms the tree, not its private runs. Recheck open
// questions on the final pass too. One blocking question still holds a run
// after a partial answer. A missing sibling is never evidence of a pause.
fn take_overdue(
    teams: &mut Teams,
    query: &QuestionSearch,
    items: &[(u64, QuestionRecord)],
) -> Vec<String> {
    let now = millis(query.now);
    let pending = std::cell::LazyCell::new(|| {
        items
            .iter()
            .filter(|(_, q)| matches_query(q, query))
            .filter_map(|(_, q)| Some((q.body.origin.task.as_deref()?, q)))
            .collect::<HashMap<_, _>>()
    });
    let mut overdue = Vec::new();
    teams.retain(|root, (thread, _, team)| {
        let blocked = |job: &Job| {
            pending
                .get(job.view.id.as_str())
                .is_some_and(|q| current_question(job, thread, q))
        };
        let refresh = !team.stops.is_empty() || (team.due(now) && !team.still_paused(now, blocked));
        if refresh {
            overdue.push(root.clone());
        }
        !refresh
    });
    overdue
}

fn millis(now: UtcDateTime) -> i64 {
    i64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

fn task_contexts(
    selected: &[(u64, PendingQuestion)],
    by: &Author,
    teams: &Teams,
) -> Result<HashMap<[u8; 32], QuestionTaskContext>> {
    let mut contexts = HashMap::new();
    for (_, q) in selected {
        let Some(id) = &q.origin.task else { continue };
        let root_id = root_of(id);
        let Some((_, _, team)) = teams.get(root_id) else {
            continue;
        };
        if &team.by != by || q.requested_by.as_ref() != Some(by) {
            continue;
        }
        let key = card_key(q).ok_or_else(|| invalid("invalid question card"))?;
        contexts.insert(
            key,
            QuestionTaskContext {
                root_id: root_id.to_owned(),
                root_request_id: team.job(root_id)?.view.request_id.clone(),
                context_agents: team.context_agents(id)?,
            },
        );
    }
    Ok(contexts)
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
