//! Decodes AG-UI requests and classifies user messages, answers, and client tool results.
//!
//! The AG-UI library decodes the request. StoneTread checks the stored question and tool-call
//! state before handing input to the engine.

use std::collections::{HashMap, HashSet};

use ag_ui::{ResumeStatus, RunAgentInput};
use axum::extract::{FromRequest, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde_json::Value;
use stonetread_core::{
    AgentKey, Answer, ClientToolResult, Error, ErrorCode, ExecutionScope, JsonObject, Message,
    MessageId, QuestionId, QuestionKind, QuestionQuery, ResponseSubmission, Result, Store,
    ToolCallId, ToolCallQuery, ToolCallStatus, ToolSpec,
};

use crate::INPUT_LIMIT;
use crate::media::{FileResolver, user_message};
use crate::wire::STONETREAD;

/// A run request body as an AG-UI request: `RunAgentInput::decode`, each
/// warning logged at `debug` with the thread id when there is one. An empty or malformed body:
/// `INVALID_ARGUMENT` with the library's message. A top-level `"state": null` is removed
/// before decoding, treating it as an absent state.
pub fn decode(body: &[u8]) -> Result<RunAgentInput> {
    let cleaned = without_null_state(body);
    let body = cleaned.as_deref().unwrap_or(body);
    match RunAgentInput::decode(body) {
        Ok((input, warnings)) => {
            for warning in warnings {
                tracing::debug!(thread = %input.thread_id.as_str(), %warning, "the AG-UI request was read with a warning");
            }
            Ok(input)
        }
        Err(error) => Err(Error::invalid_argument(error.to_string())),
    }
}

/// The body without its top-level `"state": null`, when it has one; `None` otherwise (the body
/// is decoded as it is, and a malformed one fails there with the library's message).
fn without_null_state(body: &[u8]) -> Option<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object_mut()?;
    if !object.get("state").is_some_and(serde_json::Value::is_null) {
        return None;
    }
    object.remove("state");
    let thread = object
        .get("threadId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    tracing::debug!(%thread, "the AG-UI request's `state: null` is read as no state");
    serde_json::to_vec(&value).ok()
}

/// The same as an axum extractor for an application's handler: reads the body whatever its
/// `Content-Type` (the library's `AgUiInput` refuses one without it), answers 400 with the
/// message when [`decode`] fails. It has its own body limit, not axum's 2 MB `DefaultBodyLimit`:
/// the standard client sends the whole message list on every run request, server tool results
/// included, so a long thread's request is large. The limit is the [`InputLimit`] in the
/// request's extensions, else 16 MiB; a larger body is 413.
#[derive(Debug, Clone)]
pub struct Input(pub RunAgentInput);

/// The body limit of [`Input`] for the routes it is set on:
/// `router.layer(Extension(agui::InputLimit::mib(64)))`. Default 16 MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputLimit(pub usize);

impl InputLimit {
    /// A limit of `n` MiB.
    #[must_use]
    pub const fn mib(n: usize) -> Self {
        Self(n * 1024 * 1024)
    }
}

impl Default for InputLimit {
    fn default() -> Self {
        Self(INPUT_LIMIT)
    }
}

impl<S: Send + Sync> FromRequest<S> for Input {
    type Rejection = Response;

    async fn from_request(request: Request, _state: &S) -> std::result::Result<Self, Response> {
        let limit = request
            .extensions()
            .get::<InputLimit>()
            .copied()
            .unwrap_or_default()
            .0;
        let too_large = || {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("the request body is larger than {limit} bytes"),
            )
                .into_response()
        };
        let declared = request
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse::<usize>().ok());
        if declared.is_some_and(|length| length > limit) {
            return Err(too_large());
        }
        let mut chunks = request.into_body().into_data_stream();
        let mut body = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("the request body could not be read: {error}"),
                )
                    .into_response()
            })?;
            if body.len() + chunk.len() > limit {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        decode(&body)
            .map(Input)
            .map_err(|error| (StatusCode::BAD_REQUEST, error.message().to_owned()).into_response())
    }
}

/// What one AG-UI request carries, read for `receive` (api.md "AG-UI 요청 받기"). The facade
/// turns it into the engine's `Incoming` field by field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReadRequest {
    /// From `resume`.
    pub answers: Vec<Answer>,
    /// From tool messages that answer a client tool call of the thread.
    pub tool_results: Vec<ClientToolResult>,
    /// Every person's message of the request, role `user`; a message with `question_id`
    /// answers that question. The store stores only those not in the thread already (core K4).
    pub messages: Vec<Message>,
    /// `request.tools` (api.md: `received.client_tools` holds what the screen offered). AG-UI
    /// always sends `tools`, so this is the screen's whole offer: a run started for the request
    /// takes it with `RunRequest::client_tools(..)` even when it is empty, and then offers no
    /// client tool.
    pub client_tools: Vec<ToolSpec>,
}

/// Reads one request. Reads the store (the questions `resume` names, the tool calls tool
/// messages name) and writes nothing. The request's own `threadId` and `runId` are not looked
/// at: the thread is the caller's.
pub async fn read_request(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &RunAgentInput,
) -> Result<ReadRequest> {
    let (input, _, _) = read_with_tools(store, thread_id, request, None).await?;
    Ok(input)
}

/// Reads the same input as [`read_request`] and the evidence for a tracked request's retry.
/// A result can be pending on the first POST and already stored on its replay. Keep every
/// echoed tool's original message ID and content for comparison, including non-text parts.
pub async fn read_submission(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &RunAgentInput,
) -> Result<(ReadRequest, ResponseSubmission)> {
    let (input, submission, _) = read_tracked(store, thread_id, request, None).await?;
    Ok((input, submission))
}

/// Also report whether the incoming request answers a private question.
/// An approver who receives an empty target list may only receive an ACK.
#[doc(hidden)]
pub async fn read_tracked<'a>(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &'a RunAgentInput,
    files: Option<&FileResolver<'a>>,
) -> Result<(ReadRequest, ResponseSubmission, bool)> {
    let (input, tools, parent) = read_with_tools(store, thread_id, request, files).await?;
    let submission = evidence(&input, request, tools)?;
    Ok((input, submission, parent.is_some()))
}

/// Read a normally untracked submission. A subagent answer is always tracked,
/// including on receive and dispatch, so the private write and the public
/// receipt are committed together. The parent agent comes from storage.
#[doc(hidden)]
pub async fn read_for_admission<'a>(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &'a RunAgentInput,
    files: Option<&FileResolver<'a>>,
) -> Result<(ReadRequest, Option<(AgentKey, ResponseSubmission)>)> {
    let (input, tools, parent) = read_with_tools(store, thread_id, request, files).await?;
    let receipt = match parent {
        Some(agent) => Some((agent, evidence(&input, request, tools)?)),
        None => None,
    };
    Ok((input, receipt))
}

fn evidence(
    input: &ReadRequest,
    request: &RunAgentInput,
    tools: Vec<&ag_ui::ToolMessage>,
) -> Result<ResponseSubmission> {
    // Only a tool at the very end of the wire history can identify a tool-result retry.
    let last_tool = match request.messages.last() {
        Some(ag_ui::Message::Tool(tool)) => Some(ToolCallId::parse(tool.tool_call_id.as_str())?),
        _ => None,
    };
    let mut submission = ResponseSubmission {
        answers: input.answers.clone(),
        tools: tools
            .into_iter()
            .map(|tool| {
                (
                    ToolCallId::from(tool.tool_call_id.as_str()),
                    serde_json::json!([tool.id.as_str(), tool.content]),
                )
            })
            .collect(),
        last_tool,
        ..ResponseSubmission::default()
    };
    for message in &input.messages {
        submission.user_ids.push(message.id.clone());
        if let Some(question) = &message.question_id {
            submission.question_replies.push((
                message.id.clone(),
                question.clone(),
                message.content.clone(),
            ));
        }
    }
    Ok(submission)
}

async fn read_with_tools<'a>(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &'a RunAgentInput,
    files: Option<&FileResolver<'a>>,
) -> Result<(ReadRequest, Vec<&'a ag_ui::ToolMessage>, Option<AgentKey>)> {
    thread_id.validate_conversation()?;
    let (answers, parent) = answers(store, thread_id, request).await?;
    let tools: Vec<_> = request
        .messages
        .iter()
        .filter_map(|message| match message {
            ag_ui::Message::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect();
    let input = ReadRequest {
        answers,
        tool_results: tool_results(store, thread_id, &tools).await?,
        messages: people(request, files).await?,
        client_tools: request
            .tools
            .iter()
            .map(|tool| {
                ToolSpec::builder(tool.name.clone())
                    .description(tool.description.clone())
                    .parameters(tool.parameters.clone())
                    .build()
            })
            .collect(),
    };
    Ok((input, tools, parent))
}

/// Every `user` message, in order (api.md: "요청의 user 메시지를 모두 넘기고, 무엇이 새것인지는
/// 저장소가 id로 가른다").
async fn people<'a>(
    request: &'a RunAgentInput,
    files: Option<&FileResolver<'a>>,
) -> Result<Vec<Message>> {
    let mut people = Vec::new();
    for message in &request.messages {
        let ag_ui::Message::User(user) = message else {
            continue;
        };
        let mut person = user_message(&user.content, files).await?;
        let text_only = person.attachments().next().is_none();
        if text_only && person.content.is_empty() {
            continue;
        }
        let mut metadata: JsonObject = user.metadata.clone().unwrap_or_default();
        let marks = metadata.remove(STONETREAD);
        // A snapshot echoes an attachment's text projection only. Never admit
        // that projection as a new text-only copy of the original message.
        if text_only && marks.as_ref().is_some_and(|m| m["hasAttachments"] == true) {
            continue;
        }
        // Inbound StoneTread metadata may identify a question. The engine sets the author
        // using the authenticated sender supplied by the application.
        person.id = MessageId::parse(user.id.as_str())?;
        person.question_id = marks.and_then(|marks| {
            marks
                .get("questionId")
                .and_then(Value::as_str)
                .map(QuestionId::from)
        });
        person.metadata = metadata;
        people.push(person);
    }
    Ok(people)
}

/// The tool messages that answer a client tool call of the thread that waits for one; every
/// other tool message (a server tool's result echoed back, a client call already answered, an
/// unknown call) is left out without an error.
async fn tool_results(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    tools: &[&ag_ui::ToolMessage],
) -> Result<Vec<ClientToolResult>> {
    if tools.is_empty() {
        return Ok(Vec::new());
    }
    // One small read of the calls that wait for a client or a sub-agent, not one by every
    // tool message the client holds.
    let query = ToolCallQuery::new(thread_id).statuses([
        ToolCallStatus::AwaitingClient,
        ToolCallStatus::AwaitingSubagent,
    ]);
    let calls = store.tool_calls(&query).await?;
    let mut waiting: HashSet<ToolCallId> = HashSet::new();
    let mut delegated: HashSet<ToolCallId> = HashSet::new();
    for call in calls {
        if call.status == ToolCallStatus::AwaitingSubagent {
            delegated.insert(call.tool_call_id);
        } else {
            waiting.insert(call.tool_call_id);
        }
    }
    let mut results = Vec::new();
    for tool in tools {
        // Only the engine gives a sub-agent's result (subagents.md "세워 두기"): a client
        // never saw one for a call that still waits, so it cannot echo it.
        if delegated.contains(tool.tool_call_id.as_str()) {
            return Err(stonetread_core::Error::new(
                stonetread_core::ErrorCode::ToolCallNotFound,
                format!(
                    "tool call `{}` waits for a sub-agent: only the engine gives its result",
                    tool.tool_call_id.as_str()
                ),
            ));
        }
        if !waiting.contains(tool.tool_call_id.as_str()) {
            continue;
        }
        // The screen holds the tool message under its own id; the store keeps it there (core
        // A6).
        let id = MessageId::parse(tool.id.as_str())?;
        results.push(
            ClientToolResult::new(tool.tool_call_id.as_str(), tool.content.to_text())
                .message_id(id),
        );
    }
    Ok(results)
}

/// Reads `resume` answers in order. The engine validates question state, who may answer,
/// and whether remembering the approval was offered.
async fn answers(
    store: &dyn Store,
    thread_id: &ExecutionScope,
    request: &RunAgentInput,
) -> Result<(Vec<Answer>, Option<AgentKey>)> {
    let Some(resume) = request.resume.as_ref().filter(|resume| !resume.is_empty()) else {
        return Ok((Vec::new(), None));
    };
    let ids: Vec<_> = resume
        .iter()
        .filter(|entry| entry.status == ResumeStatus::Resolved)
        .map(|entry| QuestionId::from(entry.interrupt_id.as_str()))
        .collect();
    if ids.is_empty() {
        return Ok((Vec::new(), None));
    }
    let query = QuestionQuery::new(thread_id).ids(ids.clone());
    let mut kinds: HashMap<QuestionId, QuestionKind> = store
        .questions(&query)
        .await?
        .into_iter()
        .map(|question| (question.question_id, question.kind))
        .collect();
    let mut parent = None;
    if store.supports_delegated_approvals() {
        let thread = thread_id.validate_conversation()?;
        for question in store.delegated_questions(thread, &ids).await? {
            let origin = &question.body.origin;
            if origin.task.is_some() {
                return Err(Error::invalid_argument(
                    "answer task questions with Runtime::answer",
                ));
            }
            if origin.subagent.is_none()
                || origin.thread.as_ref() != Some(thread)
                || kinds.insert(question.question_id, question.kind).is_some()
            {
                return Err(Error::invalid_argument("ambiguous delegated question"));
            }
            parent =
                Some(
                    origin.path.first().cloned().ok_or_else(|| {
                        Error::store("missing parent agent for delegated question")
                    })?,
                );
        }
    }
    let mut answers = Vec::new();
    for entry in resume {
        let id = QuestionId::from(entry.interrupt_id.as_str());
        let answer = match (entry.status, kinds.get(&id)) {
            // Skipped: it answers nothing and the question stays open. The standard client sends
            // one entry per open interrupt, so another agent's approval comes back `cancelled`
            // when a person answers one of two. A refusal is `{"approved": false}`.
            (ResumeStatus::Cancelled, _) => continue,
            // The engine treats an unknown question ID like a question that already closed.
            (ResumeStatus::Resolved, None) => Answer::reject(id),
            (ResumeStatus::Resolved, Some(&kind)) => {
                let payload = entry.payload.clone().unwrap_or(Value::Null);
                if matches!(kind, QuestionKind::Approval | QuestionKind::Retry) {
                    check_remember(&id, &payload)?;
                }
                Answer::from_json(id, kind, payload)
            }
        };
        answers.push(answer);
    }
    Ok((answers, parent))
}

/// A `remember` that is present must be `"thread"` or `"always"`: anything else would silently
/// approve once, changing what the person answered (output.md "들어오는 것").
fn check_remember(question: &QuestionId, payload: &Value) -> Result<()> {
    match payload.get("remember") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(scope)) if scope == "thread" || scope == "always" => Ok(()),
        Some(other) => Err(Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "the answer to question `{question}` asks to remember {other}: `remember` is \"thread\" or \"always\""
            ),
        )),
    }
}
