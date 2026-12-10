//! Conversation inputs and their execution receipts.

use stonetread_core::{Answer, ClientToolResult, Message, QuestionId, ToolSpec};

use crate::handle::RunHandle;

/// One user message identified by its originating service and its stable delivery key.
/// Use the same source, key, and original text when retrying a delivery.
#[derive(Debug, Clone)]
pub struct ExternalMessage {
    /// The source namespace, assigned by the host (1–128 printable ASCII bytes, no spaces).
    pub source: String,
    /// The event's stable key within the source and conversation (same bounds as `source`).
    pub request_key: String,
    /// The original text.
    pub text: String,
}

impl ExternalMessage {
    /// Builds a user message. StoneTread chooses the message and run IDs when admitting it.
    #[must_use]
    pub fn new(
        source: impl Into<String>,
        request_key: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            source: source.into(),
            request_key: request_key.into(),
            text: text.into(),
        }
    }
}

/// The committed message and the execution handling it.
#[derive(Debug, Clone)]
pub struct AcceptedMessage {
    /// Position of the original user message in its conversation.
    pub message_seq: u64,
    /// True when the same source and key had already been admitted.
    pub replayed: bool,
    /// The actual response run, including the run that absorbed a queued reservation.
    pub run: RunHandle,
}

/// What the output part read from one AG-UI request, for `Engine::receive`.
#[derive(Debug, Clone, Default)]
pub struct Incoming {
    /// Answers to questions that wait, from `resume`.
    pub answers: Vec<Answer>,
    /// Results of client tool calls, each with the id the screen holds for its tool message
    /// (`message_id`), passed through to the store unchanged. An id already stored for another
    /// message, while the call has no result, fails the whole `receive` (`INVALID_ARGUMENT`).
    pub tool_results: Vec<ClientToolResult>,
    /// The person's new messages; a message with `question_id` answers that question. Every
    /// one must have role `User`.
    pub messages: Vec<Message>,
    /// The tools the screen offers, passed through to [`Received`] unchanged.
    pub client_tools: Vec<ToolSpec>,
}

/// What `receive` stored (api.md "AG-UI 요청 받기", `Received`).
#[derive(Debug, Clone)]
pub struct Received {
    /// The person's new messages that are not answers. Who answers them is the application's
    /// choice.
    pub messages: Vec<Message>,
    /// Messages stored as the answer to a question that does not wait; the asking agent reads
    /// them.
    pub answers: Vec<Message>,
    /// The tools the screen offers.
    pub client_tools: Vec<ToolSpec>,
    /// The runs chosen or made to carry on or to read an answer.
    pub continued: Vec<RunHandle>,
    /// `resume` entries that named a question no longer pending.
    pub skipped_answers: Vec<QuestionId>,
}
