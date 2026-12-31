//! The conversation snapshot (api.md `snapshot(&thread)`: "사람이 보는 대화다. 아직 답이 없는
//! 질문(`pending_questions`)도 들어 있다").

use std::collections::HashMap;

use serde::Serialize;
use serde::ser::SerializeMap;
use stonetread_core::{
    Author, Error, ErrorCode, ExecutionScope, PendingQuestion, QuestionId, QuestionKind,
    QuestionRecord, QuestionStatus, Result, Store, StoredConversation, StoredMessage,
};

use crate::wire;

/// The current status of a tool call on a visible assistant message. The
/// original run owns the call even if a later run executes it after approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RunToolCall {
    pub tool_call_id: stonetread_core::ToolCallId,
    pub name: String,
    pub status: stonetread_core::ToolCallStatus,
}

/// A public, nonblocking view of one conversation run. It identifies a
/// continuation separately, so reconnecting clients never answer a different run.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RunSnapshot {
    pub thread_id: stonetread_core::ThreadId,
    pub run_id: stonetread_core::RunId,
    pub agent: stonetread_core::AgentKey,
    pub status: stonetread_core::RunStatus,
    pub definition_revision: Option<String>,
    pub continues: Option<stonetread_core::RunId>,
    pub continued_by: Option<stonetread_core::RunId>,
    pub merged_into: Option<stonetread_core::RunId>,
    pub error_code: Option<String>,
    pub text: String,
    /// Re-read this message's ordered parts with current viewer authorization.
    /// No file metadata is included in this projection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments_message_id: Option<stonetread_core::MessageId>,
    pub tool_calls: Vec<RunToolCall>,
    #[serde(serialize_with = "serialize_pending")]
    pub pending_questions: Vec<PendingQuestion>,
}

fn serialize_pending<S: serde::Serializer>(
    questions: &[PendingQuestion],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_seq(questions.iter().map(pending_view))
}

/// Read one run without waiting for a provider, a human or a child to finish.
/// Linked records may advance between reads. The store checks current ownership
/// and pending status again on answer. No model prompt or internal error is exposed.
pub async fn run_snapshot(
    store: &dyn Store,
    thread: &stonetread_core::ThreadId,
    run_id: &stonetread_core::RunId,
) -> Result<RunSnapshot> {
    use stonetread_core::{MessageQuery, QuestionQuery, Role, RunRef, RunStatus};
    thread.validate()?;
    run_id.validate()?;
    let run = RunRef::new(thread, run_id.clone());
    let record = store
        .run(&run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.scope, run_id))?;
    let mut view = RunSnapshot {
        thread_id: thread.clone(),
        run_id: run_id.clone(),
        agent: record.agent,
        status: record.status,
        definition_revision: record.agent_snapshot.and_then(|s| s.definition_revision),
        continues: record.continues,
        continued_by: None,
        merged_into: record.merged_into,
        error_code: record.error.map(|e| e.code().as_str().to_owned()),
        text: String::new(),
        attachments_message_id: None,
        tool_calls: Vec::new(),
        pending_questions: Vec::new(),
    };
    if record.status.is_finished() && record.status != RunStatus::Merged {
        let messages = store
            .messages(
                &MessageQuery::new(&run.scope)
                    .run(run_id.clone())
                    .roles([Role::Assistant])
                    .visible_only(),
            )
            .await?;
        let visible: std::collections::HashSet<_> = messages
            .iter()
            .filter(|m| !m.tool_calls.is_empty())
            .map(|m| m.seq)
            .collect();
        if !visible.is_empty() {
            view.tool_calls = store
                .tool_calls(&stonetread_core::ToolCallQuery::new(&run.scope).run(run_id.clone()))
                .await?
                .into_iter()
                .filter(|call| visible.contains(&call.message_seq))
                .map(|call| RunToolCall {
                    tool_call_id: call.tool_call_id,
                    name: call.name,
                    status: call.status,
                })
                .collect();
        }
        if let Some(last) = messages.into_iter().rev().find(|m| !m.incomplete) {
            if wire::has_attachments(&last.message) {
                view.attachments_message_id = Some(last.message.id);
            }
            view.text = last.message.content;
        }
        view.pending_questions = store
            .questions(
                &QuestionQuery::new(&run.scope)
                    .run(run_id.clone())
                    .status(QuestionStatus::Pending),
            )
            .await?
            .iter()
            .filter(|q| q.kind != QuestionKind::Subagent)
            .map(QuestionRecord::to_pending)
            .collect();
        view.continued_by = store
            .first_continuation(&run.scope, &view.agent, run_id)
            .await?;
    }
    let row = store
        .thread(&run.scope)
        .await?
        .ok_or_else(|| Error::thread_not_found(&run.scope))?;
    if row.deleted_at.is_some() {
        return Err(deleted(&run.scope));
    }
    Ok(view)
}

/// The conversation a person sees, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadSnapshot {
    /// The thread.
    pub thread_id: stonetread_core::ThreadId,
    /// Visible rows for the trusted host. Check file access before using raw
    /// parts. The serialized AG-UI snapshot exposes only an attachment marker.
    pub messages: Vec<StoredMessage>,
    /// Every pending question of the thread, blocking or not.
    pub pending_questions: Vec<PendingQuestion>,
    /// The thread's shared state as the last finished run left it.
    pub state: Option<serde_json::Value>,
}

/// `{"threadId", "messages": [AG-UI messages with their messageSeq], "pendingQuestions": [..],
/// "state"?}`: camelCase throughout, like the AG-UI messages inside it. Each pending question through a camelCase view; core's own serde form is unchanged.
impl Serialize for ThreadSnapshot {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let messages: Vec<ag_ui::Message> = self
            .messages
            .iter()
            .filter_map(|message| wire::message(message, Some(message.seq)))
            .collect();
        let pending: Vec<serde_json::Value> =
            self.pending_questions.iter().map(pending_view).collect();
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("threadId", &self.thread_id)?;
        map.serialize_entry("messages", &messages)?;
        map.serialize_entry("pendingQuestions", &pending)?;
        if let Some(state) = &self.state {
            map.serialize_entry("state", state)?;
        }
        map.end()
    }
}

/// A pending question with camelCase keys; optional keys left out when empty, never `null`.
/// `kind` keeps core's values (`"approval"`, `"client_tool"`, ..): values, not keys.
fn pending_view(question: &PendingQuestion) -> serde_json::Value {
    use serde_json::{Value, json};
    let mut view = serde_json::Map::new();
    view.insert("id".into(), json!(question.id.as_str()));
    view.insert(
        "kind".into(),
        serde_json::to_value(question.kind).unwrap_or(Value::Null),
    );
    view.insert("blocking".into(), json!(question.blocking));
    view.insert("gatesCall".into(), json!(question.gates_call));
    view.insert("agent".into(), json!(question.agent.as_str()));
    view.insert("runId".into(), json!(question.run_id.as_str()));
    if let Some(by) = &question.requested_by {
        view.insert("requestedBy".into(), wire::person(by));
    }
    view.insert("message".into(), json!(question.message));
    view.insert("choices".into(), json!(question.choices));
    if let Some(schema) = &question.response_schema {
        view.insert("responseSchema".into(), schema.clone());
    }
    if let Some(tool) = &question.tool {
        view.insert("tool".into(), json!(tool));
    }
    if let Some(arguments) = &question.arguments {
        view.insert("arguments".into(), json!(arguments));
    }
    if let Some(call) = &question.tool_call_id {
        view.insert("toolCallId".into(), json!(call.as_str()));
    }
    if let Some(toolset) = &question.toolset {
        view.insert("toolset".into(), json!(toolset));
    }
    if let Some(account) = &question.account {
        view.insert("account".into(), json!(account));
    }
    if let Some(target) = &question.target {
        view.insert("target".into(), json!(target));
    }
    if let Some(owner) = &question.account_owner {
        view.insert("accountOwner".into(), wire::person(owner));
    }
    if let Some(remember) = &question.remember {
        view.insert("remember".into(), wire::remember(remember));
    }
    if let Some(at) = question.expires_at {
        view.insert("expiresAt".into(), json!(wire::time(at)));
    }
    Value::Object(view)
}

/// The thread's conversation as stored: visible messages, cards made from their questions, the
/// pending questions, the state, all read at one moment (one `conversation` read).
/// Stored rows only: what a run in progress sent and has not stored is not in it (the `join`
/// catch-up completes that). A deleted thread is `THREAD_DELETED`; an unknown one is
/// empty.
pub async fn snapshot(store: &dyn Store, thread_id: &ExecutionScope) -> Result<ThreadSnapshot> {
    let named = thread_id.validate_conversation()?;
    let Some(read) = conversation(store.conversation(thread_id).await, thread_id)? else {
        return Ok(ThreadSnapshot {
            thread_id: named.clone(),
            messages: Vec::new(),
            pending_questions: Vec::new(),
            state: None,
        });
    };
    // A parked `delegate_task` call's question is the engine's to close: no client answers it.
    let pending_questions = read
        .questions
        .iter()
        .filter(|question| {
            question.status == QuestionStatus::Pending && question.kind != QuestionKind::Subagent
        })
        .map(QuestionRecord::to_pending)
        .collect();
    Ok(ThreadSnapshot {
        thread_id: named.clone(),
        messages: read.messages,
        pending_questions,
        state: read.thread.state,
    })
}

/// `THREAD_DELETED` for a thread a subscriber or a snapshot names (output.md "구독").
pub(crate) fn deleted(thread_id: &ExecutionScope) -> Error {
    Error::new(
        ErrorCode::ThreadDeleted,
        format!("thread `{thread_id}` is deleted"),
    )
}

/// The thread as a screen that joins reads it, at one moment (core RD8):
/// the thread row, the visible messages with every card's content made from its question
/// (whatever its status: a card shows answered and expired too; output.md "질문 카드"), and the
/// pending questions and those that do not wait. `None` for an unknown thread; a deleted one is
/// `THREAD_DELETED`.
pub(crate) fn conversation(
    result: Result<StoredConversation>,
    thread_id: &ExecutionScope,
) -> Result<Option<StoredConversation>> {
    let mut read = match result {
        Ok(read) => read,
        Err(error) if error.code() == ErrorCode::ThreadNotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if read.thread.deleted_at.is_some() {
        return Err(deleted(thread_id));
    }
    let questions: HashMap<&QuestionId, &QuestionRecord> = read
        .questions
        .iter()
        .map(|question| (&question.question_id, question))
        .collect();
    // Who answered a card: the answering message's author, with the name it carries, as the live
    // card change says it (`news`); the question row keeps the id only. Else the row's.
    let authors: HashMap<u64, Author> = read
        .messages
        .iter()
        .filter_map(|stored| Some((stored.seq, stored.message.author.clone()?)))
        .collect();
    for stored in &mut read.messages {
        // A message the store kept as an ordinary one goes out without `questionId`: only the question it answered points back at it.
        if let Some(named) = &stored.message.question_id {
            let answered = questions
                .get(named)
                .is_some_and(|question| question.answer_message_seq == Some(stored.seq));
            if !answered {
                stored.message.question_id = None;
            }
        }
        let Some(id) = wire::card_question(stored) else {
            continue;
        };
        let Some(question) = questions.get(&id) else {
            tracing::warn!(thread = %thread_id, message = %stored.message.id, question = %id, "a card's question is not stored; the card is sent as stored");
            continue;
        };
        if let Some(activity) = stored.message.activity.as_mut() {
            let answered_by = question
                .answer_message_seq
                .and_then(|seq| authors.get(&seq))
                .or(question.answered_by.as_ref());
            activity.content =
                wire::card_content(&question.to_pending(), question.status, answered_by);
        }
    }
    Ok(Some(read))
}
