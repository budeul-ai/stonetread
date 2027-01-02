//! Durable, opt-in task trees. A task handle is independent of the runs that
//! execute its turns. Each agent instance owns one private journal.
mod approvals;
mod inbox;
pub use inbox::{QuestionPage, QuestionTaskContext, QuestionsFor};
mod board;
mod clock;
mod delegation;
pub(crate) use delegation::configuration;
mod inputs;
pub use inputs::{TaskEvent, TaskInputKey, TaskInputReceipt, TaskInputStatus};
mod observer;
pub use observer::{FinishedTask, TaskMember, TaskNotice, TaskObserverFn, WaitingTask};
mod observation;
pub use observation::TaskInputObservation;
mod outcomes;
mod reconciliation;
pub(crate) use outcomes::reason_for;
pub use outcomes::{TaskToolOutcome, ToolOutcomeReason};
pub use reconciliation::RetryAccess;
pub(crate) use reconciliation::may_read_observation;
mod commands;
mod context;
mod conversation;
mod wait;
pub(crate) use wait::wait_for_tasks;
mod foreground;
mod origin;
pub(crate) use foreground::foreground_specs;
pub use foreground::{
    BackgroundAction, BackgroundDecision, BackgroundRequest, BackgroundTaskPolicyFn,
};
pub use origin::TaskOrigin;
mod leads;
pub(crate) use leads::Leads;
pub use leads::TaskLeadPolicyFn;
mod limits;
pub(crate) use limits::ChildTools;
mod scheduler;
mod state;

use std::sync::Arc;
use std::time::Duration;

use crate::engine::{Engine, Inner};
pub(crate) use commands::{before_step, execute, guard, specs};
use conversation::{TaskInput, TaskOptions};
pub(crate) use scheduler::{Scheduler, kick, sweep};
use sha2::{Digest, Sha256};
pub use state::{TaskSnapshot, TaskStatus};
use state::{Team, invalid};
use stonetread_core::{
    AgentKey, Author, Collaboration, Error, FileRef, Result, TeamRecord, TeamStore, ThreadId,
};

pub(crate) fn policies(
    agents: &[stonetread_core::Agent],
    resolved: Vec<(AgentKey, stonetread_core::Collaboration)>,
    mapped: bool,
) -> Result<std::collections::HashMap<AgentKey, stonetread_core::Collaboration>> {
    let mut collaborators: std::collections::HashMap<_, _> = agents
        .iter()
        .filter_map(|agent| {
            agent
                .collaboration()
                .cloned()
                .map(|policy| (agent.key().clone(), policy))
        })
        .collect();
    for (key, policy) in resolved {
        key.validate()?;
        policy.validate()?;
        if agents.iter().any(|a| a.key() == &key) || collaborators.insert(key, policy).is_some() {
            return Err(invalid(
                "task_lead must name a unique, resolver-backed agent",
            ));
        }
    }
    for agent in agents {
        if let Some(target) = agent.background_agent()
            && !mapped
            && !collaborators.contains_key(target)
        {
            return Err(Error::invalid_argument(format!(
                "background agent `{target}` must be registered with collaboration enabled"
            )));
        }
    }
    Ok(collaborators)
}

fn storage(inner: &Inner) -> Result<&dyn TeamStore> {
    inner
        .store
        .team_store()
        .ok_or_else(|| invalid("this store does not support agent teams"))
}

fn decode(record: &TeamRecord) -> Result<Team> {
    serde_json::from_value(record.state.clone())
        .map_err(|e| Error::store(format!("invalid stored team: {e}")))
}

async fn now_ms(inner: &Inner) -> Result<i64> {
    Ok(
        i64::try_from(inner.store.now().await?.unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(i64::MAX),
    )
}

async fn load(inner: &Inner, root: &str) -> Result<TeamRecord> {
    storage(inner)?
        .team(root)
        .await?
        .ok_or_else(|| invalid("unknown task"))
}

type Origin<'a> = Option<(&'a stonetread_core::RunRef, u32)>;

async fn save(
    inner: &Inner,
    mut record: TeamRecord,
    team: &mut Team,
    origin: Origin<'_>,
    question: Option<&stonetread_core::Message>,
    steer: Option<stonetread_core::TeamSteer<'_>>,
) -> Result<bool> {
    let previous = if record.version == 0 {
        None
    } else {
        Some(decode(&record)?)
    };
    let news = team
        .jobs
        .iter()
        .filter(|(id, j)| {
            previous
                .as_ref()
                .and_then(|old| old.jobs.get(*id))
                .is_none_or(|old| {
                    old.view.status != j.view.status
                        || old.view.progress.len() != j.view.progress.len()
                        || old.view.input_tokens != j.view.input_tokens
                        || old.view.output_tokens != j.view.output_tokens
                })
        })
        .map(|(_, j)| j.view.news())
        .collect();
    // The final revision also makes all pending notices recoverable. The existing
    // active index keeps a settled record until every named observer is done.
    let active = team.active();
    if !active && !team.observers.is_empty() && team.settled_at_ms.is_none() {
        team.settled_at_ms = Some(now_ms(inner).await?);
    }
    record.active = active || !team.observers.is_empty();
    let result = conversation::publication(inner, &record, team, previous.as_ref()).await?;
    record.state = serde_json::to_value(&*team).map_err(|e| Error::store(e.to_string()))?;
    let store = storage(inner)?;
    let plan = |moment: &stonetread_core::ThreadMoment| inner.translator.news(moment);
    let post = if let Some(message) = question {
        Some(stonetread_core::TeamMessage::Question {
            seq: team
                .options
                .reply_to
                .ok_or_else(|| invalid("missing question sequence"))?,
            message,
        })
    } else {
        result.as_ref().map(stonetread_core::TeamMessage::Answer)
    };
    let written = if let Some(command) = steer {
        if origin.is_some() || post.is_some() || record.version == 0 {
            return Err(invalid(
                "steering requires an existing task and a host request",
            ));
        }
        store
            .save_team_with_steer(record, news, &plan, command)
            .await?
    } else if post.is_some() || (record.version == 0 && team.options.publish_result) {
        // Only the scheduler and the authenticated app may publish.
        if origin.is_some() {
            return Err(invalid("a worker cannot publish a task result"));
        }
        store
            .save_team_with_message(record, news, &plan, post)
            .await?
    } else {
        store.save_team_for_run(record, news, &plan, origin).await?
    };
    if written {
        inner.notify();
    }
    Ok(written)
}

/// All mutations are pure and replayable on a lost compare-and-swap. Actual
/// execution is driven only from committed reservations.
async fn update<T>(
    inner: &Inner,
    root: &str,
    origin: Origin<'_>,
    edit: impl Fn(&mut Team, i64) -> Result<T>,
) -> Result<T> {
    mutate(inner, root, origin, None, |_, team, now| {
        let result = edit(team, now)?;
        team.resume_ready(now);
        Ok(result)
    })
    .await
}

// A mailbox delivery must read its receipt *after* applying the wake-up
// in this same revision. The ordinary update path returns the edit result.
async fn mutate<T>(
    inner: &Inner,
    root: &str,
    origin: Origin<'_>,
    steer: Option<stonetread_core::TeamSteer<'_>>,
    edit: impl Fn(&ThreadId, &mut Team, i64) -> Result<T>,
) -> Result<T> {
    for attempt in 0..64 {
        let (record, mut team, now) = scheduler::current(inner, root, None).await?;
        let result = edit(&record.thread, &mut team, now)?;
        if (steer.is_none()
            && serde_json::to_value(&team).map_err(|e| Error::store(e.to_string()))?
                == record.state)
            || save(inner, record, &mut team, origin, None, steer).await?
        {
            return Ok(result);
        }
        tokio::time::sleep(Duration::from_millis(attempt.min(8))).await;
    }
    Err(Error::store("too much contention on the task"))
}

fn root_of(id: &str) -> &str {
    stonetread_core::TeamLink::root_of(id)
}

/// A late viewer can be the first to notice an overdue ancestor. Drain
/// expired runs even if the viewer never submits an answer.
async fn question_team(inner: &Arc<Inner>, root: &str) -> Result<(TeamRecord, Team)> {
    let (row, team, _) = scheduler::current(inner, root, None).await?;
    if !team.stops.is_empty() {
        kick(inner, root);
    }
    Ok((row, team))
}

/// Run after the application's authorization callbacks. A running sibling can
/// keep an ancestor's deadline ticking while this task waits for input. Make
/// sure any pending clock transitions are committed for the store to check
/// again, under its write lock, before creating a grant or a continuation.
pub(crate) async fn check_task_question(
    inner: &Arc<Inner>,
    question: &stonetread_core::QuestionRecord,
) -> Result<()> {
    let origin = &question.body.origin;
    let closed = || Error::question_not_pending(&question.question_id);
    let id = origin.task.as_deref().ok_or_else(closed)?;
    let thread = origin.thread.as_ref().ok_or_else(closed)?;
    inner.ensure_not_closed(thread).await?;
    let root = root_of(id);
    let event = scheduler::Observe::Asking(id, &question.run_id);
    let (row, team, _) = scheduler::current(inner, root, Some(event)).await?;
    if !team.stops.is_empty() {
        kick(inner, root);
    }
    let job = team.jobs.get(id).ok_or_else(closed)?;
    if row.thread != *thread
        || !row.active
        || job.view.status != TaskStatus::WaitingInput
        || job.reference() != stonetread_core::RunRef::new(&question.scope, &question.run_id)
    {
        return Err(closed());
    }
    Ok(())
}

fn root_key(thread: &ThreadId, key: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(thread.as_str().as_bytes());
    hash.update([0]);
    hash.update(key.as_bytes());
    format!("team-{}", hex::encode(&hash.finalize()[..16]))
}

/// One submission to a conversation's independent task tree. The application
/// authorizes the conversation and requester before submission.
#[derive(Clone, PartialEq)]
pub struct TaskRequest {
    thread: ThreadId,
    agent: AgentKey,
    by: Author,
    input: TaskInput,
    options: TaskOptions,
}

impl TaskRequest {
    /// Associate this execution with a stable identity chosen by the host.
    /// Neither history nor permissions are imported from another execution.
    #[must_use]
    pub fn agent_instance(mut self, id: impl Into<stonetread_core::AgentInstanceId>) -> Self {
        self.options.agent_instance = Some(id.into());
        self
    }

    /// Bind a candidate key to an assignee for this request's delegations.
    /// This does not add or authorize a candidate. A later binding replaces it.
    #[must_use]
    pub fn delegate_instance(
        mut self,
        agent: impl Into<AgentKey>,
        id: impl Into<stonetread_core::AgentInstanceId>,
    ) -> Self {
        self.options
            .delegate_instances
            .insert(agent.into(), id.into());
        self
    }

    /// Reserve a private instruction under a stable application request ID.
    #[must_use]
    pub fn new(
        thread: impl Into<ThreadId>,
        agent: impl Into<AgentKey>,
        by: &Author,
        request_id: &str,
        instruction: &str,
    ) -> Self {
        Self {
            thread: thread.into(),
            agent: agent.into(),
            by: by.clone(),
            input: TaskInput::Instruction(request_id.into(), instruction.into()),
            options: TaskOptions::default(),
        }
    }

    /// Commit the user message and the task together. The message ID is the
    /// request key. The message must belong to the requester. The root gets
    /// its ordered parts, including file-only input. Children get no files by default.
    #[must_use]
    pub fn for_message(
        thread: impl Into<ThreadId>,
        agent: impl Into<AgentKey>,
        by: &Author,
        message: stonetread_core::Message,
    ) -> Self {
        Self {
            thread: thread.into(),
            agent: agent.into(),
            by: by.clone(),
            input: TaskInput::Question(Box::new(message)),
            options: TaskOptions::default(),
        }
    }

    /// Pass a subset of the original question's files to new direct child
    /// instances of this agent. Select exact revisions in their original order.
    /// Repeating a key replaces its selection. Access is checked at delegation
    /// and for model use. Follow-ups and grandchildren do not inherit the files.
    #[must_use]
    pub fn delegate_attachments(
        mut self,
        agent: impl Into<AgentKey>,
        files: impl IntoIterator<Item = FileRef>,
    ) -> Self {
        self.options
            .delegate_attachments
            .insert(agent.into(), files.into_iter().collect());
        self
    }

    /// Limit each subtree led by a delegated task of `agent`. The task itself
    /// counts as one task at relative depth zero. Its descendants and their
    /// follow-ups share the task and model-step budgets, even across restarts.
    /// All enclosing limits still apply. A sibling starts its own subtree.
    ///
    /// Only `max_tasks`, `max_depth` and `max_steps` can be set here. Leave
    /// messaging and shared work at their defaults. The root controls both.
    /// Repeating a key replaces its earlier entry.
    #[must_use]
    pub fn subtree_limits(mut self, agent: impl Into<AgentKey>, limits: Collaboration) -> Self {
        self.options.subtree_limits.insert(agent.into(), limits);
        self
    }

    /// Select a skill for the root's first model input and subsequent turns.
    /// As for [`RunRequest::skill`](stonetread_core::RunRequest::skill), the
    /// host authorizes reading the instructions. Tool gates still apply.
    /// Children receive only the skills configured on their own agents.
    #[must_use]
    pub fn skill(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        if !self.options.skills.contains(&name) {
            self.options.skills.push(name);
        }
        self
    }

    /// Select several root skills in order. Repeated names are loaded once.
    #[must_use]
    pub fn skills<T: Into<String>>(self, names: impl IntoIterator<Item = T>) -> Self {
        names.into_iter().fold(self, Self::skill)
    }

    /// Set a fixed deadline for this task tree (1 ms to 366 days). Queueing,
    /// message waits and human decisions all count towards this limit.
    /// The runtime's operation timeout still bounds actual execution time.
    /// Reusing a request ID with the same options keeps the original deadline.
    /// By default the root uses the operation or subagent timeout with credit
    /// for eligible approval waits.
    #[must_use]
    pub const fn task_timeout(mut self, timeout: Duration) -> Self {
        self.options.task_timeout = Some(timeout);
        self
    }

    /// Disable new questions for unattended work. A valid grant can still apply.
    #[must_use]
    pub const fn refuse_questions(mut self, enabled: bool) -> Self {
        self.options.refuse_questions = enabled;
        self
    }

    /// Let this task tree use and remember matching grants in its parent conversation.
    /// This is independent of the runtime's permission to ask a person.
    #[must_use]
    pub const fn reuse_thread_grants(mut self, enabled: bool) -> Self {
        self.options.reuse_thread_grants = enabled;
        self
    }

    /// Let this root task use and remember resource-scoped approvals in its
    /// originating conversation. This does not enable ordinary thread grants,
    /// or pass this permission to delegated children. The gate must supply a
    /// [resource offer](stonetread_core::RememberOffer::for_resource) on each call.
    #[must_use]
    pub const fn reuse_resource_grants(mut self, enabled: bool) -> Self {
        self.options.reuse_resource_grants = enabled;
        self
    }

    /// For a host-selected background start only, pass the invoking user's
    /// exact message, including its ordered files, to this private root.
    /// Requires the verified original text as the instruction, one unambiguous
    /// input and no inherited history or separate reply link. Descendants get
    /// no files. Disabled by default.
    #[must_use]
    pub const fn inherit_attachments(mut self, enabled: bool) -> Self {
        self.options.inherit_attachments = enabled;
        self
    }

    /// Give the root prior public text, excluding files, tools and hidden data.
    #[must_use]
    pub const fn inherit_context(mut self, enabled: bool) -> Self {
        self.options.inherit_context = enabled;
        self
    }

    /// Authorize publishing the root's successful final answer to all participants.
    /// If file access is denied at publication the whole answer stays private.
    #[must_use]
    pub const fn publish_result(mut self, enabled: bool) -> Self {
        self.options.publish_result = enabled;
        self
    }

    /// Answer an already stored user message. The snapshot stops before this sequence.
    /// The source message ID is included in the published reply's `replyTo` metadata.
    #[must_use]
    pub const fn reply_to(mut self, seq: u64) -> Self {
        self.options.reply_to = Some(seq);
        self
    }
}

/// Stable reference to one logical task. The app authorizes the conversation
/// before returning a handle. Dropping it never cancels work.
#[derive(Clone)]
pub struct TaskHandle {
    inner: Arc<Inner>,
    thread: ThreadId,
    id: String,
}

impl TaskHandle {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn thread_id(&self) -> &ThreadId {
        &self.thread
    }

    /// Direct and subtree usage for the authenticated requester. The application
    /// checks conversation access before disclosing either total.
    pub async fn usage(&self, by: &Author) -> Result<stonetread_core::TaskUsage> {
        self.inner
            .store
            .task_usage(&self.thread, &self.id, by)
            .await
    }

    /// The latest committed state for the trusted host. Authorize the reader
    /// before disclosing private text or file references. A deleted conversation's
    /// remaining rows are inaccessible even before the purge finishes.
    pub async fn snapshot(&self) -> Result<TaskSnapshot> {
        let record = load(&self.inner, root_of(&self.id)).await?;
        if record.thread != self.thread {
            return Err(invalid("unknown task"));
        }
        let view = decode(&record)?.job(&self.id)?.view.clone();
        crate::visibility::ensure_thread(&*self.inner.store, &self.thread).await?;
        Ok(view)
    }
    /// Read a single tree, including completed tasks, in the same order as
    /// the conversation listing. The requester must own the root. Authorize
    /// the conversation and the individual results before disclosing them.
    pub async fn family(&self, by: &Author) -> Result<Vec<TaskSnapshot>> {
        let team = self.outcome_team(by).await?;
        let tasks = team.jobs.into_values().map(|j| j.view).collect();
        crate::visibility::ensure_thread(&*self.inner.store, &self.thread).await?;
        Ok(tasks)
    }

    /// Stable server message ID used if this task's result is published.
    #[must_use]
    pub fn result_message_id(&self) -> stonetread_core::MessageId {
        conversation::result_id(&self.id)
    }

    /// Share one completed final answer with the conversation, at most once.
    /// The application must authorize access and pass the original requester.
    pub async fn publish_result(&self, by: &Author) -> Result<stonetread_core::MessageId> {
        self.inner.open()?;
        by.validate()?;
        update(&self.inner, root_of(&self.id), None, |team, _| {
            if team.by.id() != by.id() {
                return Err(invalid(
                    "only the original requester can publish a task result",
                ));
            }
            let job = team.job_mut(&self.id)?;
            conversation::completed_text(&job.view)?;
            job.published = true;
            Ok(())
        })
        .await?;
        Ok(self.result_message_id())
    }

    /// Stop this task and the work it owns. A late completion cannot reopen it.
    pub async fn cancel(&self) -> Result<()> {
        self.cancel_from(None).await
    }
    async fn cancel_from(&self, origin: Origin<'_>) -> Result<()> {
        self.inner.open()?;
        let root = root_of(&self.id);
        update(&self.inner, root, origin, |team, _| {
            team.stop(&self.id, TaskStatus::Cancelled, None);
            Ok(())
        })
        .await?;
        scheduler::reconcile(&self.inner, root, false).await?;
        if !self.inner.task_observers.is_empty() {
            kick(&self.inner, root);
        }
        Ok(())
    }
}

impl Engine {
    /// Start or reattach by the submission's request key, input and caller.
    pub async fn start_task(&self, request: TaskRequest) -> Result<TaskHandle> {
        self.start_task_from(request, None).await
    }

    async fn start_task_from(
        &self,
        request: TaskRequest,
        source: Option<(&BackgroundRequest, u32)>,
    ) -> Result<TaskHandle> {
        crate::trace::admission("task", self.admit_task(request, source)).await
    }

    async fn admit_task(
        &self,
        request: TaskRequest,
        source: Option<(&BackgroundRequest, u32)>,
    ) -> Result<(TaskHandle, bool)> {
        let inner = &self.inner;
        let check = source
            .filter(|_| inner.collaborators.background.is_some())
            .map(|(call, _)| (call, request.clone()));
        let TaskRequest {
            ref thread,
            agent,
            ref by,
            mut input,
            options,
        } = request;
        let origin = source.map(|(call, attempt)| (&call.origin.run, attempt));
        let (request_id, instruction, question) = input.parts(by, &options)?;
        options.validate(question, check.is_some(), &*inner.store)?;
        inner.open()?;
        thread.validate()?;
        agent.validate()?;
        by.validate()?;
        stonetread_core::MessageId::from(request_id).validate()?;
        let limits = &inner.settings.limits;
        let policy = inner
            .collaborators
            .resolve(thread, &agent, by, origin.is_none(), limits.hook_timeout)
            .await?
            .ok_or_else(|| invalid("enable collaboration on the team lead"))?;
        inner.open()?;
        let root = root_key(thread, request_id);
        let now = now_ms(inner).await?;
        let duration = options
            .task_timeout
            .or(limits.operation_timeout)
            .unwrap_or(limits.subagent_timeout);
        let deadline = now.saturating_add(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX));
        let mut team = Team::new(&root, agent.as_str(), by, instruction, policy, deadline);
        let job = team.job_mut(&root)?;
        job.view.request_id = Some(request_id.to_owned());
        job.view.agent_instance.clone_from(&options.agent_instance);
        job.deadline_cap = options.task_timeout.map(|_| deadline);
        team.delegated_approvals = inner.delegated_approvals && !options.refuse_questions;
        team.options = options;
        for (name, _) in &inner.task_observers {
            team.observers
                .insert(name.clone(), observer::Attempt::new());
        }
        team.launched_by = source.map(|(call, _)| call.origin.launcher.clone());
        team.origin = source.map(|(call, _)| call.origin.clone());
        team.question_hash = question.map(conversation::fingerprint).transpose()?;
        let record = TeamRecord {
            thread: thread.clone(),
            root: root.clone(),
            version: 0,
            active: true,
            state: serde_json::Value::Null,
        };
        let mut replayed = false;
        for attempt in 0..64 {
            let mut candidate = team.clone();
            conversation::capture(inner, thread, &agent, &mut candidate, question).await?;
            if let Some((call, approved)) = &check {
                call.recheck(self, approved, &candidate.policy).await?;
            }
            if save(
                inner,
                record.clone(),
                &mut candidate,
                origin,
                question,
                None,
            )
            .await?
            {
                break;
            }
            if let Some(prior) = storage(inner)?.team(&root).await? {
                if prior.thread != *thread {
                    return Err(invalid("unknown task"));
                }
                conversation::verify_replay(&decode(&prior)?, &team, &root)?;
                replayed = true;
                break;
            }
            if question.is_none() || attempt == 63 {
                return Err(Error::store(
                    "task admission lost its conversation revision",
                ));
            }
            tokio::task::yield_now().await;
        }
        kick(inner, &root);
        let handle = TaskHandle {
            inner: inner.clone(),
            thread: thread.clone(),
            id: root,
        };
        Ok((handle, replayed))
    }
    /// Read only the original reservation. A lookup cannot create a team,
    /// wake its scheduler, or re-run admission against a different registry.
    pub async fn task_for_request(
        &self,
        thread: &ThreadId,
        request_id: &str,
        by: &Author,
    ) -> Result<Option<TaskHandle>> {
        thread.validate()?;
        stonetread_core::MessageId::from(request_id).validate()?;
        by.validate()?;
        let root = root_key(thread, request_id);
        let record = storage(&self.inner)?.team(&root).await?;
        let mut found = None;
        if let Some(record) = record
            && record.thread == *thread
            && record.root == root
        {
            let team = decode(&record)?;
            if team.by.id() == by.id() {
                let job = &team.job(&root)?.view;
                if job.parent_id.is_some() || job.id != root || job.root_id != root {
                    return Err(Error::store("invalid stored root task"));
                }
                found = Some(TaskHandle {
                    inner: self.inner.clone(),
                    thread: thread.clone(),
                    id: root,
                });
            }
        }
        crate::visibility::ensure_thread(&*self.inner.store, thread).await?;
        Ok(found)
    }

    /// Attach to an authorized task in the given conversation.
    pub async fn task_handle(&self, thread: &ThreadId, id: &str) -> Result<TaskHandle> {
        Ok(self.open_task(thread, id).await?.0)
    }

    /// Attach and read the current snapshot with one lookup. The handle
    /// never caches it; later snapshot calls see subsequent commits.
    pub async fn open_task(
        &self,
        thread: &ThreadId,
        id: &str,
    ) -> Result<(TaskHandle, TaskSnapshot)> {
        thread.validate()?;
        let handle = TaskHandle {
            inner: self.inner.clone(),
            thread: thread.clone(),
            id: id.into(),
        };
        let task = handle.snapshot().await?;
        Ok((handle, task))
    }

    /// Read the requested trees only. The trusted host authorizes the
    /// conversation and checks each task before exposing its private fields.
    pub async fn tasks_for_requests(
        &self,
        thread: &ThreadId,
        ids: &[&str],
    ) -> Result<Vec<TaskSnapshot>> {
        thread.validate()?;
        let mut keys = std::collections::BTreeMap::new();
        for &id in ids {
            stonetread_core::MessageId::from(id).validate()?;
            keys.insert(root_key(thread, id), id);
        }
        let roots = keys.keys().cloned().collect::<Vec<_>>();
        let mut tasks = Vec::new();
        for chunk in roots.chunks(100) {
            let mut rows = storage(&self.inner)?.teams_by_root(chunk).await?;
            rows.sort_unstable_by(|a, b| a.root.cmp(&b.root));
            for row in rows {
                let Some(id) = keys.remove(&row.root) else {
                    return Err(Error::store("unexpected task tree"));
                };
                let team = decode(&row)?;
                let root = &team.job(&row.root)?.view;
                if row.thread != *thread
                    || root.id != row.root
                    || root.root_id != row.root
                    || root.parent_id.is_some()
                    || root.request_id.as_deref().is_some_and(|v| v != id)
                {
                    return Err(Error::store("invalid task tree for request"));
                }
                tasks.extend(team.jobs.into_values().map(|j| j.view));
            }
        }
        crate::visibility::ensure_thread(&*self.inner.store, thread).await?;
        Ok(tasks)
    }
    /// Application-level task history. Enforce the caller's access before displaying it.
    pub async fn tasks(&self, thread: &ThreadId) -> Result<Vec<TaskSnapshot>> {
        thread.validate()?;
        let mut tasks = Vec::new();
        self.scan_teams(thread, |record| {
            tasks.extend(decode(record)?.jobs.into_values().map(|j| j.view));
            Ok(())
        })
        .await?;
        crate::visibility::ensure_thread(&*self.inner.store, thread).await?;
        Ok(tasks)
    }

    /// Fetch full task histories, preserving conversation order and repetitions.
    /// The trusted host must authorize every conversation before reading it.
    pub async fn tasks_by_thread(&self, threads: &[ThreadId]) -> Result<Vec<Vec<TaskSnapshot>>> {
        const PAGE: u32 = 128;
        if threads.len() > stonetread_core::store::MAX_OUTPUT_PAGE_SCAN as usize {
            return Err(invalid("at most 100 conversations per task read"));
        }
        if threads.is_empty() {
            return Ok(Vec::new());
        }
        let mut first = std::collections::BTreeMap::new();
        for (index, thread) in threads.iter().enumerate() {
            thread.validate()?;
            first.entry(thread.clone()).or_insert(index);
        }
        let keys: Vec<_> = first.keys().cloned().collect();
        let store = storage(&self.inner)?;
        let mut tasks = vec![Vec::new(); threads.len()];
        let mut after: Option<(ThreadId, String)> = None;
        loop {
            let cursor = after.as_ref().map(|(thread, root)| (thread, root.as_str()));
            let page = store.teams_by_thread(&keys, cursor, PAGE).await?;
            let done = page.len() < PAGE as usize;
            for record in page {
                let Some(&index) = first.get(&record.thread) else {
                    return Err(Error::store("unexpected team conversation"));
                };
                if record.root.is_empty()
                    || after.as_ref().is_some_and(|(thread, root)| {
                        (&record.thread, &record.root) <= (thread, root)
                    })
                {
                    return Err(Error::store("out of order task page"));
                }
                tasks[index].extend(decode(&record)?.jobs.into_values().map(|job| job.view));
                after = Some((record.thread, record.root));
            }
            if done {
                break;
            }
        }
        for (index, thread) in threads.iter().enumerate() {
            let original = first[thread];
            if original < index {
                let (prior, rest) = tasks.split_at_mut(index);
                rest[0].clone_from(&prior[original]);
            }
        }
        crate::visibility::ensure_threads(&*self.inner.store, &keys).await?;
        Ok(tasks)
    }

    // Cancellation only needs active root IDs. Do not materialize private
    // snapshots of every completed task or reopen each one as a public read.
    pub(crate) async fn stop_teams(&self, thread: &ThreadId) -> Result<()> {
        if self.inner.store.team_store().is_none() {
            return Ok(());
        }
        let mut roots = Vec::new();
        self.scan_teams(thread, |row| {
            if row.active {
                roots.push(row.root.clone());
            }
            Ok(())
        })
        .await?;
        for id in roots {
            TaskHandle {
                inner: self.inner.clone(),
                thread: thread.clone(),
                id,
            }
            .cancel()
            .await?;
        }
        Ok(())
    }

    async fn scan_teams(
        &self,
        thread: &ThreadId,
        mut visit: impl FnMut(&TeamRecord) -> Result<()>,
    ) -> Result<()> {
        let store = storage(&self.inner)?;
        let mut after = String::new();
        loop {
            let page = store.teams(Some(thread), &after, 32).await?;
            for record in &page {
                if record.thread != *thread || record.root <= after {
                    return Err(Error::store("invalid task page for conversation"));
                }
                visit(record)?;
                after.clone_from(&record.root);
            }
            if page.len() < 32 {
                return Ok(());
            }
        }
    }
}
