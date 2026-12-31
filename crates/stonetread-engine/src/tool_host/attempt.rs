//! A tool may inspect only its own live dispatch. The run executing an
//! approved call can differ from the run that originally proposed it.

use super::Host;
use crate::tools::parse_arguments;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use stonetread_core::{
    AllowedBy, Author, GrantId, RunId, RunRecord, RunRef, RunStatus, RunsOn, ToolAdmission,
    ToolCallId, ToolCallQuery, ToolCallRecord, ToolCallStatus, ToolContext, ToolError, ToolResult,
    split_toolset_tool,
};

#[derive(Clone)]
pub(crate) struct Binding {
    pub(crate) attempt: u32,
    pub(crate) id: ToolCallId,
    pub(crate) name: String,
    pub(crate) arguments: Arc<String>,
    pub(crate) runs_on: RunsOn,
    pub(crate) retries: u8,
    pub(crate) account: Option<String>,
    pub(crate) target: Option<stonetread_core::ToolTarget>,
    pub(crate) owner: Option<Author>,
}

fn unavailable() -> ToolError {
    ToolError::new("the running tool attempt could not be verified")
}

impl Binding {
    fn running(&self, call: &ToolCallRecord, host: &Host, grant: Option<GrantId>) -> bool {
        call.scope == host.thread
            && call.tool_call_id == self.id
            && call.name == self.name
            && call.arguments == *self.arguments
            && call.runs_on == self.runs_on
            && call.account == self.account
            && call.account_owner == self.owner
            && call.target == self.target
            && call.status == ToolCallStatus::Running
            && call.retries == self.retries
            && call.allowed_by == Some(host.allowed_by)
            && call.grant_id == grant
            && call.started_at.is_some()
            && call.finished_at.is_none()
            && call.result_seq.is_none()
    }

    // A toolset account label alone does not identify its owner. Read the
    // original declaration for each matching call, never today's resolver.
    fn same_target(&self, run: &RunRecord) -> ToolResult<bool> {
        let snapshot = run
            .agent_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.key == run.agent)
            .ok_or_else(unavailable)?;
        match self.runs_on {
            RunsOn::Server if snapshot.tools.iter().any(|t| t.name == self.name) => Ok(snapshot
                .matches_destination(
                    &self.name,
                    self.runs_on,
                    self.account.as_deref(),
                    self.owner.as_ref(),
                    self.target.as_ref(),
                )),
            RunsOn::Toolset => {
                let (set, member) = split_toolset_tool(&self.name).ok_or_else(unavailable)?;
                let listing = snapshot
                    .toolsets
                    .iter()
                    .find(|s| {
                        s.name == set
                            && !s.unavailable
                            && s.tools.iter().any(|t| t.name() == member)
                    })
                    .ok_or_else(unavailable)?;
                Ok(listing.account == self.account
                    && listing.target == self.target
                    && listing.owner_id.as_deref() == self.owner.as_ref().map(Author::id))
            }
            _ => Err(unavailable()),
        }
    }
}

impl Host {
    pub(super) async fn inspect(
        &self,
        cx: &ToolContext,
        name: &str,
        args: &Value,
        history: bool,
    ) -> ToolResult<(ToolAdmission, Option<bool>)> {
        // Do not hold a strong reference across an await. Even an inspection
        // in another task must lose its binding when the tool body exits.
        let binding = self
            .binding
            .upgrade()
            .as_deref()
            .cloned()
            .ok_or_else(unavailable)?;
        if name != binding.name
            || cx.tool_call_id() != &binding.id
            || cx.scope() != &self.thread
            || cx.agent() != &self.agent
            || cx.run_id() != &self.run
            || cx.requested_by() != self.requested_by.as_ref()
            || !self.signals.may_start_work()
            || parse_arguments(&binding.arguments).as_ref().ok() != Some(args)
        {
            return Err(unavailable());
        }
        let grant = match self.allowed_by {
            AllowedBy::Grant => Some(self.grant.as_ref().ok_or_else(unavailable)?.original.id),
            AllowedBy::Gate | AllowedBy::Approval => None,
        };
        let query = ToolCallQuery::new(&self.thread).ids([&binding.id]);
        let calls = self
            .store
            .tool_calls(&query)
            .await
            .map_err(|_| unavailable())?;
        let [call] = calls.as_slice() else {
            return Err(unavailable());
        };
        if !binding.running(call, self, grant) {
            return Err(unavailable());
        }
        let current = self.turn(cx, &self.run).await?;
        if current.status != RunStatus::Running
            || current.attempt != binding.attempt
            || current.cancel_requested_at.is_some()
            || current.lease_handed_over
            || !binding.same_target(&current)?
        {
            return Err(unavailable());
        }
        let prior = self
            .check_origin(cx, &binding, &current, call, args, history)
            .await?;
        self.store
            .ensure_visible(&current)
            .await
            .map_err(|_| unavailable())?;
        if self.binding.strong_count() == 0 || !self.signals.may_start_work() {
            return Err(unavailable());
        }
        Ok((
            ToolAdmission::new(self.allowed_by, grant, binding.retries),
            prior,
        ))
    }

    async fn turn(&self, cx: &ToolContext, id: &RunId) -> ToolResult<RunRecord> {
        self.store
            .run(&RunRef::new(&self.thread, id))
            .await
            .map_err(|_| unavailable())?
            .filter(|row| {
                row.scope == self.thread
                    && row.run_id == *id
                    && row.agent == self.agent
                    && row.requested_by == self.requested_by
                    && row.request.team.as_ref() == cx.team()
                    && row.request.subagent_parent.as_ref() == cx.subagent_parent()
            })
            .ok_or_else(unavailable)
    }

    async fn task_turns(&self, cx: &ToolContext) -> ToolResult<Option<HashSet<RunId>>> {
        // Event turns need not have a continuation link. A follow-up can
        // reuse the same private scope, so restrict the journal to one task.
        let Some(link) = cx.team() else {
            return Ok(None);
        };
        let by = cx.requested_by().ok_or_else(unavailable)?;
        let journal = self
            .store
            .task_journal(&link.thread, &link.task, by)
            .await
            .map_err(|_| unavailable())?
            .filter(|j| j.instance_id == link.instance && !j.status.is_terminal() && j.unfinished)
            .ok_or_else(unavailable)?;
        let mut ids = HashSet::new();
        for id in journal.run_ids {
            if !ids.insert(id.clone()) {
                return Err(unavailable());
            }
            if id == self.run {
                return Ok(Some(ids));
            }
        }
        Err(unavailable())
    }

    async fn check_origin(
        &self,
        cx: &ToolContext,
        binding: &Binding,
        current: &RunRecord,
        call: &ToolCallRecord,
        args: &Value,
        history: bool,
    ) -> ToolResult<Option<bool>> {
        if !history && call.run_id == self.run {
            return Ok(None);
        }
        let journal = if history {
            self.task_turns(cx).await?
        } else {
            None
        };
        // Verify the original call even for an admission-only check. A turn in between
        // can legitimately have had a different tool table, so only require
        // a declaration on a turn whose call is actually being compared.
        let mut chain = HashMap::from([(self.run.clone(), Some(true))]);
        let mut dispatch = current.request.dispatch_id.clone();
        let mut next = current.continues.clone();
        while let Some(id) = next {
            if !history && chain.contains_key(&call.run_id) {
                break;
            }
            if chain.contains_key(&id) || journal.as_ref().is_some_and(|j| !j.contains(&id)) {
                return Err(unavailable());
            }
            let row = self.turn(cx, &id).await?;
            if row.request.dispatch_id != dispatch {
                // A late reply to a non-blocking question starts an ordinary reader
                // that continues the asking turn outside the completed dispatch.
                // Only its history may cross this edge. The current invocation
                // must already belong to the reader or its own approval carrier.
                if dispatch.is_some() || !chain.contains_key(&call.run_id) || journal.is_some() {
                    return Err(unavailable());
                }
                dispatch = row.request.dispatch_id.clone();
            }
            chain.insert(id, binding.same_target(&row).ok());
            next = row.continues;
        }
        if chain.get(&call.run_id) != Some(&Some(true)) {
            return Err(unavailable());
        }
        if !history {
            return Ok(None);
        }
        let mut query = ToolCallQuery::new(&self.thread)
            .agent(&self.agent)
            .statuses([ToolCallStatus::Unknown]);
        if chain.len() == 1 && journal.as_ref().is_none_or(|j| j.len() == 1) {
            query = query.run(&self.run);
        }
        for row in self
            .store
            .tool_calls(&query)
            .await
            .map_err(|_| unavailable())?
        {
            if row.scope != self.thread
                || row.status != ToolCallStatus::Unknown
                || row.tool_call_id == call.tool_call_id
                || row.runs_on != call.runs_on
                || row.name != call.name
                || row.account != call.account
                || row.account_owner != call.account_owner
                || row.target != call.target
            {
                continue;
            }
            let same_target = if let Some(found) = chain.get(&row.run_id) {
                found.ok_or_else(unavailable)?
            } else if journal.as_ref().is_some_and(|j| j.contains(&row.run_id)) {
                let target = binding.same_target(&self.turn(cx, &row.run_id).await?)?;
                chain.insert(row.run_id, Some(target));
                target
            } else {
                continue;
            };
            if same_target && parse_arguments(&row.arguments).map_err(|_| unavailable())? == *args {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }
}
