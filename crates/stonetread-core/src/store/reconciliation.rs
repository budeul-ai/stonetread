//! A host can verify the current external state after losing a reply.
//! The observation never replaces the original outcome or the user's decision.
use super::{
    AllowedBy, Answer, Author, Error, Message, PendingQuestion, QuestionId, QuestionKind,
    QuestionRecord, QuestionStatus, Result, RunRecord, RunRef, RunStatus, RunsOn, StoredMessage,
    ToolCallRecord, ToolCallStatus, UtcDateTime,
};
use sha2::{Digest, Sha256};
use std::fmt;

const NOTICE: &str = "The original reply is unknown. Do not repeat the action. The host checked this current state:\n";
const META: &str = "stonetread.observation.v1";

/// A trusted, private lookup of a single owner-approved call and its retry.
/// Only obtainable from the original task. Never accept a selector from the model.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct RetryTarget {
    /// The run that first asked for the call, before its approval.
    pub run: RunRef,
    /// The unanswered retry on the continuation that performed the call.
    pub retry: PendingQuestion,
    /// The original approval as it was presented.
    pub approval: PendingQuestion,
    /// Who approved the original attempt.
    pub approved_by: Author,
    /// When the original approval was recorded.
    pub approved_at: UtcDateTime,
    /// When the tool started.
    pub started_at: UtcDateTime,
    /// When the engine recorded that the reply was lost.
    pub reported_at: UtcDateTime,
    /// Stable revision including the private authorization terms and both runs.
    pub revision: String,
}

impl fmt::Debug for RetryTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryTarget")
            .field("run", &self.run)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

fn describes(q: &QuestionRecord, run: &RunRecord, call: &ToolCallRecord) -> bool {
    q.scope == call.scope
        && q.scope == run.scope
        && q.run_id == run.run_id
        && q.agent == run.agent
        && q.blocking
        && q.gates_call
        && q.body.account == call.account
        && q.body.account_owner == call.account_owner
        && q.body.target == call.target
        && q.body.requested_by == run.requested_by
        && q.body.tool.as_ref() == Some(&call.name)
        && q.body.arguments.as_ref() == Some(&call.arguments)
        && q.tool_call_id.as_ref() == Some(&call.tool_call_id)
        && q.body.subagent.is_none()
        && q.body.origin.subagent.is_none()
        && q.body.origin.path.last() == Some(&run.agent)
        && match &run.request.team {
            Some(link) => {
                q.body.origin.thread.as_ref() == Some(&link.thread)
                    && q.body.origin.task.as_ref() == Some(&link.task)
                    && run
                        .scope
                        .standalone_root()
                        .is_some_and(|id| id.as_str() == link.instance)
                    && crate::TeamLink::root_of(&link.task) == link.root
            }
            None => q.body.origin == crate::CallOrigin::direct(&run.scope, &run.agent),
        }
        && q.body
            .authorization_fingerprint
            .as_deref()
            .is_some_and(|v| !v.is_empty())
}

fn related_runs(first: &RunRecord, second: &RunRecord) -> bool {
    first.status == RunStatus::Interrupted
        && first.scope == second.scope
        && first.agent == second.agent
        && second.continues.as_ref() == Some(&first.run_id)
        && second.run_id != first.run_id
        && first.requested_by == second.requested_by
        && first.request.dispatch_id == second.request.dispatch_id
        && first.request.team == second.request.team
        && first.request.subagent_parent.is_none()
        && second.request.subagent_parent.is_none()
}

impl QuestionRecord {
    /// Bind an explicit approval to its original invocation. The reader
    /// checks the requester's authority and the expected actor separately.
    #[doc(hidden)]
    #[must_use]
    pub fn approves_call(&self, original: &RunRecord, call: &ToolCallRecord) -> bool {
        describes(self, original, call)
            && call.run_id == original.run_id
            && self.kind == QuestionKind::Approval
            && self.question_id == QuestionId::for_call(&call.tool_call_id)
            && self.status == QuestionStatus::Answered
            && self.answered_at.is_some()
            && self.answered_by.is_some()
            && self.answer.as_ref().is_some_and(|a| {
                Answer::from_stored(self.question_id.clone(), a.clone()).is_ok_and(|a| a.approves())
            })
    }
}

fn approved_once(
    original: &RunRecord,
    execution: &RunRecord,
    approval: &QuestionRecord,
    call: &ToolCallRecord,
    observation_only: bool,
) -> bool {
    let Some(by) = &approval.answered_by else {
        return false;
    };
    let Some(requester) = &original.requested_by else {
        return false;
    };
    // Another person can approve only as the owner of an identified
    // connection. A custom answer policy alone cannot extend this path.
    if by != requester
        && !call.account.as_deref().is_some_and(|id| {
            !id.trim().is_empty() && crate::limits::check_toolset_account(id).is_ok()
        })
    {
        return false;
    }
    approval.approves_call(original, call)
        && approval.answer.as_ref() == Some(&Answer::approve(&approval.question_id).to_stored())
        && approval.body.account_owner.as_ref().unwrap_or(requester) == by
        && call.retries == 0
        && call.grant_id.is_none()
        && ((!observation_only && by == requester)
            || matching_listings(original, execution, approval, call, observation_only))
}

// Cross-owner reconciliation is restricted to an identified account on a
// task. Both snapshots must agree on the owner, member and connection.
fn matching_listings(
    original: &RunRecord,
    execution: &RunRecord,
    approval: &QuestionRecord,
    call: &ToolCallRecord,
    observation_only: bool,
) -> bool {
    let Some((set, member)) = crate::split_toolset_tool(&call.name) else {
        return false;
    };
    call.runs_on == RunsOn::Toolset
        && approval.body.toolset.as_deref() == Some(set)
        && original.request.team.is_some()
        && [original, execution].iter().all(|run| {
            let Some(snapshot) = &run.agent_snapshot else {
                return false;
            };
            let Some(listing) = snapshot.toolsets.iter().find(|s| s.name == set) else {
                return false;
            };
            if snapshot.key != run.agent
                || listing.account != call.account
                || listing.target != call.target
                || listing.owner_id.as_deref()
                    != approval.body.account_owner.as_ref().map(Author::id)
            {
                return false;
            }
            if observation_only {
                listing.observes_unknown(member)
            } else {
                !listing.unavailable
                    && !listing.stale
                    && listing.tools.iter().any(|t| t.name() == member)
            }
        })
}

impl RetryTarget {
    /// Check both private listings and the original decision while the
    /// approval carrier is running, before parking it for a host read.
    #[doc(hidden)]
    #[must_use]
    pub fn may_wait_for_observation(
        original: &RunRecord,
        execution: &RunRecord,
        approval: &QuestionRecord,
        call: &ToolCallRecord,
    ) -> bool {
        execution.status == RunStatus::Running
            && execution.cancel_requested_at.is_none()
            && related_runs(original, execution)
            && approved_once(original, execution, approval, call, true)
    }

    /// Common store validation for a live request or a read after settlement.
    /// Stores must separately arbitrate cancellation, the deadline and any replay.
    #[doc(hidden)]
    #[must_use]
    pub fn from_records(
        original: &RunRecord,
        asking: &RunRecord,
        approval: &QuestionRecord,
        retry: &QuestionRecord,
        call: &ToolCallRecord,
    ) -> Option<Self> {
        let approved_by = approval.answered_by.as_ref()?;
        let approved_at = approval.answered_at?;
        let started_at = call.started_at?;
        let reported_at = retry.created_at;
        if asking.status != RunStatus::Interrupted
            || !related_runs(original, asking)
            || !approved_once(
                original,
                asking,
                approval,
                call,
                retry.is_observation_only(),
            )
            || !describes(retry, asking, call)
            || retry.kind != QuestionKind::Retry
            || retry.question_id != QuestionId::retry_of(&call.tool_call_id)
            || approval.body.authorization_fingerprint != retry.body.authorization_fingerprint
            || approval.body.toolset != retry.body.toolset
            || approval.body.account_owner != retry.body.account_owner
            || approval.body.target != retry.body.target
            || retry.body.origin != approval.body.origin
            || retry.body.remember.is_some()
            || retry.answer.is_some()
            || retry.answered_by.is_some()
            || retry.answered_at.is_some()
            || retry.answer_message_seq.is_some()
            || retry.read_by.is_some()
            || call.allowed_by != Some(AllowedBy::Approval)
            || !matches!(call.runs_on, RunsOn::Toolset | RunsOn::Server)
            || (call.runs_on == RunsOn::Toolset) != retry.body.toolset.is_some()
            || !matches!(
                (retry.status, call.status),
                (QuestionStatus::Pending, ToolCallStatus::AwaitingApproval)
                    | (QuestionStatus::Cancelled, ToolCallStatus::Unknown)
            )
            || approved_at < approval.created_at
            || started_at < approved_at
            || reported_at < started_at
        {
            return None;
        }
        let run = original.run_ref();
        let fingerprint = &approval.body.authorization_fingerprint;
        let approval = approval.to_pending();
        let retry = retry.to_pending();
        let bytes = serde_json::to_vec(&(
            "stonetread.retry.v1",
            &run,
            &approval,
            &retry,
            fingerprint,
            approved_by.id(),
            approved_at.unix_timestamp_nanos(),
            started_at.unix_timestamp_nanos(),
            reported_at.unix_timestamp_nanos(),
            call.message_seq,
            call.ordinal,
            call.runs_on,
            &original.request.team,
            original
                .agent_snapshot
                .as_ref()
                .map(|a| &a.definition_revision),
        ))
        .ok()?;
        Some(Self {
            run,
            approval,
            retry,
            approved_by: approved_by.clone(),
            approved_at,
            started_at,
            reported_at,
            revision: hex::encode(Sha256::digest(bytes)),
        })
    }
}

/// A bounded, model-safe statement from a trusted host's independent read.
/// The host authenticates the reader, rechecks the resource and access, and
/// supplies the revision from that read. No credentials or source files belong here.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolObservation {
    /// Host's stable identifier for this exact observation.
    pub revision: String,
    /// Minimal evidence safe to share with the same task.
    pub content: String,
}

impl fmt::Debug for ToolObservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolObservation").finish_non_exhaustive()
    }
}

impl ToolObservation {
    /// Host observations have no producing run. Do not treat a damaged
    /// observation as an ordinary result on the basis of a single flag.
    #[doc(hidden)]
    #[must_use]
    pub fn needs_verification(row: &StoredMessage) -> bool {
        !row.visible
            || row.run_id.is_none()
            || row.metadata.contains_key(META)
            || row.id.as_str().starts_with("st-msg-observed-")
    }

    /// Use an opaque revision (1–128 letters, digits or `-_.:`) and up to 8192 bytes.
    pub fn new(revision: impl Into<String>, content: impl Into<String>) -> Result<Self> {
        let value = Self {
            revision: revision.into(),
            content: content.into(),
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<()> {
        if !(1..=128).contains(&self.revision.len())
            || !self
                .revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || self.content.len() > 8192
            || self.content.trim().is_empty()
            || self
                .content
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        {
            return Err(Error::invalid_argument("invalid tool observation"));
        }
        Ok(())
    }

    /// The private, server-reserved message shared by all store implementations.
    #[doc(hidden)]
    pub fn message(&self, target: &RetryTarget) -> Result<Message> {
        self.validate()?;
        let call = target
            .retry
            .tool_call_id
            .as_ref()
            .ok_or_else(|| Error::invalid_argument("missing retry call"))?;
        Ok(Message::tool(call, format!("{NOTICE}{}", self.content))
            .id(format!("st-msg-observed-{}", target.revision))
            .for_agent(&target.retry.agent)
            .visible(false)
            .metadata(
                META,
                serde_json::json!({"target":target.revision,"revision":self.revision}),
            ))
    }

    /// Test an exact replay including the message's origin and visibility.
    #[doc(hidden)]
    #[must_use]
    pub fn matches(&self, target: &RetryTarget, row: &StoredMessage) -> bool {
        row.run_id.is_none()
            && row.created_at >= target.reported_at
            && self.message(target).is_ok_and(|m| m == row.message)
    }
}

/// The private observation linked to the original request and approved arguments.
/// A caller still sees the original outcome as unknown.
#[derive(Debug)]
#[non_exhaustive]
pub struct VerifiedToolObservation {
    /// The approved attempt.
    pub target: RetryTarget,
    /// The separately recorded observation.
    pub observation: ToolObservation,
    /// The position of the observation in the task journal.
    pub result_seq: u64,
    /// Stable pointer to this request, observation and position.
    pub revision: String,
}

impl VerifiedToolObservation {
    /// Resolve only the exact server record that closed the retry.
    #[doc(hidden)]
    #[must_use]
    pub fn from_message(
        target: RetryTarget,
        call: &ToolCallRecord,
        row: &StoredMessage,
    ) -> Option<Self> {
        let observation = ToolObservation::new(
            row.metadata.get(META)?.get("revision")?.as_str()?,
            row.content.strip_prefix(NOTICE)?,
        )
        .ok()?;
        if call.status != ToolCallStatus::Unknown
            || call.result_seq != Some(row.seq)
            || call.finished_at != Some(row.created_at)
            || row.seq <= call.message_seq
            || !observation.matches(&target, row)
        {
            return None;
        }
        let bytes = serde_json::to_vec(&(
            META,
            &target.revision,
            &observation.revision,
            &observation.content,
            row.seq,
            row.created_at.unix_timestamp_nanos(),
        ))
        .ok()?;
        Some(Self {
            target,
            observation,
            result_seq: row.seq,
            revision: hex::encode(Sha256::digest(bytes)),
        })
    }
}
