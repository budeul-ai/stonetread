//! One entry per call, including calls that never reached the tool body.

use crate::body::StoreReads;
use serde::{Deserialize, Serialize};
use stonetread_core::{
    Author, CallOrigin, ExecutionScope, MessageQuery, QuestionId, QuestionKind, QuestionQuery,
    Result, Role, RunId, RunRef, TeamLink, ToolCallId, ToolCallQuery, ToolCallRecord,
    ToolCallStatus, ToolEffect,
};

use super::{TaskHandle, Team, decode, invalid, load, root_of};
use crate::{RunToolOutcome, ToolDispatch, VerifiedToolResult};
use stonetread_core::store::TaskJournal;

/// Why a tool call did not succeed. A missing reason is also valid for old records.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcomeReason {
    UserRejected,
    QuestionExpired,
    QuestionsDisabled,
    NoApprover,
    QuestionLimit,
    InsufficientTime,
    PolicyDenied,
    RecheckFailed,
    Cancelled,
    ToolFailed,
    /// The tool might already have taken effect. This also applies while a
    /// retry or an observation is pending, and after a retry is declined.
    ResultUnknown,
}

impl ToolOutcomeReason {
    pub(crate) const METADATA: &str = "stonetread.tool_outcome_reason";

    /// Stable spelling for bindings and result message metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserRejected => "user_rejected",
            Self::QuestionExpired => "question_expired",
            Self::QuestionsDisabled => "questions_disabled",
            Self::NoApprover => "no_approver",
            Self::QuestionLimit => "question_limit",
            Self::InsufficientTime => "insufficient_time",
            Self::PolicyDenied => "policy_denied",
            Self::RecheckFailed => "recheck_failed",
            Self::Cancelled => "cancelled",
            Self::ToolFailed => "tool_failed",
            Self::ResultUnknown => "result_unknown",
        }
    }
}

/// Latest known state of a call in an independent task. The `run_id` identifies
/// the original turn, even if a later run executed the call after an approval.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskToolOutcome {
    pub origin: CallOrigin,
    pub run_id: RunId,
    pub tool_call_id: ToolCallId,
    pub tool: String,
    /// The host declaration on the original turn. Independent of success.
    #[serde(default)]
    pub effect: ToolEffect,
    /// Verified toolset membership from that turn's listing, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset: Option<String>,
    pub status: ToolCallStatus,
    pub reason: Option<ToolOutcomeReason>,
}

impl TaskHandle {
    pub(super) async fn outcome_team(&self, by: &Author) -> Result<Team> {
        by.validate()?;
        let record = load(&self.inner, root_of(&self.id)).await?;
        let team = decode(&record)?;
        if record.thread != self.thread || team.by != *by || !team.jobs.contains_key(&self.id) {
            return Err(invalid("unknown task"));
        }
        Ok(team)
    }

    /// Recheck an entry from this handle's tool outcomes before reading its
    /// private arguments and committed reply. The entry is only a selector.
    /// The application must authenticate the requester and authorize access
    /// to the current conversation, tool and resource first.
    pub async fn tool_result(
        &self,
        by: &Author,
        outcome: &TaskToolOutcome,
    ) -> Result<Option<VerifiedToolResult>> {
        let Some(link) = self.outcome_link(by, outcome).await? else {
            return Ok(None);
        };
        if outcome.status != ToolCallStatus::Succeeded || outcome.reason.is_some() {
            return Ok(None);
        }
        crate::handle::task_result(&self.inner.reads(), &link, by, outcome).await
    }

    /// Inspect a server-side dispatch, even when its reply was lost. Use a
    /// fresh entry from [`Self::tool_outcomes`]. Authenticate the requester and
    /// authorize the private read in the host before calling this method.
    ///
    /// Only a checked, unstarted call returns `Ok(None)`. A stale selector,
    /// different owner, unrelated task or unverifiable record is an error.
    /// Neither case authorizes a retry. This is a point-in-time read, not a
    /// reservation against concurrent calls or proof of an external effect.
    pub async fn tool_dispatch(
        &self,
        by: &Author,
        outcome: &TaskToolOutcome,
    ) -> Result<Option<ToolDispatch>> {
        let link = self
            .outcome_link(by, outcome)
            .await?
            .ok_or_else(|| invalid("unknown task tool call"))?;
        let store = &self.inner.reads();
        let result = crate::handle::task_dispatch(store, &link, by, outcome).await;
        store.ensure_thread(&self.thread).await?;
        result
    }

    async fn outcome_link(
        &self,
        by: &Author,
        outcome: &TaskToolOutcome,
    ) -> Result<Option<TeamLink>> {
        let team = self.outcome_team(by).await?;
        let Some(id) = outcome.origin.task.as_deref() else {
            return Ok(None);
        };
        let Some(job) = team.jobs.get(id) else {
            return Ok(None);
        };
        if team.call_origin(&self.thread, id)? != outcome.origin {
            return Ok(None);
        }
        // A handle for one child cannot select its parent or a sibling, even
        // when both share an agent key or a private execution journal.
        let mut parent = &job.view;
        while parent.id != self.id {
            let Some(key) = &parent.parent_id else {
                return Ok(None);
            };
            parent = &team.job(key)?.view;
        }
        Ok(Some(TeamLink {
            thread: self.thread.clone(),
            root: job.view.root_id.clone(),
            task: id.to_owned(),
            instance: job.view.instance_id.clone(),
        }))
    }

    /// Read this requester's task and descendants in call creation order.
    /// The caller authenticates `by` and checks access to the conversation.
    /// Arguments, output, account details and free-form reasons stay private.
    pub async fn tool_outcomes(&self, by: &Author) -> Result<Vec<TaskToolOutcome>> {
        let team = self.outcome_team(by).await?;
        let store = &self.inner.reads();
        store.ensure_thread(&self.thread).await?;
        // Purging a journal during the read can look like an unknown task.
        // Check the retained tombstone before returning either answer.
        let result = self.read_outcomes(&team, by).await;
        store.ensure_thread(&self.thread).await?;
        result
    }

    /// Read every recorded call and available proof for this task and its
    /// descendants. Authenticate the requester and authorize these private
    /// reads first. A failed, pending or unverifiable reply has no proof.
    /// The caller must still check task completion and current access.
    pub async fn tool_results(
        &self,
        by: &Author,
    ) -> Result<Vec<(RunToolOutcome, Option<VerifiedToolResult>)>> {
        let team = self.outcome_team(by).await?;
        let store = &self.inner.reads();
        store.ensure_thread(&self.thread).await?;
        let result = self.read_results(&team, by).await;
        store.ensure_thread(&self.thread).await?;
        result
    }

    async fn read_results(
        &self,
        team: &Team,
        by: &Author,
    ) -> Result<Vec<(RunToolOutcome, Option<VerifiedToolResult>)>> {
        let store = &self.inner.reads();
        let mut rows = Vec::new();
        for (link, journal) in self.journals(team, by).await? {
            let job = team.job(&link.task)?;
            if job.view.status == super::TaskStatus::Completed
                && !journal.run_ids.contains(&job.run)
            {
                return Err(invalid("incomplete task journal"));
            }
            let mut runs = Vec::new();
            for id in journal.run_ids {
                let run = RunRef::standalone_child(&link.instance, id);
                let row = crate::visibility::load_record(store, &run)
                    .await?
                    .filter(|r| {
                        r.request.team.as_ref() == Some(&link)
                            && r.requested_by.as_ref() == Some(by)
                            && r.agent.as_str() == job.view.agent
                            && r.request.agent_instance == job.view.agent_instance
                    })
                    .ok_or_else(|| invalid("unknown task turn"))?;
                runs.push(row);
            }
            crate::handle::read_batch(store, &runs, &mut rows).await?;
        }
        Ok(crate::handle::ordered(rows))
    }

    async fn journals(&self, team: &Team, by: &Author) -> Result<Vec<(TeamLink, TaskJournal)>> {
        let store = &self.inner.reads();
        let mut journals = Vec::new();
        let mut pending = vec![self.id.clone()];
        while let Some(id) = pending.pop() {
            // An instance may be reused. Only query the turns the store linked
            // to this requester, thread, task and private execution scope.
            let view = &team.job(&id)?.view;
            if journals.len() >= team.jobs.len()
                || view.id != id
                || view.root_id != root_of(&self.id)
            {
                return Err(invalid("invalid task lineage"));
            }
            let journal = store
                .task_journal(&self.thread, &id, by)
                .await?
                .filter(|j| j.instance_id == view.instance_id)
                .ok_or_else(|| invalid("unknown task"))?;
            pending.extend(team.children(&id));
            journals.push((
                TeamLink {
                    thread: self.thread.clone(),
                    root: view.root_id.clone(),
                    task: id,
                    instance: view.instance_id.clone(),
                },
                journal,
            ));
        }
        Ok(journals)
    }

    async fn read_outcomes(&self, team: &Team, by: &Author) -> Result<Vec<TaskToolOutcome>> {
        let store = &self.inner.reads();
        let mut entries = Vec::new();
        for (link, journal) in self.journals(team, by).await? {
            let scope = ExecutionScope::standalone(&RunId::from(journal.instance_id));
            let origin = team.call_origin(&self.thread, &link.task)?;
            for run in journal.run_ids {
                let query = ToolCallQuery::new(&scope).run(&run);
                let calls = store.tool_calls(&query).await?;
                if calls.is_empty() {
                    continue;
                }
                let snapshot = store
                    .run(&RunRef::new(&scope, &run))
                    .await?
                    .and_then(|r| r.agent_snapshot);
                for call in calls {
                    let reason = reason_for(store, &call).await?;
                    let (effect, toolset) = snapshot
                        .as_ref()
                        .map_or_default(|s| s.tool_declaration(&call.name, call.runs_on));
                    entries.push((
                        call.created_at,
                        TaskToolOutcome {
                            origin: origin.clone(),
                            run_id: call.run_id,
                            tool_call_id: call.tool_call_id,
                            tool: call.name,
                            effect,
                            toolset: toolset.map(str::to_owned),
                            status: call.status,
                            reason,
                        },
                    ));
                }
            }
        }
        entries.sort_unstable_by(|(ta, a), (tb, b)| {
            (ta, &a.run_id, &a.tool_call_id).cmp(&(tb, &b.run_id, &b.tool_call_id))
        });
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }
}

pub(crate) async fn reason_for(
    store: &StoreReads,
    call: &ToolCallRecord,
) -> Result<Option<ToolOutcomeReason>> {
    use ToolCallStatus::{
        Approved, AwaitingApproval, Cancelled, Denied, Expired, Failed, Rejected, Unknown,
    };
    use ToolOutcomeReason as Why;
    let started = call.started_at.is_some();
    // An initial approval has no start. A retry decision cannot settle the
    // first attempt, even while a worker is picking up an approved retry.
    let reason = match call.status {
        Unknown => Some(Why::ResultUnknown),
        AwaitingApproval | Approved | Expired | Rejected if started => Some(Why::ResultUnknown),
        Rejected => Some(Why::UserRejected),
        Expired => Some(Why::QuestionExpired),
        Cancelled if started && call.retries == 0 => {
            // Stopping a task closes even a pending retry as Cancelled. A
            // tool can also report its own cancellation, so check which it was.
            let query = QuestionQuery::new(&call.scope)
                .ids([QuestionId::retry_of(&call.tool_call_id)])
                .tool_call(&call.tool_call_id)
                .kind(QuestionKind::Retry);
            Some(if store.questions(&query).await?.is_empty() {
                Why::Cancelled
            } else {
                Why::ResultUnknown
            })
        }
        Cancelled => Some(Why::Cancelled),
        Failed if started => Some(Why::ToolFailed),
        // The policy transaction closes the call before the continuation
        // writes its result. Even a failed continuation cannot undo it.
        Denied if call.result_seq.is_none() => {
            let query = QuestionQuery::new(&call.scope)
                .ids([QuestionId::for_call(&call.tool_call_id)])
                .kind(QuestionKind::Approval);
            store
                .questions(&query)
                .await?
                .iter()
                .any(|q| stonetread_core::store::approval_withdrawn(q, call))
                .then_some(Why::PolicyDenied)
        }
        Denied | Failed => {
            // A recheck can fail in a different run. The store points to the
            // exact result message. Do not infer the reason from the model text.
            let Some(seq) = call.result_seq else {
                return Ok(None);
            };
            let query = MessageQuery::new(&call.scope)
                .after_seq(seq.saturating_sub(1))
                .through_seq(seq)
                .roles([Role::Tool]);
            store
                .messages(&query)
                .await?
                .iter()
                .find(|m| m.seq == seq && m.tool_call_id.as_ref() == Some(&call.tool_call_id))
                .and_then(|m| m.metadata.get(Why::METADATA))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
        }
        _ => None,
    };
    Ok(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonetread_core::RunsOn;
    use stonetread_store::MemoryStore;
    use time::UtcDateTime;

    #[tokio::test]
    async fn historical_denials_and_expired_retries_are_not_inferred_from_text() {
        let store = StoreReads::new(std::sync::Arc::new(MemoryStore::new()));
        let now = UtcDateTime::now();
        let mut call = ToolCallRecord {
            scope: "work".into(),
            tool_call_id: "first".into(),
            run_id: "run".into(),
            message_seq: 1,
            ordinal: 0,
            name: "send".to_owned(),
            arguments: "{}".to_owned(),
            runs_on: RunsOn::Server,
            account: None,
            account_owner: None,
            target: None,
            status: ToolCallStatus::Denied,
            retries: 0,
            allowed_by: None,
            grant_id: None,
            result_seq: None,
            error: Some("questions_disabled".to_owned()),
            created_at: now,
            started_at: None,
            finished_at: Some(now),
        };
        assert_eq!(reason_for(&store, &call).await.expect("old record"), None);
        for status in [ToolCallStatus::AwaitingApproval, ToolCallStatus::Approved] {
            call.status = status;
            assert_eq!(
                reason_for(&store, &call).await.expect("first approval"),
                None
            );
        }
        call.started_at = Some(now);
        for status in [
            ToolCallStatus::AwaitingApproval,
            ToolCallStatus::Approved,
            ToolCallStatus::Rejected,
            ToolCallStatus::Expired,
            ToolCallStatus::Unknown,
        ] {
            call.status = status;
            assert_eq!(
                reason_for(&store, &call).await.expect("retry"),
                Some(ToolOutcomeReason::ResultUnknown)
            );
        }
    }
}
