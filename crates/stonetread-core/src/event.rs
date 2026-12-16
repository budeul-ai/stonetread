//! What a run produces, before it is put on the wire, and the events as they are stored
//! (overview.md "crate"; output.md; decisions.md 4).
//!
//! The engine does not know AG-UI. It produces [`RunEvent`]s; an [`EventTranslator`] (the
//! output part) turns each into wire events, which the store keeps in order. Something that
//! happens outside a run is [`ThreadNews`], translated inside the store's transaction by an
//! [`EventPlan`].

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::UtcDateTime;

use crate::JsonObject;
use crate::error::ErrorCode;
use crate::id::{AgentKey, Author, ExecutionScope, MessageId, RunId, ToolCallId};
use crate::message::StoredMessage;
use crate::question::{Interrupt, PendingQuestion, QuestionStatus};
use crate::run::RunStatus;
use crate::tool::AllowedBy;

/// One thing that happened in a run, as the engine says it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    /// A run began. `continues` is the run whose stopped step it carries on.
    RunStarted {
        /// The run whose stopped step this one carries on.
        continues: Option<RunId>,
    },
    /// A run ended without failing.
    RunFinished {
        /// How, as the wire says it.
        outcome: WireOutcome,
    },
    /// A run could not finish.
    RunFailed {
        /// The error's code.
        code: ErrorCode,
        /// The error's message.
        message: String,
    },
    /// A named phase of the run began. Shown beside "working".
    StepStarted {
        /// The phase.
        name: String,
    },
    /// A named phase of the run ended.
    StepFinished {
        /// The phase.
        name: String,
    },
    /// An answer opens.
    TextStarted {
        /// The assistant message.
        message: MessageId,
    },
    /// A piece of an answer.
    TextDelta {
        /// The assistant message.
        message: MessageId,
        /// The piece.
        delta: String,
    },
    /// An answer closes.
    TextFinished {
        /// The assistant message.
        message: MessageId,
        /// The message was closed before its text was whole: a stop, a takeover, or a model
        /// failure (a model error, or a stream that ended without its finish).
        incomplete: bool,
    },
    /// The model's thinking opens.
    ReasoningStarted {
        /// The reasoning message.
        message: MessageId,
    },
    /// A piece of the model's thinking.
    ReasoningDelta {
        /// The reasoning message.
        message: MessageId,
        /// The piece.
        delta: String,
    },
    /// The model's thinking closes.
    ReasoningFinished {
        /// The reasoning message.
        message: MessageId,
        /// The message was closed before its text was whole: a stop, a takeover, or a model
        /// failure (a model error, or a stream that ended without its finish).
        incomplete: bool,
    },
    /// A tool call opens.
    ToolCallStarted {
        /// The call.
        call: ToolCallId,
        /// The tool's name.
        name: String,
        /// The assistant message the call belongs to.
        parent: Option<MessageId>,
    },
    /// A piece of a tool call's arguments.
    ToolCallArgs {
        /// The call.
        call: ToolCallId,
        /// The piece.
        delta: String,
    },
    /// A tool call closes.
    ToolCallFinished {
        /// The call.
        call: ToolCallId,
    },
    /// What a tool call came back with. It can come after other calls have started.
    ToolResult {
        /// The tool message.
        message: MessageId,
        /// The call.
        call: ToolCallId,
        /// The result.
        content: String,
        /// How the call came to run, on the result of a call that ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_by: Option<AllowedBy>,
        /// Who approved it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Author>,
    },
    /// The thread's shared state changed. It carries the whole new value and the whole value
    /// before it, so a translator that keeps nothing can send the difference (`STATE_DELTA`)
    /// or the whole (`STATE_SNAPSHOT`).
    State {
        /// The state now.
        state: Value,
        /// The state before this change. `None`: there was none.
        previous: Option<Value>,
    },
    /// An activity message appears or is replaced.
    Activity {
        /// The activity message.
        message: MessageId,
        /// Its type.
        kind: String,
        /// What it shows.
        content: JsonObject,
    },
    /// An activity message changes by a JSON Patch (RFC 6902) on its content.
    ActivityPatch {
        /// The activity message.
        message: MessageId,
        /// Its type.
        kind: String,
        /// The patch.
        patch: Vec<Value>,
    },
    /// A question that does not wait appears or changes (output.md "질문 카드").
    QuestionCard {
        /// The question. Boxed, so that every other event stays small.
        question: Box<PendingQuestion>,
        /// Its status now.
        status: QuestionStatus,
    },
    /// Anything else an application wants its clients to hear.
    Custom {
        /// Its name.
        name: String,
        /// Its value.
        value: Value,
    },
    /// A sub-agent's run does the task of a `delegate_task` call: said when the call is parked, and
    /// again by the run that carries the parent on and reads the result (subagents.md
    /// "AG-UI").
    SubagentStarted {
        /// The child run.
        run: RunId,
        /// The sub-agent's key.
        agent: AgentKey,
        /// The name shown for it.
        name: String,
        /// The description the parent agent registered.
        description: String,
        /// The `delegate_task` call.
        tool_call: ToolCallId,
        /// The assistant message that made the call.
        message: MessageId,
    },
    /// The parent stops following a sub-agent's run in this run: suspended while it still
    /// works, or with its end.
    SubagentFinished {
        /// The child run.
        run: RunId,
        /// The sub-agent's key.
        agent: AgentKey,
        /// How it ended, as the parent sees it.
        end: SubagentEnd,
    },
}

/// How a sub-agent's run ended for the run that follows it (subagents.md "AG-UI").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubagentEnd {
    /// It still works; the run that carries the parent on announces it again.
    Suspended,
    /// It succeeded.
    Succeeded,
    /// It failed, or could not be started.
    Failed {
        /// The child's error code, when it failed with one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<ErrorCode>,
        /// What the parent's model reads.
        message: String,
    },
    /// It was stopped before it finished: the child, its parent, the thread or the plan was
    /// stopped. On the wire, `SUBAGENT_ERROR` with code `CANCELLED` (output.md).
    Cancelled {
        /// What the parent's model reads.
        message: String,
    },
    /// It did not finish in time: its question expired. On the wire, `SUBAGENT_ERROR` with
    /// code `EXPIRED` (output.md).
    Expired {
        /// What the parent's model reads.
        message: String,
    },
}

/// How a run that did not fail ended, as the wire says it (output.md: three outcomes only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireOutcome {
    /// Done. A run that called a client tool ends this way too.
    Success,
    /// It ended on blocking questions.
    Interrupt {
        /// The open blocking approvals, inputs and retries of the thread.
        interrupts: Vec<Interrupt>,
    },
    /// It was stopped.
    Cancelled,
}

/// An event already translated for the wire, not yet stored.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EventDraft {
    /// The wire event's type, such as `TEXT_MESSAGE_CONTENT` (SQL `event_type`).
    pub event_type: String,
    /// The event as it is sent.
    pub payload: Value,
}

impl EventDraft {
    /// A wire event by its type (such as `TEXT_MESSAGE_CONTENT`) and the payload as it is sent.
    pub fn new(event_type: impl Into<String>, payload: Value) -> Self {
        Self {
            event_type: event_type.into(),
            payload,
        }
    }
}

/// A stored event (`st_events`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// The event sequence number in the thread.
    pub seq: u64,
    /// The run it belongs to. `None`: an event of a wrapping run.
    pub run_id: Option<RunId>,
    /// The wire event's type.
    pub event_type: String,
    /// The event as it is sent.
    pub payload: Value,
    /// When it was stored, by the store's clock.
    pub created_at: UtcDateTime,
}

/// Something that happened outside the caller's own run and that the thread's subscribers
/// must see (output.md "run이 아닌 소식").
// Made a few at a time, inside a store's transaction: their size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadNews {
    /// A task changed in a team enabled by the application. Only its identity and
    /// status are included here. Opted-in final replies use ordinary message news.
    TaskChanged {
        /// The task that changed.
        id: String,
        /// The root task of the team.
        root_id: String,
        /// The task's current status.
        status: String,
        /// The agent assigned to the task.
        agent: String,
    },
    /// Visible messages were stored, including explicitly published task results.
    Messages {
        /// The messages.
        messages: Vec<StoredMessage>,
    },
    /// A question was answered.
    Answered {
        /// The question as it was when it was answered.
        question: PendingQuestion,
        /// The person's message that carries the answer to a question that did not wait.
        answer_message: Option<StoredMessage>,
    },
    /// A client tool's result was stored.
    ClientToolResult {
        /// The call.
        call: ToolCallId,
        /// The tool message.
        message: StoredMessage,
    },
    /// A question was closed without an answer.
    Closed {
        /// The question.
        question: PendingQuestion,
        /// Expired or cancelled.
        status: QuestionStatus,
    },
}

/// What the store read under the thread row's lock, handed to an [`EventPlan`].
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadMoment {
    /// The thread.
    pub scope: ExecutionScope,
    /// The run in progress (`st_threads.running_run_id`).
    pub running_run: Option<RunId>,
    /// Blocking approval, input and retry questions still pending in the thread after this
    /// transaction's own changes: what a `RUN_FINISHED` written now has to carry again.
    pub open_interrupts: Vec<Interrupt>,
    /// What this transaction did, for a writer of news. In `finish_run`'s plan: the run's
    /// parked calls a stop closed while it ran (core F6).
    pub news: Vec<ThreadNews>,
    /// The status `finish_run` writes, for the terminal event; differs from the finish's own
    /// only in F1's rewrite of a stopped `Interrupted` finish. `Some` only in `finish_run`'s
    /// plan; `None` in every other plan.
    pub finished_status: Option<RunStatus>,
}

/// Called by the store to get the events to append. It runs inside the store's transaction
/// while the thread's row is locked, so it must be quick and must not call the store or wait
/// on anything: a slow plan holds every writer of that thread. It may be called once per try
/// of the transaction (a store retries after a deadlock or a lock wait) and its result is used
/// at most once, so it must be a pure function of the moment it is given.
/// A store can call this more than once on transaction retry. Construct frames solely from
/// the supplied moment. Do not perform I/O or reenter the store while its scope lock is held.
/// Called while the scope transaction is held. Compute drafts from the supplied
/// moment only. Re-entering the store or performing external effects can deadlock
/// or repeat an effect when the transaction retries.
pub type EventPlan<'a> = &'a (dyn Fn(&ThreadMoment) -> Vec<EventDraft> + Send + Sync);

/// The run an internal event belongs to, as a translator is told it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunScope<'a> {
    /// The thread.
    pub scope: &'a ExecutionScope,
    /// The run.
    pub run_id: &'a RunId,
    /// The run's agent as its messages are signed: its key and display name.
    pub author: &'a Author,
}

/// What a run's stored deltas apply to, for [`EventTranslator::read_back`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadBackBase {
    /// The thread's shared state as the last finished run left it.
    pub state: Option<Value>,
    /// The stored content of the thread's activity messages.
    pub activities: Vec<(MessageId, JsonObject)>,
}

/// Turns internal events into wire events. Implemented by the output part; the engine calls
/// it and stores what comes back.
pub trait EventTranslator: Send + Sync + 'static {
    /// One internal event of a run, as zero or more wire events. The run's author goes on the
    /// events that open a message (`metadata.stonetread.author`).
    fn run_event(&self, run: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft>;

    /// News written outside the caller's own run: `CUSTOM` events inside `at.running_run`, or
    /// a wrapping run (`RUN_STARTED` .. `RUN_FINISHED` carrying `at.open_interrupts`) when
    /// there is none.
    fn news(&self, at: &ThreadMoment) -> Vec<EventDraft>;

    /// The internal events a run's own stored events stand for, in order: what a process that
    /// takes the run over reads back to rebuild its output (runtime.md "담당과 인계"; output.md
    /// "pod가 run을 인계받았을 때"). Deltas of the shared state and of activities are folded into
    /// whole values (`State`, `Activity`), applied to `base`: the thread's state and its
    /// activities as they were stored before the run. Text, reasoning and tool call events come
    /// back one by one, so the caller can tell which messages and calls were left open and how
    /// much text went out. Events it does not know are left out.
    fn read_back(&self, events: &[StoredEvent], base: &ReadBackBase) -> Vec<RunEvent>;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_closing_event_says_whether_its_message_was_cut_short() {
        let json = serde_json::to_value(RunEvent::TextFinished {
            message: "m-1".into(),
            incomplete: true,
        })
        .unwrap();
        assert_eq!(
            json,
            json!({ "type": "text_finished", "message": "m-1", "incomplete": true })
        );
    }

    #[test]
    fn a_read_back_base_starts_empty() {
        assert_eq!(
            ReadBackBase::default(),
            ReadBackBase {
                state: None,
                activities: Vec::new(),
            }
        );
    }

    #[test]
    fn a_run_event_round_trips_through_json() {
        for event in [
            RunEvent::RunStarted {
                continues: Some("r-0".into()),
            },
            RunEvent::RunFinished {
                outcome: WireOutcome::Cancelled,
            },
            RunEvent::RunFinished {
                outcome: WireOutcome::Interrupt {
                    interrupts: Vec::new(),
                },
            },
            RunEvent::RunFailed {
                code: ErrorCode::TooManySteps,
                message: "the run took 20 steps".into(),
            },
            RunEvent::ToolCallStarted {
                call: "call-1".into(),
                name: "search".into(),
                parent: Some("m-1".into()),
            },
            RunEvent::State {
                state: json!({ "step": 2 }),
                previous: Some(json!({ "step": 1 })),
            },
            RunEvent::TextFinished {
                message: "m-1".into(),
                incomplete: true,
            },
            RunEvent::ReasoningFinished {
                message: "m-0".into(),
                incomplete: false,
            },
            RunEvent::Custom {
                name: "progress".into(),
                value: json!(0.5),
            },
            RunEvent::SubagentStarted {
                run: "sub-1".into(),
                agent: "researcher".into(),
                name: "researcher".into(),
                description: "Finds sources.".into(),
                tool_call: "call-9".into(),
                message: "m-9".into(),
            },
            RunEvent::SubagentFinished {
                run: "sub-1".into(),
                agent: "researcher".into(),
                end: SubagentEnd::Suspended,
            },
            RunEvent::SubagentFinished {
                run: "sub-1".into(),
                agent: "researcher".into(),
                end: SubagentEnd::Failed {
                    code: Some(ErrorCode::TooManySteps),
                    message: "The sub-agent failed.".into(),
                },
            },
            RunEvent::ToolResult {
                message: "m-2".into(),
                call: "call-1".into(),
                content: "sent".into(),
                allowed_by: Some(AllowedBy::Approval),
                approved_by: Some(Author::user("1")),
            },
            RunEvent::ToolResult {
                message: "m-3".into(),
                call: "call-2".into(),
                content: "Not run.".into(),
                allowed_by: None,
                approved_by: None,
            },
        ] {
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(serde_json::from_value::<RunEvent>(json).unwrap(), event);
        }
        let plain = serde_json::to_value(RunEvent::ToolResult {
            message: "m-3".into(),
            call: "call-2".into(),
            content: "Not run.".into(),
            allowed_by: None,
            approved_by: None,
        })
        .unwrap();
        assert!(plain.get("allowed_by").is_none() && plain.get("approved_by").is_none());
        let json = serde_json::to_value(RunEvent::RunFailed {
            code: ErrorCode::TooManySteps,
            message: String::new(),
        })
        .unwrap();
        assert_eq!(json["type"], "run_failed");
        assert_eq!(json["code"], "TOO_MANY_STEPS");
    }

    #[test]
    fn an_event_draft_built_with_new_equals_the_literal() {
        assert_eq!(
            EventDraft::new("CUSTOM", json!({ "name": "x" })),
            EventDraft {
                event_type: "CUSTOM".into(),
                payload: json!({ "name": "x" }),
            }
        );
    }
}
