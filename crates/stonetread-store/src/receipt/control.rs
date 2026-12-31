//! One namespace shared by keyed answers and steering. Keep only digests in
//! the owner's receipts. The private journal or mailbox already holds the data.
use super::{Entry, digest_fields};
use stonetread_core::{
    Answer, AnswerKind, Author, Error, MessageId, QuestionMessage, Result, Role, TeamSteer,
    ThreadInput,
};

pub(crate) struct Control {
    pub key: String,
    proof: String,
}

impl Control {
    fn new(by: &Author, id: &str, fields: &[&str]) -> Result<Self> {
        by.validate()?;
        MessageId::parse(id)?;
        Ok(Self {
            key: format!("c:{}", digest_fields(&[by.id(), id])),
            proof: digest_fields(fields),
        })
    }

    pub fn steer(input: TeamSteer<'_>) -> Result<Self> {
        Self::new(
            input.by,
            input.request_id,
            &["steer", input.target, input.text],
        )
    }

    pub fn answers(input: &ThreadInput, id: &str, submitted: &[Answer]) -> Result<Self> {
        crate::checks::input(input)?;
        let by = input
            .by
            .as_ref()
            .ok_or_else(|| Error::invalid_argument("missing answer author"))?;
        if submitted.is_empty()
            || !input.tool_results.is_empty()
            || !input.subagent_results.is_empty()
            || input.closed != stonetread_core::ClosedQuestions::Fail
            || input.submission.is_some()
            || input.response_options.is_some()
            || input.client_tools.is_some()
        {
            return Err(Error::invalid_argument("expected an answer batch"));
        }
        submitted.iter().try_for_each(crate::checks::answer)?;
        if !matches_checked_input(submitted, input) {
            return Err(Error::invalid_argument(
                "checked input does not match the submitted answers",
            ));
        }
        // Preserve distinct approve/reject/reply variants, remember settings
        // and array order. JSON object property order has no significance.
        let mut values = serde_json::to_value(submitted)
            .map_err(|_| Error::invalid_argument("invalid answer"))?;
        values.sort_all_objects();
        Self::new(
            by,
            id,
            &["answer", &input.scope.storage_key(), &values.to_string()],
        )
    }

    pub fn replayed(&self, old: Option<&Entry>) -> Result<bool> {
        match old {
            None => Ok(false),
            Some(Entry::Control { control }) if control == &self.proof => Ok(true),
            Some(_) => Err(Error::invalid_argument(
                "request ID already identifies another input",
            )),
        }
    }

    pub fn entry(&self) -> Entry {
        Entry::Control {
            control: self.proof.clone(),
        }
    }
}

// The engine turns a non-blocking reply into a new user message. Its generated
// message ID may differ on retry, but origin, author and answer must agree.
fn matches_checked_input(submitted: &[Answer], input: &ThreadInput) -> bool {
    if input.answers.is_empty() && input.messages.is_empty() {
        return true; // A lookup only, never applied.
    }
    if submitted.len() != input.answers.len() + input.messages.len() {
        return false;
    }
    let mut blocking = input.answers.iter().peekable();
    let mut replies = input.messages.iter();
    submitted.iter().all(|answer| {
        if blocking.next_if(|checked| *checked == answer).is_some() {
            return true;
        }
        let (Some(reply), AnswerKind::Reply(value)) = (replies.next(), &answer.kind) else {
            return false;
        };
        let key = (reply.for_agent.clone(), reply.id.clone());
        answer.remember.is_none()
            && reply.role == Role::User
            && reply.attachments().next().is_none()
            && reply.author == input.by
            && reply.question_id.as_ref() == Some(&answer.question_id)
            && input.question_messages.get(&key) == Some(&QuestionMessage::Reply)
            && match value {
                serde_json::Value::String(text) => &reply.content == text,
                other => serde_json::from_str::<serde_json::Value>(&reply.content)
                    .is_ok_and(|encoded| &encoded == other),
            }
    })
}
