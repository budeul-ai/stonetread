//! Questions left for the outside, and their answers (storage.md "질문"; api.md "권한",
//! "메시지, run, 구독"; output.md "승인 질문이 싣는 것").
//!
//! A question is an approval, an input, a client tool call, a sub-agent's task, or "run it
//! again?" for a call whose result is unknown. A blocking one ends the run; the AG-UI interrupts
//! are the blocking approvals, inputs and retries.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::UtcDateTime;

use crate::gate::{Remember, RememberOffer};
use crate::id::{AgentKey, Author, MessageId, QuestionId, RunId, ToolCallId};

/// What kind of question, as SQL's `st_questions.kind` spells it.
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
pub enum QuestionKind {
    /// May this call run?
    Approval,
    /// A person's answer: a gate's input, `ask_user`, or a question a tool posted.
    Input,
    /// A tool the client runs, waiting for its result.
    ClientTool,
    /// An unknown result. Check [`PendingQuestion::is_observation_only`]
    /// before offering to run it again.
    Retry,
    /// A `delegate_task` call parked while a sub-agent's run does its task (subagents.md). Only the
    /// engine closes it, with the child's result; it is never an interrupt.
    Subagent,
}

impl QuestionKind {
    // Ordinary retries have no schema. Only the engine creates retry
    // questions. Never infer this restriction from the displayed message.
    pub(crate) fn observation_only(self, schema: Option<&Value>) -> bool {
        self == Self::Retry && schema.is_some_and(|s| s["properties"]["approved"]["const"] == false)
    }

    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The kind spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// Where a question stands, as SQL's `st_questions.status` spells it.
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
pub enum QuestionStatus {
    /// Open.
    Pending,
    /// Answered; the first answer won.
    Answered,
    /// Closed by a stop or an explicit policy withdrawal, without an answer.
    Cancelled,
    /// Nobody answered in time.
    Expired,
}

impl QuestionStatus {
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
}

/// What a tool posts without waiting
/// (`cx.post_question(Question::new("..").choices([..]))`, api.md "기다리지 않고 묻는다").
/// Built with its methods; the fields read back what was given.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Question {
    /// The question's text.
    pub message: String,
    /// The answers a person can pick from, in order.
    pub choices: Vec<String>,
    /// A JSON Schema for the answer.
    pub response_schema: Option<Value>,
    /// How long the question stays open. `None`: the Runtime's `question_timeout`.
    pub expires_in: Option<Duration>,
}

impl Question {
    /// A question with this message, no choices and no schema.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            choices: Vec::new(),
            response_schema: None,
            expires_in: None,
        }
    }

    /// The answers a person can pick from.
    #[must_use]
    pub fn choices<I, S>(mut self, choices: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.choices = choices.into_iter().map(Into::into).collect();
        self
    }

    /// A JSON Schema for the answer.
    #[must_use]
    pub fn response_schema(mut self, schema: Value) -> Self {
        self.response_schema = Some(schema);
        self
    }

    /// How long the question stays open. Without it, the Runtime's `question_timeout`.
    #[must_use]
    pub fn expires_in(mut self, d: Duration) -> Self {
        self.expires_in = Some(d);
        self
    }
}

/// What `post_question` returns: the posted question's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedQuestion {
    /// The question's id.
    pub id: QuestionId,
}

/// Where an invocation was requested, independent of its private execution journal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CallOrigin {
    /// Original conversation, when present.
    pub thread: Option<crate::ThreadId>,
    /// The specific task, even when an instance was reused.
    pub task: Option<String>,
    /// First run of a synchronous delegation.
    pub subagent: Option<RunId>,
    /// Agent keys from the initiator through the executing agent.
    pub path: Vec<AgentKey>,
}

impl CallOrigin {
    /// A call created directly in this execution scope.
    #[must_use]
    pub fn direct(scope: &crate::ExecutionScope, agent: &AgentKey) -> Self {
        Self {
            thread: scope.conversation_id().cloned(),
            path: vec![agent.clone()],
            ..Self::default()
        }
    }

    /// Whether a task or a sub-agent made the call.
    #[must_use]
    pub fn is_delegated(&self) -> bool {
        self.task.is_some() || self.subagent.is_some()
    }

    fn empty(&self) -> bool {
        self.thread.is_none() && !self.is_delegated() && self.path.is_empty()
    }
}

/// What is stored in `st_questions.body`: written once, read whole. The client sees its
/// pending-question projection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuestionBody {
    /// Stable recipient selected by the host, distinct from the local journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// Trusted source of an approval. Older bodies have no origin.
    #[serde(default, skip_serializing_if = "CallOrigin::empty")]
    pub origin: CallOrigin,
    /// The question's text.
    pub message: String,
    /// The answers a person can pick from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// A JSON Schema for the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_schema: Option<Value>,
    /// Approval, retry, a gate's input: the tool's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The stored arguments, as the model wrote them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    /// Who asked for the asking run, with the display name if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<Author>,
    /// A toolset tool's toolset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset: Option<String>,
    /// The label of the account the call uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The account's owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_owner: Option<Author>,
    /// The execution destination fixed by the host, separate from the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::ToolTarget>,
    /// What the answer may remember. `None`: nothing was offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<RememberOffer>,
    /// The prepared arguments and authorization terms this answer can authorize.
    /// Used by the engine and excluded from the client-facing question view.
    #[doc(hidden)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_fingerprint: Option<String>,
    /// A parked `delegate_task` call: the sub-agent and its run (subagents.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentTask>,
}

impl QuestionBody {
    /// Restrict this retry to a refusal or a separate, trusted host read.
    /// Keep the restriction in the stored and client-visible answer schema.
    #[doc(hidden)]
    pub fn wait_for_observation(&mut self) {
        self.message = "The original reply is unknown. Waiting for independent verification. This action cannot be sent again. Reject to stop waiting.".into();
        self.response_schema = Some(json!({
            "type": "object",
            "properties": {"approved": {"const": false}, "reason": {"type": "string"}},
            "required": ["approved"],
            "additionalProperties": false
        }));
    }
}

/// What a `subagent` question keeps of the task it waits for: enough to announce the child
/// again when the run that carries the parent on reads its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTask {
    /// The sub-agent's key.
    pub agent: AgentKey,
    /// The child run, in its own standalone scope.
    pub run_id: RunId,
    /// The description the parent agent registered for the sub-agent.
    pub description: String,
    /// The assistant message that made the `delegate_task` call.
    pub message: MessageId,
    /// The steps the asking run had taken when it parked the call, with those it inherited:
    /// the run that carries it on starts from the most of its results' (subagents.md "단계
    /// 한도"), so `max_steps` bounds a chain of delegations.
    #[serde(default)]
    pub steps: u32,
}

/// A question that is open (`snapshot().pending_questions`, `RunResult::pending_questions`, the
/// argument of `may_answer`). The fields of api.md's table, plus `choices`, `response_schema`
/// and `tool_call_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingQuestion {
    /// Exact journal of the asking run, distinct from the originating conversation.
    pub scope: crate::ExecutionScope,
    /// Store creation time. Unsaved cards use the Unix epoch.
    #[serde(with = "crate::timestamp")]
    pub created_at: UtcDateTime,
    /// Stable recipient selected by the host, distinct from the local journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// Source of this question, including any delegation.
    #[serde(default, skip_serializing_if = "CallOrigin::empty")]
    pub origin: CallOrigin,
    /// The question's id.
    pub id: QuestionId,
    /// Its kind.
    pub kind: QuestionKind,
    /// Whether the agent waits for it.
    pub blocking: bool,
    /// Whether answering it lets a tool call run (approval, retry, a gate's input).
    pub gates_call: bool,
    /// The agent that asked.
    pub agent: AgentKey,
    /// The run that asked.
    pub run_id: RunId,
    /// Who asked for the asking run.
    pub requested_by: Option<Author>,
    /// The question's text.
    pub message: String,
    /// The answers a person can pick from.
    pub choices: Vec<String>,
    /// A JSON Schema for the answer.
    pub response_schema: Option<Value>,
    /// Approval and retry: the tool's name.
    pub tool: Option<String>,
    /// Approval and retry: the stored arguments.
    pub arguments: Option<String>,
    /// The tool call the question belongs to.
    pub tool_call_id: Option<ToolCallId>,
    /// A toolset tool's toolset.
    pub toolset: Option<String>,
    /// The label of the account the call uses.
    pub account: Option<String>,
    /// The account's owner.
    pub account_owner: Option<Author>,
    /// The execution destination fixed by the host, separate from the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::ToolTarget>,
    /// What the answer may remember. `None`: nothing was offered.
    pub remember: Option<RememberOffer>,
    /// When it expires. `None`: never, or (a client tool call) the clock is not running.
    #[serde(default, with = "crate::timestamp::option")]
    pub expires_at: Option<UtcDateTime>,
    /// A `subagent` question: the sub-agent and its task, from which its announcement is made
    /// again (subagents.md "AG-UI").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentTask>,
}

impl PendingQuestion {
    /// Address the question on its own run, even after a follow-up reused a journal.
    /// The host must authenticate the responder and recheck the current permissions.
    #[must_use]
    pub fn run_ref(&self) -> crate::RunRef {
        crate::RunRef::new(&self.scope, &self.run_id)
    }

    /// The selected connection, excluding any fixed execution destination.
    #[must_use]
    pub fn connection(&self) -> Option<crate::ToolConnection> {
        crate::ToolConnection::from_binding(self.account.as_deref(), self.account_owner.as_ref())
    }
}

impl PendingQuestion {
    /// This pending retry only waits for a trusted host observation.
    /// Offer a refusal to stop waiting. Approval cannot resend the call.
    #[must_use]
    pub fn is_observation_only(&self) -> bool {
        self.kind.observation_only(self.response_schema.as_ref())
    }

    /// A minimal card for testing a policy. Approval and retry cards gate a call by default.
    #[must_use]
    pub fn new(id: QuestionId, kind: QuestionKind, agent: AgentKey, run_id: RunId) -> Self {
        let gates_call = matches!(kind, QuestionKind::Approval | QuestionKind::Retry);
        Self {
            id,
            kind,
            agent,
            scope: crate::ExecutionScope::standalone(&run_id),
            created_at: UtcDateTime::UNIX_EPOCH,
            agent_instance: None,
            run_id,
            blocking: gates_call,
            gates_call,
            origin: CallOrigin::default(),
            requested_by: None,
            message: String::new(),
            choices: Vec::new(),
            response_schema: None,
            tool: None,
            arguments: None,
            tool_call_id: None,
            toolset: None,
            account: None,
            account_owner: None,
            target: None,
            remember: None,
            expires_at: None,
            subagent: None,
        }
    }

    /// The default authority on a gated call is its account owner or, absent one, its requester.
    #[must_use]
    pub fn default_may_answer(&self, by: &Author) -> bool {
        !self.gates_call || self.account_owner.as_ref().or(self.requested_by.as_ref()) == Some(by)
    }
}

/// An open blocking approval, input or retry question, as `Outcome::Interrupted` carries it.
pub type Interrupt = PendingQuestion;

/// What an answer says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerKind {
    /// Yes: for an approval or a retry question.
    Approve,
    /// No, with a reason (possibly empty): for any blocking question.
    Reject {
        /// Why, for the model to read.
        reason: String,
    },
    /// An input question's answer (a gate's input, a blocking `ask_user`).
    Reply(Value),
}

/// A person's answer to a blocking question. An approval or a retry question takes `Approve`
/// or `Reject`; an input question takes `Reply` or `Reject` (A3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Answer {
    /// The question it answers.
    pub question_id: QuestionId,
    /// What it says.
    pub kind: AnswerKind,
    /// How far an approval is remembered. `None`: this once.
    pub remember: Option<Remember>,
}

impl Answer {
    /// Approves once. An observation-only retry always rejects this answer.
    pub fn approve(question_id: impl Into<QuestionId>) -> Self {
        Self::of(question_id.into(), AnswerKind::Approve)
    }

    /// Refuses, with an empty reason; `.reason(..)` gives one.
    pub fn reject(question_id: impl Into<QuestionId>) -> Self {
        Self::of(
            question_id.into(),
            AnswerKind::Reject {
                reason: String::new(),
            },
        )
    }

    /// Answers an input question with a value.
    pub fn reply(question_id: impl Into<QuestionId>, value: Value) -> Self {
        Self::of(question_id.into(), AnswerKind::Reply(value))
    }

    fn of(question_id: QuestionId, kind: AnswerKind) -> Self {
        Self {
            question_id,
            kind,
            remember: None,
        }
    }

    /// Remembers an approval in this thread or in every thread. Meant for `Approve`; on any
    /// other answer it is kept as given, and the runtime refuses it.
    #[must_use]
    pub fn remember(mut self, scope: Remember) -> Self {
        self.remember = Some(scope);
        self
    }

    /// The reason of a refusal. Changes nothing on another answer.
    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        if let AnswerKind::Reject { reason: kept } = &mut self.kind {
            *kept = reason.into();
        }
        self
    }

    /// Whether it approves.
    #[must_use]
    pub fn approves(&self) -> bool {
        matches!(self.kind, AnswerKind::Approve)
    }

    /// The answer as an AG-UI `resume` value: `{"approved": true, "remember"?:
    /// "thread"|"always"}`, `{"approved": false, "reason": ".."}`, or the reply value itself.
    /// Not the stored form: a reply that is itself `{"approved": false, ..}` would read back as
    /// a refusal. A store keeps [`to_stored`](Self::to_stored).
    #[must_use]
    pub fn to_json(&self) -> Value {
        match &self.kind {
            AnswerKind::Approve => match self.remember {
                Some(scope) => json!({ "approved": true, "remember": scope.as_str() }),
                None => json!({ "approved": true }),
            },
            AnswerKind::Reject { reason } => json!({ "approved": false, "reason": reason }),
            AnswerKind::Reply(value) => value.clone(),
        }
    }

    /// Reads an AG-UI `resume` value (what [`to_json`](Self::to_json) writes) for a question
    /// of `kind`. A stored answer is read with [`from_stored`](Self::from_stored).
    ///
    /// For an approval or a retry, an object with `"approved": true` approves (remembering
    /// when `"remember"` is `"thread"` or `"always"`), and anything else refuses, with
    /// `"reason"` when there is one. For an input, `{"approved": false, ..}` refuses and any
    /// other value is the reply. A client tool's result is not an answer and is never read
    /// this way; it is read as an input's would be.
    #[must_use]
    pub fn from_json(question_id: QuestionId, kind: QuestionKind, value: Value) -> Self {
        let approved = value.get("approved").and_then(Value::as_bool);
        let reason = || {
            value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match kind {
            QuestionKind::Approval | QuestionKind::Retry => {
                if approved == Some(true) {
                    let remember = value
                        .get("remember")
                        .and_then(Value::as_str)
                        .and_then(Remember::parse);
                    Self {
                        remember,
                        ..Self::approve(question_id)
                    }
                } else {
                    Self::reject(question_id).reason(reason())
                }
            }
            QuestionKind::Input | QuestionKind::ClientTool | QuestionKind::Subagent => {
                if approved == Some(false) {
                    Self::reject(question_id).reason(reason())
                } else {
                    Self::reply(question_id, value)
                }
            }
        }
    }
}

impl Answer {
    /// The JSON a store keeps in `st_questions.answer`: the serde form of the answer's kind
    /// (with its reason or reply value) and of `remember`. [`from_stored`](Self::from_stored)
    /// reads it back as it was given.
    #[must_use]
    pub fn to_stored(&self) -> Value {
        let mut stored = serde_json::Map::new();
        stored.insert("kind".into(), json!(self.kind));
        if let Some(scope) = self.remember {
            stored.insert("remember".into(), json!(scope));
        }
        Value::Object(stored)
    }

    /// Reads back what [`to_stored`](Self::to_stored) wrote, for the question `question_id`.
    pub fn from_stored(
        question_id: QuestionId,
        stored: Value,
    ) -> std::result::Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Stored {
            kind: AnswerKind,
            #[serde(default)]
            remember: Option<Remember>,
        }
        let stored: Stored = serde_json::from_value(stored)?;
        Ok(Self {
            question_id,
            kind: stored.kind,
            remember: stored.remember,
        })
    }
}

/// A client tool's result handed in without a browser (api.md "메시지, run, 구독").
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClientToolResult {
    /// The call it is the result of.
    pub tool_call_id: ToolCallId,
    /// The result, as the model reads it.
    pub content: String,
    /// The id the sending screen holds for the tool message; the result is stored under it.
    /// `None` (as from `submit_tool_results`): an id is generated.
    pub message_id: Option<MessageId>,
}

impl ClientToolResult {
    /// A result. A string value is taken as it is, anything else as compact JSON.
    pub fn new(tool_call_id: impl Into<ToolCallId>, content: impl Into<Value>) -> Self {
        let content = match content.into() {
            Value::String(text) => text,
            other => other.to_string(),
        };
        Self {
            tool_call_id: tool_call_id.into(),
            content,
            message_id: None,
        }
    }

    /// The id the sending screen holds for the tool message: the result is stored under it
    /// (A6).
    #[must_use]
    pub fn message_id(mut self, id: impl Into<MessageId>) -> Self {
        self.message_id = Some(id.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_answer_is_the_resume_value_approved_true() {
        let answer = Answer::approve("call-1");
        assert!(answer.approves());
        assert_eq!(answer.to_json(), json!({ "approved": true }));
    }

    #[test]
    fn remember_is_written_as_thread_or_always() {
        assert_eq!(
            Answer::approve("call-1")
                .remember(Remember::Thread)
                .to_json(),
            json!({ "approved": true, "remember": "thread" })
        );
        assert_eq!(
            Answer::approve("call-1")
                .remember(Remember::Always)
                .to_json(),
            json!({ "approved": true, "remember": "always" })
        );
        assert_eq!(
            Answer::approve("call-1")
                .remember(Remember::Always)
                .remember,
            Some(Remember::Always)
        );
    }

    #[test]
    fn a_rejection_carries_approved_false_and_the_reason() {
        let answer = Answer::reject("call-1").reason("이미 보냈다");
        assert!(!answer.approves());
        assert_eq!(
            answer.to_json(),
            json!({ "approved": false, "reason": "이미 보냈다" })
        );
        assert_eq!(
            Answer::reject("call-1").to_json(),
            json!({ "approved": false, "reason": "" })
        );
        // `.reason(..)` does nothing on another answer.
        assert_eq!(
            Answer::approve("call-1").reason("x"),
            Answer::approve("call-1")
        );
    }

    #[test]
    fn a_reply_is_its_own_value() {
        let value = json!({ "date": "2026-11-20" });
        assert_eq!(Answer::reply("call-1", value.clone()).to_json(), value);
        assert_eq!(
            Answer::reply("call-1", json!("내일")).to_json(),
            json!("내일")
        );
    }

    #[test]
    fn from_json_reads_back_what_to_json_wrote_approval() {
        for answer in [
            Answer::approve("q"),
            Answer::approve("q").remember(Remember::Thread),
            Answer::approve("q").remember(Remember::Always),
            Answer::reject("q").reason("아니"),
            Answer::reject("q"),
        ] {
            let back = Answer::from_json("q".into(), QuestionKind::Approval, answer.to_json());
            assert_eq!(back, answer);
        }
    }

    #[test]
    fn from_json_reads_back_what_to_json_wrote_retry() {
        for answer in [
            Answer::approve("q"),
            Answer::reject("q").reason("이미 갔다"),
        ] {
            let back = Answer::from_json("q".into(), QuestionKind::Retry, answer.to_json());
            assert_eq!(back, answer);
        }
    }

    #[test]
    fn from_json_reads_back_what_to_json_wrote_input() {
        for answer in [
            Answer::reply("q", json!({ "date": "2026-11-20" })),
            Answer::reply("q", json!("내일")),
            Answer::reply("q", json!({ "approved": true })),
            Answer::reject("q").reason("모른다"),
        ] {
            let back = Answer::from_json("q".into(), QuestionKind::Input, answer.to_json());
            assert_eq!(back, answer);
        }
    }

    #[test]
    fn a_stored_answer_reads_back_as_it_was_given() {
        for answer in [
            Answer::approve("q"),
            Answer::approve("q").remember(Remember::Thread),
            Answer::approve("q").remember(Remember::Always),
            Answer::reject("q").reason("아니"),
            Answer::reject("q"),
            Answer::reply("q", json!({ "date": "2026-11-20" })),
            Answer::reply(
                "q",
                json!({ "approved": false, "reason": "a reply, not a refusal" }),
            ),
            Answer::reply("q", json!("내일")),
            Answer::reply("q", Value::Null),
        ] {
            let back = Answer::from_stored("q".into(), answer.to_stored()).unwrap();
            assert_eq!(back, answer);
        }
        assert_eq!(
            Answer::reply("q", json!({ "approved": false })).to_stored(),
            json!({ "kind": { "reply": { "approved": false } } })
        );
        assert_eq!(
            Answer::approve("q").remember(Remember::Thread).to_stored(),
            json!({ "kind": "approve", "remember": "thread" })
        );
        assert!(Answer::from_stored("q".into(), json!({ "approved": true })).is_err());
    }

    #[test]
    fn anything_but_approved_true_is_a_rejection_of_an_approval() {
        for value in [
            json!({ "approved": "yes" }),
            json!({ "approved": 1 }),
            json!({}),
            json!(true),
            json!("approve"),
            Value::Null,
        ] {
            let answer = Answer::from_json("q".into(), QuestionKind::Approval, value.clone());
            assert_eq!(answer, Answer::reject("q"), "{value}");
        }
        let unknown_scope = Answer::from_json(
            "q".into(),
            QuestionKind::Approval,
            json!({ "approved": true, "remember": "forever" }),
        );
        assert_eq!(unknown_scope, Answer::approve("q"));
    }

    #[test]
    fn a_client_tool_result_takes_text_or_json() {
        assert_eq!(
            ClientToolResult::new("call-1", "화면을 열었다").content,
            "화면을 열었다"
        );
        assert_eq!(
            ClientToolResult::new("call-1", json!({ "opened": true })).content,
            r#"{"opened":true}"#
        );
        let call_id = ToolCallId::from("call-1");
        assert_eq!(ClientToolResult::new(&call_id, "x").tool_call_id, call_id);
    }

    #[test]
    fn a_question_body_round_trips_through_json_in_its_stored_shape() {
        let body = QuestionBody {
            message: "보낼까요?".into(),
            tool: Some("send_mail".into()),
            arguments: Some(r#"{"to":"a"}"#.into()),
            requested_by: Some(Author::user("1").name("민수")),
            remember: Some(RememberOffer {
                key: "mail.send".into(),
                upto: Remember::Thread,
                any_requester: true,
                expires_in: Some(Duration::from_hours(1)),
            }),
            ..QuestionBody::default()
        };
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(
            json,
            json!({
                "message": "보낼까요?",
                "tool": "send_mail",
                "arguments": r#"{"to":"a"}"#,
                "requested_by": { "id": "user:1", "name": "민수" },
                "remember": { "key": "mail.send", "any_requester": true, "expires_in": 3_600_000 },
            })
        );
        let back: QuestionBody = serde_json::from_value(json).unwrap();
        assert_eq!(back, body);
        assert_eq!(back.requested_by.unwrap().display_name(), Some("민수"));
    }

    #[test]
    fn a_client_tool_result_keeps_the_screen_s_message_id() {
        assert_eq!(ClientToolResult::new("call-1", "x").message_id, None);
        let result = ClientToolResult::new("call-1", "x").message_id("m-7");
        assert_eq!(result.message_id, Some(MessageId::from("m-7")));
    }

    #[test]
    fn question_builder_collects_choices_and_expiry() {
        let question = Question::new("어느 날로 할까요?")
            .choices(["내일", "모레"])
            .response_schema(json!({ "type": "string" }))
            .expires_in(Duration::from_secs(600));
        assert_eq!(question.message, "어느 날로 할까요?");
        assert_eq!(question.choices, ["내일", "모레"]);
        assert_eq!(question.response_schema, Some(json!({ "type": "string" })));
        assert_eq!(question.expires_in, Some(Duration::from_secs(600)));
        let plain = Question::new("왜?");
        assert!(plain.choices.is_empty() && plain.response_schema.is_none());
        assert_eq!(plain.expires_in, None);
    }
}
