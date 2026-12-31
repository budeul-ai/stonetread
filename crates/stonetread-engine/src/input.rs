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

use stonetread_core::{
    AgentKey, Author, ClosedQuestions, Error, ExecutionScope, Result, RunId, RunRef, ThreadInput,
    store::ResponseEnd,
};

use crate::{Engine, questions::OutsideInput};

impl Engine {
    /// Seal a tracked POST's terminal position before any private IDs are sent.
    /// A competing subscriber may have committed a different decision first.
    #[doc(hidden)]
    pub async fn finish_response(
        &self,
        scope: &ExecutionScope,
        request: &RunId,
        end: ResponseEnd,
    ) -> Result<ResponseEnd> {
        self.inner.open()?;
        self.inner.store.finish_response(scope, request, end).await
    }

    /// The public conversation owns the receipt and any echoed history. Answers
    /// belong to the child's private journal. Validate those in isolation so a
    /// public replay can never become a new message inside the child's run.
    pub(crate) async fn prepare_response(
        &self,
        mut input: OutsideInput,
        tracked: bool,
    ) -> Result<ThreadInput> {
        let thread = input.scope.validate_conversation()?;
        let Some(records) = self.delegated_answers(thread, &input.answers).await? else {
            return self
                .inner
                .questions
                .prepare(input)
                .await
                .map(|(input, _)| input);
        };
        let first = records
            .first()
            .ok_or_else(|| Error::invalid_argument("missing delegated answer"))?;
        if first.body.origin.task.is_some() || first.body.origin.subagent.is_none() {
            return Err(Error::invalid_argument(
                "answer task questions with Runtime::answer",
            ));
        }
        if !input.tool_results.is_empty() {
            return Err(Error::invalid_argument(
                "send client tool results separately from delegated answers",
            ));
        }
        let child = RunRef::new(&first.scope, &first.run_id);
        let parent = std::mem::replace(&mut input.scope, first.scope.clone());
        let history = std::mem::take(&mut input.messages);
        // With a wire ID, an already answered question may be a replay of the
        // identical submission. The store checks that proof under the parent lock.
        if !tracked {
            input.closed = ClosedQuestions::Fail;
        }
        let (mut private, _) = self.inner.questions.prepare(input).await?;
        private.scope = parent;
        private.delegated = Some(child);
        private.messages = history;
        Ok(private)
    }

    /// Direct low-level Engine callers have no wire request ID. They still
    /// receive the same parent handle and cannot mix new input with a resume.
    pub(crate) async fn resume_untracked(
        &self,
        scope: &ExecutionScope,
        incoming: &Incoming,
        by: &Author,
    ) -> Result<Option<Received>> {
        if incoming.answers.is_empty() {
            return Ok(None);
        }
        let Some(records) = self
            .delegated_answers(scope.validate_conversation()?, &incoming.answers)
            .await?
        else {
            return Ok(None);
        };
        let agent: AgentKey = records
            .first()
            .and_then(|q| q.body.origin.path.first())
            .cloned()
            .ok_or_else(|| Error::store("missing parent agent for delegated question"))?;
        let ids = self
            .record_agent_response(scope, agent, incoming.clone(), by, None)
            .await?;
        let mut continued = Vec::new();
        for id in ids {
            continued.push(self.read_handle(&RunRef::new(scope, id)).await?);
        }
        Ok(Some(Received {
            messages: Vec::new(),
            answers: Vec::new(),
            client_tools: incoming.client_tools.clone(),
            continued,
            skipped_answers: Vec::new(),
        }))
    }
}
