//! Runs: what is asked for, how a run ends, and how a thread is followed (api.md "메시지, run,
//! 구독"; runtime.md "run lifecycle").

use serde::{Deserialize, Serialize};
use time::UtcDateTime;

use crate::FileRef;
use crate::agent::SubagentContext;
use crate::error::Error;
use crate::id::{AgentKey, Author, ExecutionScope, QuestionId, RunId, ThreadId, ToolCallId};
use crate::message::{Message, Role};
use crate::model::{ToolSpec, Usage};
use crate::policy::OutputSpeed;
use crate::question::{Interrupt, PendingQuestion};
use crate::tool::ToolCall;

/// Where a run stands, as SQL's `st_runs.status` spells it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Waiting its turn.
    Queued,
    /// In progress.
    Running,
    /// Ended on a blocking question; the answer starts the run that carries it on.
    Interrupted,
    /// Ended without failing. A run that called a client tool ends this way too.
    Succeeded,
    /// Ended with an error.
    Failed,
    /// Stopped.
    Cancelled,
    /// Never started: a run of the same agent and requester read its input.
    Merged,
}

impl RunStatus {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The status spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }

    /// Whether the run is over: everything but queued and running.
    #[must_use]
    pub fn is_finished(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// What `Runtime::run` is given. Built with its methods; the fields read back what was given.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RunRequest {
    /// Host-selected assignee. Distinct from a team-local execution journal.
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// Host-selected assignees by candidate key. Does not enable delegation.
    pub delegate_instances: std::collections::BTreeMap<AgentKey, crate::AgentInstanceId>,
    /// The thread.
    pub scope: ExecutionScope,
    /// The agent.
    pub agent: AgentKey,
    /// The run id the application chose, if it did.
    pub run_id: Option<RunId>,
    /// The messages to store with the request.
    pub messages: Vec<Message>,
    /// Tools the client runs. `None`: not given, so the run takes the client tools of the run
    /// it continues; `Some(empty)`: it offers none.
    pub client_tools: Option<Vec<ToolSpec>>,
    /// The run this one starts after.
    pub starts_after: Option<RunId>,
    /// Same-requester tasks that must finish successfully before admission.
    pub wait_for: Vec<String>,
    /// Who asked for the run.
    pub requested_by: Option<Author>,
    /// The speed for this run only.
    pub output_speed: Option<OutputSpeed>,
    /// The skills the person picked, without repeats.
    pub skills: Vec<String>,
}

impl RunRequest {
    /// Associate this execution with a stable identity chosen by the host.
    /// Neither history nor permissions are imported from another execution.
    #[must_use]
    pub fn agent_instance(mut self, id: impl Into<crate::AgentInstanceId>) -> Self {
        self.agent_instance = Some(id.into());
        self
    }

    /// Bind a candidate key to an assignee for this request's delegations.
    /// This does not add or authorize a candidate. A later binding replaces it.
    #[must_use]
    pub fn delegate_instance(
        mut self,
        agent: impl Into<AgentKey>,
        id: impl Into<crate::AgentInstanceId>,
    ) -> Self {
        self.delegate_instances.insert(agent.into(), id.into());
        self
    }

    /// A run of `agent` in a named conversation or an independent root scope.
    pub fn new(scope: impl Into<ExecutionScope>, agent: impl Into<AgentKey>) -> Self {
        let scope = scope.into();
        Self {
            agent_instance: None,
            delegate_instances: std::collections::BTreeMap::new(),
            run_id: scope.standalone_root().cloned(),
            scope,
            agent: agent.into(),
            messages: Vec::new(),
            client_tools: None,
            starts_after: None,
            wait_for: Vec::new(),
            requested_by: None,
            output_speed: None,
            skills: Vec::new(),
        }
    }

    /// Starts an independent operation with its own private history. Supply `run_id` to
    /// retry an admission after a lost response. Without it, each request starts a new run.
    pub fn threadless(agent: impl Into<AgentKey>) -> Self {
        let root = RunId::generate();
        Self::new(ExecutionScope::standalone(&root), agent)
    }

    /// The run's id, chosen by the application. Asking again with an id that exists returns
    /// that run.
    #[must_use]
    pub fn run_id(mut self, run_id: impl Into<RunId>) -> Self {
        let run_id = run_id.into();
        if self.scope.standalone_root().is_some() {
            self.scope = ExecutionScope::standalone(&run_id);
        }
        self.run_id = Some(run_id);
        self
    }

    /// Append user text or a complete message. Supply a [`Message`] with an
    /// explicit ID, author or metadata when the host needs those values.
    #[must_use]
    pub fn message(mut self, message: impl Into<Message>) -> Self {
        self.messages.push(message.into());
        self
    }

    /// Messages to store with the request.
    #[must_use]
    pub fn messages<I>(mut self, messages: I) -> Self
    where
        I: IntoIterator<Item = Message>,
    {
        self.messages.extend(messages);
        self
    }

    /// Tools the client runs. Always sets `Some`, an empty iterator included (the run then
    /// offers no client tool), adding to tools given before. A request without this takes the
    /// client tools of the run it continues.
    #[must_use]
    pub fn client_tools<I>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = ToolSpec>,
    {
        self.client_tools.get_or_insert_with(Vec::new).extend(tools);
        self
    }

    /// The run starts only after that run has ended.
    #[must_use]
    pub fn starts_after(mut self, run_id: impl Into<RunId>) -> Self {
        self.starts_after = Some(run_id.into());
        self
    }

    /// Wait for the selected tasks in this conversation before storing any input.
    /// Waiting does not publish private results or occupy an execution slot.
    #[must_use]
    pub fn wait_for(mut self, tasks: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        self.wait_for
            .extend(tasks.into_iter().map(|id| id.as_ref().to_owned()));
        self
    }

    /// Who asked for the run.
    #[must_use]
    pub fn requested_by(mut self, author: impl Into<Author>) -> Self {
        self.requested_by = Some(author.into());
        self
    }

    /// The speed for this run only.
    #[must_use]
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.output_speed = Some(speed);
        self
    }

    /// A skill the person picked: its body goes into this run's instructions.
    #[must_use]
    pub fn skill(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        if !self.skills.contains(&name) {
            self.skills.push(name);
        }
        self
    }

    /// Picks skills in order. Repeated names are loaded once.
    #[must_use]
    pub fn skills<T: Into<String>>(self, names: impl IntoIterator<Item = T>) -> Self {
        names.into_iter().fold(self, Self::skill)
    }

    /// Checks what the request names: the ids (`INVALID_ID`), and (`INVALID_ARGUMENT`) the
    /// speed (as `OutputSpeed::validate`), each message's content (`Message::validate_input_parts`)
    /// and each client tool's name (`limits::check_tool_name`).
    pub fn validate(&self) -> crate::error::Result<()> {
        self.scope.validate()?;
        if !self.wait_for.is_empty() {
            self.scope.validate_conversation()?;
        }
        if let Some(root) = self.scope.standalone_root() {
            if self.run_id.as_ref() != Some(root) {
                return Err(crate::Error::invalid_argument(
                    "a standalone request must use its root run ID",
                ));
            }
            if self.starts_after.is_some()
                || self
                    .client_tools
                    .as_ref()
                    .is_some_and(|tools| !tools.is_empty())
            {
                return Err(crate::Error::invalid_argument(
                    "a standalone request cannot use starts_after or client tools",
                ));
            }
        }
        self.agent.validate()?;
        if let Some(id) = &self.agent_instance {
            id.validate()?;
        }
        for (key, id) in &self.delegate_instances {
            key.validate()?;
            id.validate()?;
        }

        if let Some(run_id) = &self.run_id {
            run_id.validate()?;
        }
        if let Some(run_id) = &self.starts_after {
            run_id.validate()?;
        }
        if let Some(author) = &self.requested_by {
            author.validate()?;
        }
        for message in &self.messages {
            message.id.validate()?;
            message.validate_input_parts()?;
        }
        for tool in self.client_tools.iter().flatten() {
            crate::limits::check_tool_name(&tool.name)?;
        }
        if let Some(speed) = &self.output_speed {
            speed.validate()?;
        }
        Ok(())
    }
}

/// Options the application selects when it admits an AG-UI request. They apply to
/// newly accepted ordinary messages. The authenticated requester, client tools, run ID,
/// messages and answers come from the request and its handler.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[non_exhaustive]
pub struct AguiRunOptions {
    /// Skills in the order selected, without repeats.
    pub skills: Vec<String>,
    /// Output speed for the new run.
    pub output_speed: Option<OutputSpeed>,
    /// A run the new run must wait for.
    pub starts_after: Option<RunId>,
}

impl AguiRunOptions {
    /// Use the agent's normal settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a selected skill once.
    #[must_use]
    pub fn skill(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        if !self.skills.contains(&name) {
            self.skills.push(name);
        }
        self
    }

    /// Select several skills in order.
    #[must_use]
    pub fn skills<T: Into<String>>(self, names: impl IntoIterator<Item = T>) -> Self {
        names.into_iter().fold(self, Self::skill)
    }

    /// Override streaming speed for a newly created run.
    #[must_use]
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.output_speed = Some(speed);
        self
    }

    /// Wait for this run in the same conversation before starting a new response.
    #[must_use]
    pub fn starts_after(mut self, run: impl Into<RunId>) -> Self {
        self.starts_after = Some(run.into());
        self
    }

    /// Validate the execution options. A worker resolves selected skills at run start.
    pub fn validate(&self) -> crate::Result<()> {
        if let Some(speed) = self.output_speed {
            speed.validate()?;
        }
        if let Some(id) = &self.starts_after {
            id.validate()?;
        }
        Ok(())
    }
}

/// The part of a request that is kept with the run (`st_runs.request`), so any process can
/// start the run or carry it on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoredRunRequest {
    /// Host-selected assignee. Distinct from a team-local execution journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// Host-selected assignees by candidate key. Does not enable delegation.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub delegate_instances: std::collections::BTreeMap<AgentKey, crate::AgentInstanceId>,
    /// Committed message sequences with file parts belonging to this run.
    /// The store binds them at admission and carries them through continuations.
    #[doc(hidden)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_inputs: Vec<u64>,
    /// Unique public message bound by the input transaction. A merged or ambiguous
    /// request has no source. This does not grant access to the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::TaskSource>,
    /// The root reserved by each foreground tool call in this physical run.
    /// Only the team admission transaction may add entries. A continuation
    /// starts with an empty map, even when it inherits the original input.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub task_roots: std::collections::BTreeMap<ToolCallId, String>,
    /// Address of an asynchronous team task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::TeamLink>,
    /// Present only on dedicated dispatch runs and their blocking continuations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<crate::MessageId>,
    /// Tools the client runs, as given for this run. `None`: not given, so the run takes the
    /// client tools of the run it continues; `Some(empty)`: it offers none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_tools: Option<Vec<ToolSpec>>,
    /// Skills the person picked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// The speed for this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_speed: Option<OutputSpeed>,
    /// The display name of the person the run was requested for, as given in the request. The
    /// id is the run row's `requested_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_name: Option<String>,
    /// The `delegate_task` call whose task this run does (subagents.md). Set by the engine when it
    /// admits a sub-agent's run; a `RunRequest` cannot give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_parent: Option<SubagentParent>,
}

/// The parent of a sub-agent's run: the conversation, the run and the `delegate_task` call that gave
/// the task, and the question that waits for its result (subagents.md "부모의 표시"). Kept with
/// the child's request; only the engine makes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentParent {
    scope: ExecutionScope,
    run_id: RunId,
    tool_call_id: ToolCallId,
    question_id: QuestionId,
    #[serde(default)]
    context: SubagentContext,
    // A continuation stays subject to the original delegation's permission to ask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allows_questions: bool,
}

impl SubagentParent {
    /// Built by the engine, and by tests.
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        scope: ExecutionScope,
        run_id: RunId,
        tool_call_id: ToolCallId,
        context: SubagentContext,
    ) -> Self {
        Self {
            question_id: QuestionId::for_call(&tool_call_id),
            scope,
            run_id,
            tool_call_id,
            context,
            allows_questions: false,
        }
    }

    /// Pin the permission to ask before admitting the first child run.
    #[doc(hidden)]
    #[must_use]
    pub fn with_questions(mut self, enabled: bool) -> Self {
        self.allows_questions = enabled;
        self
    }

    /// Whether the admitting parent allowed this child to ask for approval.
    #[must_use]
    pub fn allows_questions(&self) -> bool {
        self.allows_questions
    }

    /// The parent's scope: the conversation the `delegate_task` call was made in.
    #[must_use]
    pub fn scope(&self) -> &ExecutionScope {
        &self.scope
    }

    /// The conversation ID of the parent, or `None` when the parent is an independent
    /// execution.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&ThreadId> {
        self.scope.conversation_id()
    }

    /// The run that made the `delegate_task` call.
    #[must_use]
    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// The `delegate_task` call.
    #[must_use]
    pub fn tool_call_id(&self) -> &ToolCallId {
        &self.tool_call_id
    }

    /// The parent's question that waits for this run's result.
    #[must_use]
    pub fn question_id(&self) -> &QuestionId {
        &self.question_id
    }

    /// What the child started from, as the parent agent registered it.
    #[must_use]
    pub fn context(&self) -> SubagentContext {
        self.context
    }
}

/// How a run ended (api.md: four outcomes).
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The agent is done. A run that called a client tool ends this way too.
    Succeeded,
    /// The agent asked a person and cannot go on without the answer.
    Interrupted(Vec<Interrupt>),
    /// The run was stopped.
    Cancelled,
    /// The run failed.
    Failed(Error),
}

/// What `handle.wait()` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    /// How the run ended.
    pub outcome: Outcome,
    /// What the run added to the thread.
    pub messages: Vec<Message>,
    /// The tokens it used.
    pub usage: Usage,
    /// The calls the client has to run.
    pub client_tool_calls: Vec<ToolCall>,
    /// Everything the run left open.
    pub pending_questions: Vec<PendingQuestion>,
}

impl RunResult {
    /// The last complete assistant message, preserving the order of text and files.
    #[must_use]
    pub fn answer(&self) -> Option<&Message> {
        last_answer(&self.messages)
    }

    /// The content of the last complete assistant message, or "".
    #[must_use]
    pub fn text(&self) -> String {
        self.answer()
            .map_or_default(|message| message.content.clone())
    }

    /// Files of a successful run's visible final answer, in order.
    pub fn attachments(&self) -> impl Iterator<Item = &FileRef> {
        answer_files(&self.outcome, self.answer())
    }
}

fn last_answer(messages: &[Message]) -> Option<&Message> {
    messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant && !message.incomplete)
}

// Preserve text() on partial and failed runs, but never promote intermediate
// files or fall back to an earlier message when the last turn is private.
fn answer_files<'a>(
    outcome: &Outcome,
    answer: Option<&'a Message>,
) -> impl Iterator<Item = &'a FileRef> {
    answer
        .filter(|m| {
            matches!(outcome, Outcome::Succeeded)
                && m.visible
                && m.for_agent.is_none()
                && m.tool_calls.is_empty()
        })
        .into_iter()
        .flat_map(Message::attachments)
}

/// What a finished run was: what it was asked and what it answered, each cut short
/// (`st_runs.summary`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The execution scope, including standalone runs reported to observers.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
    /// The agent.
    pub agent: AgentKey,
    /// What it was asked.
    pub request: String,
    /// What it answered.
    pub response: String,
    /// When it finished.
    #[serde(with = "crate::timestamp")]
    pub finished_at: UtcDateTime,
}

/// Which conversation summaries to find.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct RunSummaryQuery {
    /// Of this agent's runs. `None`: any.
    pub agent: Option<AgentKey>,
    /// Of runs in these named conversations. `None` matches any conversation.
    /// An empty list matches nothing.
    pub threads: Option<Vec<ThreadId>>,
    /// At most this many. `None`: no limit.
    pub limit: Option<u32>,
}

impl RunSummaryQuery {
    /// Every conversation summary.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Of this agent's runs.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// Of runs in these threads only; an empty list matches nothing. Always sets `Some`,
    /// adding to a list given before. Thread ids may be given as strings.
    #[must_use]
    pub fn threads<I>(mut self, threads: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<ThreadId>,
    {
        self.threads
            .get_or_insert_with(Vec::new)
            .extend(threads.into_iter().map(Into::into));
        self
    }

    /// At most this many.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Checks the agent and conversation identifiers supplied by the query.
    pub fn validate(&self) -> crate::error::Result<()> {
        if let Some(agent) = &self.agent {
            agent.validate()?;
        }
        self.threads
            .iter()
            .flatten()
            .try_for_each(ThreadId::validate)
    }
}

/// What an observer is given (api.md "앱이 끼어드는 자리").
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedRun {
    /// First run in the request's blocking continuation chain. Absent
    /// for private task turns, synchronous delegates and unowned runs.
    pub request: Option<crate::RunRef>,
    /// Committed background root IDs launched by this request through this
    /// turn. These identify work, not access to the target conversations.
    pub task_roots: Vec<String>,
    /// The run.
    pub run_id: RunId,
    /// The thread.
    pub scope: ExecutionScope,
    /// The agent.
    pub agent: AgentKey,
    /// Who asked for it.
    pub requested_by: Option<Author>,
    /// How it ended.
    pub outcome: Outcome,
    /// What it was asked and answered.
    pub run_summary: Option<RunSummary>,
    /// The tokens it used.
    pub usage: Usage,
    /// When it started.
    pub started_at: UtcDateTime,
    /// When it finished.
    pub finished_at: UtcDateTime,
    messages: Vec<Message>,
    parent: Option<SubagentParent>,
}

impl FinishedRun {
    /// Built by the engine, and by tests.
    #[allow(clippy::too_many_arguments)] // one argument per field, as api.md lists them
    #[must_use]
    pub fn new(
        run_id: RunId,
        scope: ExecutionScope,
        agent: AgentKey,
        requested_by: Option<Author>,
        outcome: Outcome,
        run_summary: Option<RunSummary>,
        usage: Usage,
        started_at: UtcDateTime,
        finished_at: UtcDateTime,
        messages: Vec<Message>,
    ) -> Self {
        Self {
            request: None,
            task_roots: Vec::new(),
            run_id,
            scope,
            agent,
            requested_by,
            outcome,
            run_summary,
            usage,
            started_at,
            finished_at,
            messages,
            parent: None,
        }
    }

    /// The same run, as a sub-agent's run with this parent.
    #[must_use]
    pub fn with_parent(mut self, parent: Option<SubagentParent>) -> Self {
        self.parent = parent;
        self
    }

    /// The `delegate_task` call whose task the run did; `None` for a run that is not a sub-agent's
    /// (subagents.md "앱이 읽는 것").
    #[must_use]
    pub fn parent(&self) -> Option<&SubagentParent> {
        self.parent.as_ref()
    }

    /// The same last complete answer as [`RunResult::answer`].
    #[must_use]
    pub fn answer(&self) -> Option<&Message> {
        last_answer(&self.messages)
    }

    /// The whole answer: the content of the last complete assistant message, or "".
    #[must_use]
    pub fn text(&self) -> String {
        self.answer()
            .map_or_default(|message| message.content.clone())
    }

    /// Files of a successful run's visible final answer, in order.
    pub fn attachments(&self) -> impl Iterator<Item = &FileRef> {
        answer_files(&self.outcome, self.answer())
    }

    /// What the run added to the thread.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }
}

/// Where a subscription starts and when it ends (output.md "구독").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subscribe {
    start: SubscribeStart,
    until_idle: bool,
}

/// Where a subscription starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeStart {
    /// A first join: what a newcomer needs, then what comes.
    Join,
    /// After this event sequence number.
    After(u64),
    /// From the thread's first event.
    Beginning,
}

impl Subscribe {
    /// A first join.
    #[must_use]
    pub fn join() -> Self {
        Self {
            start: SubscribeStart::Join,
            until_idle: false,
        }
    }

    /// After this event sequence number.
    #[must_use]
    pub fn after(seq: u64) -> Self {
        Self {
            start: SubscribeStart::After(seq),
            until_idle: false,
        }
    }

    /// From the beginning.
    #[must_use]
    pub fn beginning() -> Self {
        Self {
            start: SubscribeStart::Beginning,
            until_idle: false,
        }
    }

    /// Ends the subscription when the thread is idle.
    #[must_use]
    pub fn until_idle(mut self) -> Self {
        self.until_idle = true;
        self
    }

    /// Where it starts.
    #[must_use]
    pub fn start(&self) -> SubscribeStart {
        self.start
    }

    /// Whether it ends when the thread is idle.
    #[must_use]
    pub fn ends_when_idle(&self) -> bool {
        self.until_idle
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_run_request_collects_what_it_is_given() {
        let thread = ExecutionScope::from("t-1");
        let request = RunRequest::new(&thread, "assistant")
            .run_id(format!("run-{}", 1))
            .message(Message::user("안녕").author("user:1"))
            .messages([Message::user("하나 더")])
            .client_tools([ToolSpec::builder("open_project")
                .description("Open a project.")
                .parameters(json!({}))
                .build()])
            .starts_after("run-0")
            .requested_by(Author::user("1"))
            .output_speed(OutputSpeed::chars_per_sec(60))
            .skill("meeting-notes")
            .skill("meeting-notes")
            .skill("tone");
        assert_eq!(request.scope, thread);
        assert_eq!(request.agent, AgentKey::from("assistant"));
        assert_eq!(request.run_id, Some(RunId::from("run-1")));
        assert_eq!(request.messages.len(), 2);
        assert_eq!(
            request
                .client_tools
                .as_deref()
                .map(|tools| tools[0].name.as_str()),
            Some("open_project")
        );
        assert_eq!(request.starts_after, Some(RunId::from("run-0")));
        assert_eq!(request.requested_by, Some(Author::user("1")));
        assert_eq!(request.output_speed, Some(OutputSpeed::chars_per_sec(60)));
        assert_eq!(request.skills, ["meeting-notes", "tone"]);

        let bare = RunRequest::new(&thread, "assistant");
        assert_eq!(bare.run_id, None);
        assert_eq!(bare.requested_by, None);
        assert_eq!(bare.client_tools, None);
    }

    #[test]
    fn string_input_is_user_text_and_explicit_messages_keep_identity() {
        let original = Message::user("explicit").id("kept").author("user:sam");
        let request = RunRequest::threadless("desk")
            .run_id("visit")
            .message("first")
            .message(String::from("second"))
            .message(original.clone());
        request.validate().unwrap();
        let messages = request.messages;
        assert_eq!(request.scope.standalone_root(), request.run_id.as_ref());
        assert_ne!(messages[0].id, messages[1].id);
        for message in &messages[..2] {
            assert_eq!(message.role, Role::User);
            assert!(message.author.is_none());
        }
        assert_eq!(messages[0].text(), "first");
        assert_eq!(messages[1].text(), "second");
        assert_eq!(messages[2], original);
    }

    #[test]
    fn named_and_standalone_requests_validate_file_only_and_untrusted_input() {
        let file = FileRef::new("sample", 5, "측정.csv", "text/csv", 25).unwrap();
        let input = Message::user("").attachment(file.clone());
        let mut inconsistent = input.clone();
        inconsistent.content = "extra text".into();
        let mut missing_text = input.clone();
        missing_text
            .parts
            .push(crate::ContentPart::Text("extra text".into()));
        let mut forged = Message::tool("call", "done");
        forged.deliverables.push(file.clone());
        let invalid = Message::user("attachment").attachment(FileRef {
            size: u64::MAX,
            ..file
        });
        for request in [
            RunRequest::new("thread", "desk"),
            RunRequest::threadless("desk"),
        ] {
            request.clone().message(input.clone()).validate().unwrap();
            for bad in [&inconsistent, &missing_text, &forged, &invalid] {
                assert_eq!(
                    request
                        .clone()
                        .message(bad.clone())
                        .validate()
                        .unwrap_err()
                        .code(),
                    crate::ErrorCode::InvalidArgument
                );
            }
        }
    }

    #[test]
    fn empty_client_tools_given_offer_none_and_not_given_inherits() {
        let thread = ExecutionScope::from("t-1");
        assert_eq!(RunRequest::new(&thread, "assistant").client_tools, None);
        assert_eq!(
            RunRequest::new(&thread, "assistant")
                .client_tools(Vec::<ToolSpec>::new())
                .client_tools,
            Some(Vec::new())
        );
        for (stored, json) in [
            (StoredRunRequest::default(), json!({})),
            (
                StoredRunRequest {
                    file_inputs: vec![1, 7],
                    ..StoredRunRequest::default()
                },
                json!({ "file_inputs": [1, 7] }),
            ),
            (
                StoredRunRequest {
                    client_tools: Some(Vec::new()),
                    ..StoredRunRequest::default()
                },
                json!({ "client_tools": [] }),
            ),
            (
                StoredRunRequest {
                    client_tools: Some(vec![
                        ToolSpec::builder("open_project")
                            .description("Open a project.")
                            .parameters(json!({ "type": "object" }))
                            .build(),
                    ]),
                    ..StoredRunRequest::default()
                },
                json!({ "client_tools": [{
                    "name": "open_project",
                    "description": "Open a project.",
                    "parameters": { "type": "object" },
                }] }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&stored).unwrap(), json);
            assert_eq!(
                serde_json::from_value::<StoredRunRequest>(json).unwrap(),
                stored
            );
        }
    }

    #[test]
    fn a_run_request_checks_its_ids_and_its_speed() {
        let thread = ExecutionScope::from("t-1");
        RunRequest::new(&thread, "assistant")
            .output_speed(OutputSpeed::chars_per_sec(40))
            .validate()
            .unwrap();
        assert_eq!(
            RunRequest::new(&thread, "assistant")
                .output_speed(OutputSpeed::chars_per_sec(-1))
                .validate()
                .unwrap_err()
                .code(),
            crate::error::ErrorCode::InvalidArgument
        );
        assert_eq!(
            RunRequest::new(ExecutionScope::from("t 1"), "assistant")
                .validate()
                .unwrap_err()
                .code(),
            crate::error::ErrorCode::InvalidId
        );
    }

    #[test]
    fn a_stored_run_request_round_trips_through_json_in_its_stored_shape() {
        let request = StoredRunRequest {
            agent_instance: None,
            delegate_instances: std::collections::BTreeMap::new(),
            file_inputs: Vec::new(),
            source: None,
            task_roots: std::collections::BTreeMap::new(),
            team: None,
            dispatch_id: None,
            client_tools: Some(vec![
                ToolSpec::builder("open_project")
                    .description("Open a project.")
                    .parameters(json!({ "type": "object" }))
                    .build(),
            ]),
            skills: vec!["tone".into()],
            output_speed: Some(OutputSpeed::chars_per_sec(40)),
            requested_by_name: None,
            subagent_parent: None,
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json,
            json!({
                "client_tools": [{
                    "name": "open_project",
                    "description": "Open a project.",
                    "parameters": { "type": "object" },
                }],
                "skills": ["tone"],
                "output_speed": { "mode": "chars_per_sec", "chars_per_sec": 40.0, "max_lag": 2000 },
            })
        );
        assert_eq!(
            serde_json::from_value::<StoredRunRequest>(json).unwrap(),
            request
        );
        assert_eq!(
            serde_json::to_value(StoredRunRequest::default()).unwrap(),
            json!({})
        );
        assert_eq!(
            serde_json::from_value::<StoredRunRequest>(json!({})).unwrap(),
            StoredRunRequest::default()
        );
    }

    #[test]
    fn a_stored_run_request_keeps_the_requester_s_name_when_it_has_one() {
        let named = StoredRunRequest {
            requested_by_name: Some("민수".into()),
            ..StoredRunRequest::default()
        };
        let json = serde_json::to_value(&named).unwrap();
        assert_eq!(json, json!({ "requested_by_name": "민수" }));
        assert_eq!(
            serde_json::from_value::<StoredRunRequest>(json).unwrap(),
            named
        );
        let unnamed = serde_json::to_value(StoredRunRequest::default()).unwrap();
        assert!(unnamed.get("requested_by_name").is_none());
        assert_eq!(
            serde_json::from_value::<StoredRunRequest>(json!({ "skills": ["tone"] }))
                .unwrap()
                .requested_by_name,
            None
        );
    }

    #[test]
    fn a_run_summary_round_trips_through_json_in_its_stored_shape() {
        let finished_at = time::macros::utc_datetime!(2026-11-16 09:00);
        let summary = RunSummary {
            scope: "t-1".into(),
            run_id: "r-1".into(),
            agent: "assistant".into(),
            request: "회의를 취소해 줘".into(),
            response: "취소했습니다".into(),
            finished_at,
        };
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            json,
            json!({
                "scope": {"conversation": "t-1"},
                "run_id": "r-1",
                "agent": "assistant",
                "request": "회의를 취소해 줘",
                "response": "취소했습니다",
                "finished_at": "2026-11-16T09:00:00Z",
            })
        );
        assert_eq!(serde_json::from_value::<RunSummary>(json).unwrap(), summary);
    }

    #[test]
    fn subscribe_join_after_beginning_and_until_idle() {
        assert_eq!(Subscribe::join().start(), SubscribeStart::Join);
        assert_eq!(Subscribe::after(42).start(), SubscribeStart::After(42));
        assert_eq!(Subscribe::beginning().start(), SubscribeStart::Beginning);
        assert!(!Subscribe::join().ends_when_idle());
        let until = Subscribe::after(7).until_idle();
        assert!(until.ends_when_idle());
        assert_eq!(until.start(), SubscribeStart::After(7));
    }

    #[test]
    fn the_text_of_a_result_is_its_last_complete_assistant_message() {
        let mut cut = Message::assistant("쓰다 만");
        cut.incomplete = true;
        let result = RunResult {
            outcome: Outcome::Succeeded,
            messages: vec![
                Message::assistant("첫 답"),
                Message::tool("call-1", "결과"),
                Message::assistant("끝 답"),
                cut,
                Message::reasoning("생각"),
            ],
            usage: Usage::default(),
            client_tool_calls: Vec::new(),
            pending_questions: Vec::new(),
        };
        assert_eq!(result.text(), "끝 답");
        let empty = RunResult {
            messages: vec![Message::tool("call-1", "결과")],
            ..result
        };
        assert_eq!(empty.text(), "");
    }

    #[test]
    fn only_the_last_complete_assistant_answer_supplies_files() {
        let final_file = FileRef::new("plot", 2, "plot.png", "image/png", 57).unwrap();
        let other = FileRef::new("plot", 1, "plot.png", "image/png", 38).unwrap();
        let mut tool = Message::tool("call", "preview").attachment(other.clone());
        tool.deliverables.push(other.clone());
        let answer = Message::assistant("").attachment(final_file.clone());
        let mut result = RunResult {
            outcome: Outcome::Succeeded,
            messages: vec![
                Message::assistant("Earlier").attachment(other.clone()),
                tool,
                answer.clone(),
                Message::assistant("cut").attachment(other).incomplete(true),
            ],
            usage: Usage::default(),
            client_tool_calls: Vec::new(),
            pending_questions: Vec::new(),
        };
        assert_eq!(result.text(), "");
        assert_eq!(result.answer(), Some(&answer));
        assert_eq!(result.attachments().collect::<Vec<_>>(), [&final_file]);
        let now = UtcDateTime::now();
        let finished = FinishedRun::new(
            "r".into(),
            "t".into(),
            "desk".into(),
            None,
            Outcome::Succeeded,
            None,
            Usage::default(),
            now,
            now,
            result.messages.clone(),
        );
        assert_eq!(finished.answer(), result.answer());
        assert_eq!(finished.attachments().collect::<Vec<_>>(), [&final_file]);
        for outcome in [
            Outcome::Interrupted(Vec::new()),
            Outcome::Cancelled,
            Outcome::Failed(Error::invalid_argument("failed")),
        ] {
            result.outcome = outcome;
            assert!(result.attachments().next().is_none());
        }
        result.outcome = Outcome::Succeeded;
        let progress = Message::assistant("working").attachment(final_file);
        for hidden in [
            progress.clone().visible(false),
            progress.clone().for_agent("private"),
            progress.tool_calls([ToolCall::new("call", "export", "{}")]),
        ] {
            result.messages.push(hidden);
            assert_eq!(result.text(), "working");
            assert!(result.attachments().next().is_none());
        }
        result.messages.push(Message::assistant("Just text"));
        assert_eq!(result.text(), "Just text");
        assert!(result.attachments().next().is_none());
    }

    #[test]
    fn a_finished_run_reads_like_a_result() {
        let now = UtcDateTime::now();
        let run = FinishedRun::new(
            "r-1".into(),
            "t-1".into(),
            "assistant".into(),
            Some(Author::user("1")),
            Outcome::Succeeded,
            None,
            Usage::default(),
            now,
            now,
            vec![Message::assistant("답")],
        );
        assert_eq!(run.text(), "답");
        assert_eq!(run.messages().len(), 1);
    }

    #[test]
    fn a_run_is_finished_unless_queued_or_running() {
        assert!(!RunStatus::Queued.is_finished());
        assert!(!RunStatus::Running.is_finished());
        for status in [
            RunStatus::Interrupted,
            RunStatus::Succeeded,
            RunStatus::Failed,
            RunStatus::Cancelled,
            RunStatus::Merged,
        ] {
            assert!(status.is_finished(), "{status:?}");
        }
    }

    #[test]
    fn a_run_summary_query_keeps_its_filters() {
        let query = RunSummaryQuery::new()
            .agent("assistant")
            .threads(["t-1"])
            .limit(5);
        assert_eq!(query.agent, Some(AgentKey::from("assistant")));
        assert_eq!(query.threads, Some(vec![ThreadId::from("t-1")]));
        assert_eq!(query.limit, Some(5));
        assert_eq!(RunSummaryQuery::new().limit, None);
    }

    #[test]
    fn an_empty_thread_list_is_a_scope_of_nothing_not_of_everything() {
        assert_eq!(RunSummaryQuery::new().threads, None);
        assert_eq!(
            RunSummaryQuery::new()
                .threads(Vec::<ThreadId>::new())
                .threads,
            Some(Vec::new())
        );
        assert_eq!(
            RunSummaryQuery::new()
                .threads(["t-1"])
                .threads(["t-2"])
                .threads,
            Some(vec![ThreadId::from("t-1"), ThreadId::from("t-2")])
        );
    }

    #[test]
    fn a_subagent_parent_is_kept_with_the_request_and_read_back() {
        let parent = SubagentParent::new(
            "t-1".into(),
            "r-1".into(),
            "call-1".into(),
            SubagentContext::Conversation,
        );
        assert_eq!(
            parent.question_id(),
            &QuestionId::for_call(&"call-1".into())
        );
        assert_eq!(parent.conversation_id().map(ThreadId::as_str), Some("t-1"));
        let request = StoredRunRequest {
            subagent_parent: Some(parent.clone()),
            ..StoredRunRequest::default()
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["subagent_parent"]["context"], "conversation");
        assert!(json["subagent_parent"].get("allows_questions").is_none());
        let pinned = parent.clone().with_questions(true);
        let stored = serde_json::to_value(&pinned).unwrap();
        assert!(
            serde_json::from_value::<SubagentParent>(stored)
                .unwrap()
                .allows_questions()
        );
        let back = serde_json::from_value::<StoredRunRequest>(json).unwrap();
        assert_eq!(back.subagent_parent.as_ref(), Some(&parent));
        assert_eq!(
            back.subagent_parent.unwrap().context(),
            SubagentContext::Conversation
        );
        // A request kept before sub-agents reads back without a parent.
        assert_eq!(
            serde_json::from_value::<StoredRunRequest>(json!({}))
                .unwrap()
                .subagent_parent,
            None
        );
    }
}
