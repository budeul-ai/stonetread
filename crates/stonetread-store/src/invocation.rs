//! A host request uses the ordinary standalone reservation and receipt transaction.
//! An admission receipt is immutable. Questions, answers and results live only in
//! their existing journals.
use crate::receipt::Entry;
use stonetread_core::{
    Error, ExecutionScope, NewRun, RequestOutcome, Result, RunId, RunRequested, StoredRunRequest,
    ToolInvocation,
};
use time::UtcDateTime;

pub(crate) const KEY: &str = "i:tool:v1";

pub(crate) fn deadline(
    scope: &ExecutionScope,
    entry: Option<&Entry>,
) -> Result<Option<UtcDateTime>> {
    let Some(root) = scope
        .standalone_root()
        .filter(|r| ToolInvocation::is_root(r))
    else {
        return Ok(None);
    };
    match entry {
        Some(Entry::Invocation { invocation }) if invocation.root_id() == root => {
            Ok(invocation.deadline())
        }
        _ => Err(Error::store("missing tool invocation receipt")),
    }
}

pub(crate) fn clip(end: Option<UtcDateTime>, deadline: Option<UtcDateTime>) -> Option<UtcDateTime> {
    match (end, deadline) {
        (Some(end), Some(limit)) => Some(end.min(limit)),
        (end, limit) => end.or(limit),
    }
}

pub(crate) fn new_run(input: &ToolInvocation) -> NewRun {
    NewRun {
        scope: ExecutionScope::standalone(input.root_id()),
        run_id: input.root_id().clone(),
        run_id_given: true,
        agent: input.agent().clone(),
        requested_by: Some(input.requested_by().clone()),
        messages: Vec::new(),
        request: StoredRunRequest {
            requested_by_name: input.requested_by().display_name().map(str::to_owned),
            ..Default::default()
        },
        starts_after: None,
    }
}

pub(crate) fn read(root: &RunId, entry: Option<&Entry>) -> Result<Option<ToolInvocation>> {
    match entry {
        None => Ok(None),
        Some(Entry::Invocation { invocation }) if invocation.root_id() == root => {
            invocation.validate()?;
            Ok(Some(invocation.as_ref().clone()))
        }
        _ => Err(Error::store("invalid invocation receipt")),
    }
}

/// Called before committing the enclosing transaction. Never attach an
/// invocation to another admission, even with the same agent and author.
pub(crate) fn receipt(
    input: &ToolInvocation,
    record: &RunRequested,
    previous: Option<&Entry>,
    now: UtcDateTime,
) -> Result<Option<Entry>> {
    if record.run.run_id != *input.root_id()
        || record.run.scope.standalone_root() != Some(input.root_id())
    {
        return Err(Error::store("inconsistent invocation reservation"));
    }
    match (record.how, read(input.root_id(), previous)?) {
        (RequestOutcome::Existing, Some(saved)) if saved == *input => Ok(None),
        (RequestOutcome::Queued, None) => {
            if input.deadline().is_some_and(|end| end <= now) {
                return Err(Error::invalid_argument("tool invocation expired"));
            }
            Ok(Some(Entry::Invocation {
                invocation: Box::new(input.clone()),
            }))
        }
        _ => Err(Error::invalid_argument(
            "request key already identifies another tool invocation",
        )),
    }
}
