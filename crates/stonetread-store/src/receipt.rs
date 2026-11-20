//! A POST's wire ID may name work another run performs. Only the request row holds
//! its proof; per-effect keys point to that row, keeping large history submissions linear.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, ClientToolResult, Error, InputOutcome, NewRun, ResponseSubmission, Result, RunId,
    RunRecord,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Entry {
    Effect { request: String },
    Request(Receipt),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Receipt {
    agent: AgentKey,
    author: String,
    pub(crate) runs: Vec<RunId>,
    #[serde(default)]
    proof: Option<Proof>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Proof {
    users: BTreeSet<String>,
    replies: BTreeMap<String, String>,
    answers: BTreeMap<String, String>,
    tools: BTreeMap<String, String>,
}

/// Digests avoid duplicating potentially private input in the receipt index.
fn fingerprint(mut value: Value) -> String {
    value.sort_all_objects();
    let mut hash = String::with_capacity(64);
    for byte in Sha256::digest(value.to_string().as_bytes()) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

pub(crate) struct Offered {
    all: Proof,
    retry: Option<String>,
    pending_tools: BTreeSet<String>,
}

fn conflict() -> Error {
    Error::invalid_argument(
        "request run ID or submitted effect already identifies a different submission",
    )
}

impl Offered {
    pub(crate) fn new(
        submission: ResponseSubmission,
        pending: &[ClientToolResult],
    ) -> Result<Self> {
        let mut all = Proof::default();
        let retry = submission
            .answers
            .last()
            .map(|a| format!("q:{}", a.question_id))
            .or_else(|| submission.last_tool.as_ref().map(|id| format!("t:{id}")))
            .or_else(|| submission.user_ids.last().map(|id| format!("m:{id}")));
        all.users
            .extend(submission.user_ids.iter().map(ToString::to_string));
        for (message, question, text) in submission.question_replies {
            all.replies
                .entry(message.to_string())
                .or_insert_with(|| fingerprint(serde_json::json!([question, text])));
        }
        for answer in submission.answers {
            let key = answer.question_id.to_string();
            let digest = fingerprint(answer.to_stored());
            if all
                .answers
                .insert(key, digest.clone())
                .is_some_and(|previous| previous != digest)
            {
                return Err(conflict());
            }
        }
        for (call, value) in submission.tools {
            let digest = fingerprint(value);
            if all
                .tools
                .insert(call.to_string(), digest.clone())
                .is_some_and(|previous| previous != digest)
            {
                return Err(conflict());
            }
        }
        Ok(Self {
            all,
            retry,
            pending_tools: pending.iter().map(|t| t.tool_call_id.to_string()).collect(),
        })
    }

    pub(crate) fn retry_key(&self) -> Option<&str> {
        self.retry.as_deref()
    }

    /// An explicit answer that made no change must be confirmed against its original
    /// receipt, even if this same POST also accepted a new ordinary message.
    pub(crate) fn closed_answers(&self, input: &InputOutcome) -> Vec<String> {
        let accepted = input
            .answered
            .iter()
            .map(stonetread_core::QuestionId::as_str)
            .collect::<BTreeSet<_>>();
        self.all
            .answers
            .keys()
            .filter(|q| !accepted.contains(q.as_str()))
            .cloned()
            .collect()
    }

    fn accepted_tools<'a>(&'a self, input: &InputOutcome) -> BTreeSet<&'a str> {
        let answered = input
            .answered
            .iter()
            .map(stonetread_core::QuestionId::as_str)
            .collect::<BTreeSet<_>>();
        let ignored = input
            .ignored_tool_results
            .iter()
            .map(stonetread_core::ToolCallId::as_str)
            .collect::<BTreeSet<_>>();
        self.pending_tools
            .iter()
            .map(String::as_str)
            .filter(|id| answered.contains(id) || !ignored.contains(id))
            .collect()
    }

    pub(crate) fn effects(&self, input: &InputOutcome) -> Vec<String> {
        let tools = self.accepted_tools(input);
        input
            .messages
            .iter()
            .chain(&input.answer_messages)
            .map(|m| format!("m:{}", m.id))
            .chain(
                input
                    .answered
                    .iter()
                    .filter(|q| !tools.contains(q.as_str()))
                    .map(|q| format!("q:{q}")),
            )
            .chain(tools.iter().map(|id| format!("t:{id}")))
            .collect()
    }

    pub(crate) fn settled_tool(&self, input: &InputOutcome) -> Option<&str> {
        let id = self.retry_key()?.strip_prefix("t:")?;
        if self.accepted_tools(input).contains(id) {
            None
        } else {
            Some(id)
        }
    }

    fn accepted(&self, input: &InputOutcome) -> Proof {
        let users = input
            .messages
            .iter()
            .chain(&input.answer_messages)
            .map(|m| m.id.to_string())
            .filter(|id| self.all.users.contains(id))
            .collect();
        let tools = self
            .accepted_tools(input)
            .into_iter()
            .filter_map(|id| {
                self.all
                    .tools
                    .get(id)
                    .map(|digest| (id.to_owned(), digest.clone()))
            })
            .collect();
        let replies = input
            .answer_messages
            .iter()
            .filter_map(|m| {
                self.all
                    .replies
                    .get(m.id.as_str())
                    .map(|d| (m.id.to_string(), d.clone()))
            })
            .collect();
        Proof {
            users,
            replies,
            answers: self.all.answers.clone(),
            tools,
        }
    }
}

impl Receipt {
    pub(crate) fn new(
        request: &NewRun,
        input: &InputOutcome,
        response: Option<&RunRecord>,
        offered: Option<&Offered>,
    ) -> Self {
        let mut runs: Vec<_> = input.continued.iter().map(|r| r.run_id.clone()).collect();
        if let Some(r) = response
            && !runs.contains(&r.run_id)
        {
            runs.push(r.run_id.clone());
        }
        Self {
            agent: request.agent.clone(),
            author: request
                .requested_by
                .as_ref()
                .map_or("", |by| by.id())
                .into(),
            runs,
            proof: offered.map(|o| o.accepted(input)),
        }
    }

    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        self.agent == other.agent && self.author == other.author
    }

    pub(crate) fn check_answer(
        &self,
        other: &Self,
        offered: &Offered,
        question: &str,
    ) -> Result<()> {
        let Some(digest) = self.proof.as_ref().and_then(|p| p.answers.get(question)) else {
            return Err(conflict());
        };
        if self.same_owner(other) && offered.all.answers.get(question) == Some(digest) {
            Ok(())
        } else {
            Err(conflict())
        }
    }

    pub(crate) fn has_proof(&self) -> bool {
        self.proof.is_some()
    }

    pub(crate) fn confirm_tool(&mut self, prior: &Self, offered: &Offered, id: &str) -> Result<()> {
        let accepted = prior
            .proof
            .as_ref()
            .and_then(|p| p.tools.get(id))
            .ok_or_else(conflict)?;
        if !self.same_owner(prior) || offered.all.tools.get(id) != Some(accepted) {
            return Err(conflict());
        }
        self.proof
            .as_mut()
            .ok_or_else(conflict)?
            .tools
            .insert(id.to_owned(), accepted.clone());
        Ok(())
    }

    /// Another request ID may replay a subset of a submission's accepted inputs.
    /// Keep only that subset as the new request's proof, and verify every explicit answer.
    pub(crate) fn follow(mut self, proposed: &Self, offered: &Offered, key: &str) -> Result<Self> {
        if !self.same_owner(proposed) {
            return Err(conflict());
        }
        let kept = self.proof.as_mut().ok_or_else(conflict)?;
        if offered
            .all
            .answers
            .iter()
            .any(|(id, value)| kept.answers.get(id) != Some(value))
        {
            return Err(conflict());
        }
        if let Some(id) = key.strip_prefix("t:") {
            let accepted = kept.tools.get(id).ok_or_else(conflict)?;
            if offered.all.tools.get(id) != Some(accepted) {
                return Err(conflict());
            }
        }
        if kept.tools.iter().any(|(id, value)| {
            offered
                .all
                .tools
                .get(id)
                .is_some_and(|incoming| incoming != value)
        }) {
            return Err(conflict());
        }
        if kept.replies.iter().any(|(id, value)| {
            offered.all.users.contains(id) && offered.all.replies.get(id) != Some(value)
        }) {
            return Err(conflict());
        }
        kept.replies.retain(|id, _| offered.all.users.contains(id));
        kept.answers.clone_from(&offered.all.answers);
        kept.tools
            .retain(|id, _| offered.all.tools.contains_key(id));
        kept.users.retain(|id| offered.all.users.contains(id));
        Ok(self)
    }

    pub(crate) fn replay(
        self,
        proposed: &Self,
        offered: &Offered,
        new_effects: &[String],
    ) -> Result<Self> {
        let proof = self.proof.as_ref().ok_or_else(conflict)?;
        if !self.same_owner(proposed)
            || !new_effects.is_empty()
            || !proof.users.is_subset(&offered.all.users)
            || proof
                .replies
                .iter()
                .any(|(id, value)| offered.all.replies.get(id) != Some(value))
            || proof.answers != offered.all.answers
            || proof
                .tools
                .iter()
                .any(|(call, digest)| offered.all.tools.get(call) != Some(digest))
        {
            return Err(conflict());
        }
        Ok(self)
    }
}

pub(crate) fn request_key(id: &RunId) -> String {
    format!("r:{id}")
}

pub(crate) fn lookup(entries: &BTreeMap<String, Entry>, key: &str) -> Result<Option<Receipt>> {
    match entries.get(key) {
        None => Ok(None),
        Some(Entry::Request(receipt)) => Ok(Some(receipt.clone())),
        Some(Entry::Effect { request }) => match entries.get(request) {
            Some(Entry::Request(receipt)) => Ok(Some(receipt.clone())),
            _ => Err(Error::internal("response receipt has no request record")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receipt_written_without_input_proof_cannot_confirm_a_retransmission() {
        let prior: Receipt =
            serde_json::from_value(serde_json::json!({"agent":"a","author":"sam","runs":["r"]}))
                .unwrap();
        let attempt = Offered::new(ResponseSubmission::default(), &[]).unwrap();
        assert!(prior.clone().replay(&prior, &attempt, &[]).is_err());
        assert!(prior.clone().follow(&prior, &attempt, "m:x").is_err());
    }
}
