//! What `Engine::receive` takes and gives (api.md "AG-UI 요청 받기").

use stonetread_core::{Answer, ClientToolResult, Message, QuestionId, ToolSpec};

use crate::handle::RunHandle;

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
