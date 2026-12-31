//! A POST's wire ID may name work another run performs. Only the request row holds
//! its proof; per-effect keys point to that row, keeping large history submissions linear.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod control;
mod delegated;
pub(crate) use control::Control;
pub(crate) use delegated::{
    Viewer, bind_end, blocks, check_end, check_pending, mixed_input, not_waiting,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, Error, ExternalMessageAccepted, ExternalMessageAdmission, InputOutcome, Message,
    NewRun, ResponseRecorded, ResponseSubmission, Result, RunId, RunRecord, RunRequested,
    StoredRunRequest, ThreadInput,
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Entry {
    RunFiles {
        run_files: String,
    },
    Control {
        control: String,
    },
    Invocation {
        invocation: Box<stonetread_core::ToolInvocation>,
    },
    Effect {
        request: String,
    },
    Request(Box<Receipt>),
    External(ExternalReceipt),
}

/// Prepared before locking a scope, including the immutable proof for a redelivery.
pub(crate) struct ExternalInput {
    pub key: String,
    pub proof: String,
    pub run: NewRun,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ExternalReceipt {
    proof: String,
    pub run_id: RunId,
    message_seq: u64,
}

impl ExternalInput {
    pub fn prepare(input: ExternalMessageAdmission) -> Result<Self> {
        input.validate()?;
        // Each field is length-delimited. Sources and keys can themselves contain colons.
        let key = format!("x:{}", digest_fields(&[&input.source, &input.request_key]));
        let proof = digest_fields(&[input.requester.id(), input.agent.as_str(), &input.text]);
        let run = NewRun {
            scope: input.scope,
            run_id: input.candidate_run_id,
            run_id_given: false,
            agent: input.agent,
            messages: vec![Message::user(input.text).author(input.requester.clone())],
            request: StoredRunRequest {
                requested_by_name: input.requester.display_name().map(str::to_owned),
                ..Default::default()
            },
            requested_by: Some(input.requester),
            starts_after: None,
        };
        crate::checks::new_run(&run)?;
        Ok(Self { key, proof, run })
    }
}

pub(crate) fn digest_fields(fields: &[&str]) -> String {
    let mut digest = Sha256::new();
    for field in fields {
        digest.update(
            u64::try_from(field.len())
                .expect("field length fits u64")
                .to_be_bytes(),
        );
        digest.update(field.as_bytes());
    }
    hex::encode(digest.finalize())
}

impl ExternalReceipt {
    /// The ordinary run request has committed exactly one new user message, whether
    /// the candidate was queued or absorbed. A colliding candidate must roll back.
    pub fn new(proof: String, reserved: &RunRequested) -> Result<Self> {
        let [stored] = reserved.stored.as_slice() else {
            return Err(Error::invalid_argument(
                "external admission did not reserve a new message",
            ));
        };
        Ok(Self {
            proof,
            run_id: reserved.run.run_id.clone(),
            message_seq: stored.seq,
        })
    }

    pub fn verify(entry: &Entry, proof: &str) -> Result<Self> {
        match entry {
            Entry::External(receipt) if receipt.proof == proof => Ok(receipt.clone()),
            Entry::External(_) => Err(Error::invalid_argument(
                "external request key identifies a different submission",
            )),
            _ => Err(Error::internal("invalid external receipt")),
        }
    }

    pub fn accepted(&self, run: RunRecord, replayed: bool) -> ExternalMessageAccepted {
        ExternalMessageAccepted {
            run,
            message_seq: self.message_seq,
            replayed,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Receipt {
    agent: AgentKey,
    author: String,
    runs: Vec<RunId>,
    #[serde(default)]
    proof: Option<Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<stonetread_core::store::ResponseBoundary>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Proof {
    // Default admissions retain the on-disk shape of existing receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    options: Option<String>,
    // Binds a delegated answer to one child journal and the complete echoed input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegated: Option<String>,
    users: BTreeSet<String>,
    /// Ordered, accepted user messages carrying files. Keep only their digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<(String, String)>,
    replies: BTreeMap<String, String>,
    answers: BTreeMap<String, String>,
    tools: BTreeMap<String, String>,
}

impl Proof {
    /// A screen may echo older history or retry only a subset of accepted
    /// messages. Compare the shared messages in the order they were sent.
    fn same_files(&self, other: &Self) -> bool {
        self.files
            .iter()
            .filter(|(id, _)| other.users.contains(id))
            .eq(other.files.iter().filter(|(id, _)| self.users.contains(id)))
    }
}

/// Digests avoid duplicating potentially private input in the receipt index.
fn fingerprint(mut value: Value) -> String {
    value.sort_all_objects();
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

/// R2: a thread's queued run may absorb another request and lose its
/// single-message source. Keep each admission separate, including merged IDs.
/// Standalone roots already fingerprint all messages. Ordinary text
/// admissions without bindings need no receipt.
pub(crate) struct RunProof {
    pub key: String,
    proof: Option<String>,
}

impl RunProof {
    pub fn new(request: &NewRun) -> Result<Self> {
        let key = format!("f:{}", request.run_id);
        if request.scope.conversation_id().is_some()
            && (request.request.agent_instance.is_some()
                || !request.request.delegate_instances.is_empty())
        {
            return Ok(Self {
                key,
                proof: Some(hex::encode(crate::rules::request_proof(request)?)),
            });
        }
        let mut files = Vec::new();
        if request.scope.standalone_root() != Some(&request.run_id) {
            for (index, message) in request.messages.iter().enumerate() {
                if message.attachments().next().is_some() {
                    files.push((
                        index,
                        &message.id,
                        message.author.as_ref().map(stonetread_core::Author::id),
                        &message.for_agent,
                        message.role,
                        &message.question_id,
                        &message.parts,
                    ));
                }
            }
        }
        Ok(Self {
            key,
            proof: (!files.is_empty()).then(|| {
                fingerprint(serde_json::json!([
                    request.agent,
                    request
                        .requested_by
                        .as_ref()
                        .map(stonetread_core::Author::id),
                    files,
                ]))
            }),
        })
    }

    pub fn verify(&self, stored: Option<&Entry>) -> Result<()> {
        match (&self.proof, stored) {
            (None, None) => Ok(()),
            (Some(proof), Some(Entry::RunFiles { run_files })) if proof == run_files => Ok(()),
            _ => Err(conflict()),
        }
    }

    pub fn into_entry(self) -> Option<(String, Entry)> {
        self.proof
            .map(|run_files| (self.key, Entry::RunFiles { run_files }))
    }
}

struct Offered {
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
    fn new(submission: ResponseSubmission, input: &ThreadInput) -> Result<Self> {
        let mut all = Proof::default();
        let retry = submission
            .answers
            .last()
            .map(|a| format!("q:{}", a.question_id))
            .or_else(|| submission.last_tool.as_ref().map(|id| format!("t:{id}")))
            .or_else(|| submission.user_ids.last().map(|id| format!("m:{id}")));
        all.users
            .extend(submission.user_ids.iter().map(ToString::to_string));
        for message in &input.messages {
            if message.attachments().next().is_some() {
                all.files.push((
                    message.id.to_string(),
                    fingerprint(serde_json::json!(message.parts)),
                ));
            }
        }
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
            pending_tools: input
                .tool_results
                .iter()
                .map(|t| t.tool_call_id.to_string())
                .collect(),
        })
    }

    fn retry_key(&self) -> Option<&str> {
        self.retry.as_deref()
    }

    /// An explicit answer that made no change must be confirmed against its original
    /// receipt, even if this same POST also accepted a new ordinary message.
    fn closed_answers<'a>(&'a self, input: &InputOutcome) -> impl Iterator<Item = &'a str> {
        let accepted = input
            .answered
            .iter()
            .map(stonetread_core::QuestionId::as_str)
            .collect::<BTreeSet<_>>();
        self.all
            .answers
            .keys()
            .map(String::as_str)
            .filter(move |q| !accepted.contains(q))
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

    fn effects(&self, input: &InputOutcome) -> Vec<String> {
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

    fn settled_tool(&self, input: &InputOutcome) -> Option<&str> {
        let id = self.retry_key()?.strip_prefix("t:")?;
        if self.accepted_tools(input).contains(id) {
            None
        } else {
            Some(id)
        }
    }

    fn accepted(&self, input: &InputOutcome) -> Proof {
        let users: BTreeSet<_> = input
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
            options: self.all.options.clone(),
            delegated: self.all.delegated.clone(),
            files: self
                .all
                .files
                .iter()
                .filter(|(id, _)| users.contains(id))
                .cloned()
                .collect(),
            users,
            replies,
            answers: self.all.answers.clone(),
            tools,
        }
    }
}

impl Receipt {
    fn new(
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
            boundary: None,
        }
    }

    fn same_owner(&self, other: &Self) -> bool {
        self.agent == other.agent && self.author == other.author
    }

    fn check_answer(&self, other: &Self, offered: &Offered, question: &str) -> Result<()> {
        let Some(digest) = self.proof.as_ref().and_then(|p| p.answers.get(question)) else {
            return Err(conflict());
        };
        if self.same_owner(other) && offered.all.answers.get(question) == Some(digest) {
            Ok(())
        } else {
            Err(conflict())
        }
    }

    fn has_proof(&self) -> bool {
        self.proof.is_some()
    }

    fn confirm_tool(&mut self, prior: &Self, offered: &Offered, id: &str) -> Result<()> {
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
    fn follow(mut self, proposed: &Self, offered: &Offered, key: &str) -> Result<Self> {
        if !self.same_owner(proposed) {
            return Err(conflict());
        }
        let kept = self.proof.as_mut().ok_or_else(conflict)?;
        if kept.options != offered.all.options
            || kept.delegated != offered.all.delegated
            || !kept.same_files(&offered.all)
        {
            return Err(conflict());
        }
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
        kept.files.retain(|(id, _)| offered.all.users.contains(id));
        Ok(self)
    }

    fn replay(self, proposed: &Self, offered: &Offered, new_effects: &[String]) -> Result<Self> {
        let proof = self.proof.as_ref().ok_or_else(conflict)?;
        if !self.same_owner(proposed)
            || !new_effects.is_empty()
            || proof.options != offered.all.options
            || proof.delegated != offered.all.delegated
            || !proof.users.is_subset(&offered.all.users)
            || !proof.same_files(&offered.all)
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

/// One response candidate and the immutable evidence for the submitted request.
/// Build this before locking the scope, and reuse it on a transaction retry.
pub(crate) struct ResponseInput {
    request: NewRun,
    tracked: Option<(String, Offered)>,
}

impl ResponseInput {
    pub fn prepare(input: &mut ThreadInput, agent: AgentKey, id: RunId) -> Result<Self> {
        crate::checks::input(input)?;
        if let Some(options) = &input.response_options {
            options.validate()?;
        }
        let request = crate::rules::response_candidate(input, agent, id)?;
        let delegated = delegated::proof(input)?;
        let options = input
            .response_options
            .take()
            .filter(|options| options.as_ref() != &stonetread_core::AguiRunOptions::default());
        let tracked = input
            .submission
            .take()
            .map(|s| Offered::new(s, input))
            .transpose()?
            .map(|mut offered| {
                offered.all.options = options.map(|value| fingerprint(serde_json::json!(value)));
                // A delegated retry is verified before consulting the parent
                // journal. Its original proof must also cover echoed files.
                offered.all.delegated = delegated.map(|prior| {
                    if offered.all.files.is_empty() {
                        prior
                    } else {
                        fingerprint(serde_json::json!([prior, offered.all.files]))
                    }
                });
                (format!("r:{}", request.run_id), offered)
            });
        Ok(Self { request, tracked })
    }

    pub fn request_key(&self) -> Option<&str> {
        self.tracked.as_ref().map(|(key, _)| key.as_str())
    }

    pub fn reservation(
        &self,
        input: &InputOutcome,
        existing: Option<&Receipt>,
    ) -> Result<Option<NewRun>> {
        if input.messages.is_empty() || existing.is_some() {
            return Ok(None);
        }
        crate::checks::new_run(&self.request)?;
        let mut run = self.request.clone();
        run.request.source = crate::rules::input_source(run.requested_by.as_ref(), &input.messages);
        crate::rules::bind_files(&mut run.request, &input.messages);
        Ok(Some(run))
    }

    /// Collect the evidence needed to verify the accepted input. Only one prior
    /// receipt at a time is read, even for a POST containing many closed answers.
    pub fn review(
        &self,
        input: InputOutcome,
        existing: Option<Receipt>,
        reserved: Option<RunRequested>,
    ) -> Result<Review<'_>> {
        let response_run = reserved
            .map(|run| crate::rules::reserved(run, self.tracked.is_some()))
            .transpose()?;
        let offered = self.tracked.as_ref().map(|(_, offered)| offered);
        let receipt = Receipt::new(&self.request, &input, response_run.as_ref(), offered);
        let effects = offered.map_or_default(|o| o.effects(&input));
        let mut review = Review {
            input,
            response_run,
            receipt,
            effects,
            existing,
            tracked: self.tracked.as_ref(),
            checks: VecDeque::new(),
        };
        if let Some(offered) = offered {
            if let Some(tool) = offered.settled_tool(&review.input) {
                review.checks.push_back(Check::Tool(tool));
            }
            if review.existing.is_none() {
                review
                    .checks
                    .extend(offered.closed_answers(&review.input).map(Check::Answer));
                if review.effects.is_empty()
                    && let Some(retry) = offered.retry_key()
                {
                    review.checks.push_back(Check::Retry(retry));
                }
            }
        }
        Ok(review)
    }
}

#[derive(Clone, Copy)]
enum Check<'a> {
    Tool(&'a str),
    LegacyTool(&'a str),
    Answer(&'a str),
    Retry(&'a str),
}

pub(crate) struct Review<'a> {
    input: InputOutcome,
    response_run: Option<RunRecord>,
    receipt: Receipt,
    effects: Vec<String>,
    existing: Option<Receipt>,
    tracked: Option<&'a (String, Offered)>,
    checks: VecDeque<Check<'a>>,
}

impl Review<'_> {
    /// Bind each lookup key to its check. The store only supplies the read,
    /// synchronously in memory or asynchronously on the locked SQL connection.
    pub fn next_check(&mut self) -> Option<(String, impl FnOnce(Option<Receipt>) -> Result<()>)> {
        let (_, offered) = self.tracked?;
        let check = *self.checks.front()?;
        let key = match check {
            Check::Tool(id) => format!("t:{id}"),
            Check::LegacyTool(id) | Check::Answer(id) => format!("q:{id}"),
            Check::Retry(key) => key.to_owned(),
        };
        Some((key, move |prior: Option<Receipt>| {
            self.checks.pop_front();
            match check {
                Check::Tool(id) => {
                    if let Some(prior) = prior {
                        self.receipt.confirm_tool(&prior, offered, id)?;
                    } else {
                        self.checks.push_front(Check::LegacyTool(id));
                    }
                }
                Check::LegacyTool(_) => {
                    if prior.is_some_and(|old| !old.has_proof()) {
                        return Err(Error::invalid_argument(
                            "client tool receipt predates verification",
                        ));
                    }
                }
                Check::Answer(id) => {
                    let prior = prior.ok_or_else(|| Error::question_not_pending(&id.into()))?;
                    prior.check_answer(&self.receipt, offered, id)?;
                }
                Check::Retry(key) => {
                    if let Some(prior) = prior
                        && (prior.same_owner(&self.receipt) || !key.starts_with("m:"))
                    {
                        self.receipt = prior.follow(&self.receipt, offered, key)?;
                    }
                }
            }
            Ok(())
        }))
    }

    pub fn finish(mut self) -> Result<(ResponseRecorded, Option<Writes>)> {
        if !self.checks.is_empty() {
            return Err(Error::internal("missing response receipt check"));
        }
        let mut save = None;
        if let Some((key, offered)) = self.tracked {
            if let Some(stored) = self.existing {
                self.receipt = stored.replay(&self.receipt, offered, &self.effects)?;
            } else {
                save = Some(key.clone());
            }
        }
        let record = ResponseRecorded {
            request_runs: self.receipt.runs.clone(),
            input: self.input,
            response_run: self.response_run,
        };
        let writes = save.map(|key| Writes {
            key,
            effects: self.effects,
            receipt: self.receipt,
            resume_parent: None,
        });
        Ok((record, writes))
    }
}

/// A single request owns the proof. Stream its small effect pointers first.
pub(crate) struct Writes {
    resume_parent: Option<RunId>,
    key: String,
    effects: Vec<String>,
    receipt: Receipt,
}

impl Writes {
    pub fn entries(
        mut self,
        through_seq: u64,
        open: Vec<stonetread_core::PendingQuestion>,
        waiting_elsewhere: bool,
    ) -> impl Iterator<Item = (String, Entry)> {
        // A new POST echoing an older message has its own boundary. A retry of the same
        // wire ID never writes a new receipt, even after an answer on another worker.
        let mut interrupts = Vec::new();
        let mut blocked_elsewhere = BTreeSet::new();
        // A non-requesting account owner receives an ACK, never other cards
        // (including unrelated ones associated with the same agent).
        let ack_only = self.receipt.runs.is_empty()
            && self
                .receipt
                .proof
                .as_ref()
                .is_some_and(|p| p.delegated.is_some());
        if waiting_elsewhere && !self.receipt.runs.is_empty() && self.resume_parent.is_none() {
            blocked_elsewhere.insert(self.receipt.agent.clone());
        }
        for q in open.into_iter().filter(|_| !ack_only) {
            if self.receipt.runs.is_empty() && q.agent != self.receipt.agent {
                continue;
            }
            if q.requested_by
                .as_ref()
                .is_some_and(|by| by.id() != self.receipt.author)
            {
                blocked_elsewhere.insert(q.agent);
            } else {
                interrupts.push(q.id);
            }
        }
        self.receipt.boundary = Some(stonetread_core::store::ResponseBoundary {
            resume_parent: self.resume_parent,
            end: None,
            through_seq,
            interrupts,
            blocked_elsewhere: blocked_elsewhere.into_iter().collect(),
        });
        let pointer = Entry::Effect {
            request: self.key.clone(),
        };
        self.effects
            .into_iter()
            .map(move |effect| (effect, pointer.clone()))
            .chain(std::iter::once((
                self.key,
                Entry::Request(Box::new(self.receipt)),
            )))
    }
}

pub(crate) fn lookup(entries: &BTreeMap<String, Entry>, key: &str) -> Result<Option<Receipt>> {
    match entries.get(key) {
        None => Ok(None),
        Some(
            Entry::External(_)
            | Entry::Control { .. }
            | Entry::Invocation { .. }
            | Entry::RunFiles { .. },
        ) => Err(Error::internal("unexpected external receipt")),
        Some(Entry::Request(receipt)) => Ok(Some(receipt.as_ref().clone())),
        Some(Entry::Effect { request }) => match entries.get(request) {
            Some(Entry::Request(receipt)) => Ok(Some(receipt.as_ref().clone())),
            _ => Err(Error::internal("response receipt has no request record")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_02_boundary_and_submission_remain_replayable() {
        let json = serde_json::json!({
            "agent": "a", "author": "sam", "runs": ["r"],
            "proof": {"users": [], "replies": {}, "answers": {}, "tools": {}},
            "boundary": {"through_seq": 7, "interrupts": ["prior"]}
        });
        let entry: Entry = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&entry).unwrap(), json);
        let Entry::Request(prior) = entry else {
            panic!("expected a request receipt");
        };
        let attempt = Offered::new(ResponseSubmission::default(), &ThreadInput::new("t")).unwrap();
        let replay = prior
            .as_ref()
            .clone()
            .replay(&prior, &attempt, &[])
            .unwrap();
        let boundary = replay.boundary.unwrap();
        assert_eq!(boundary.through_seq, 7);
        assert_eq!(boundary.interrupts, ["prior"]);
        assert!(boundary.end.is_none());
        assert!(boundary.resume_parent.is_none());
    }

    #[test]
    fn a_receipt_written_without_input_proof_cannot_confirm_a_retransmission() {
        let prior: Receipt =
            serde_json::from_value(serde_json::json!({"agent":"a","author":"sam","runs":["r"]}))
                .unwrap();
        let attempt = Offered::new(ResponseSubmission::default(), &ThreadInput::new("t")).unwrap();
        assert!(prior.clone().replay(&prior, &attempt, &[]).is_err());
        assert!(prior.clone().follow(&prior, &attempt, "m:x").is_err());
    }
}
