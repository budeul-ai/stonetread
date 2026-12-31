//! Remembered approvals (storage.md "기억한 승인"; G1 to G5).

use stonetread_core::{
    AgentKey, Author, Error, ErrorCode, ExecutionScope, Grant, GrantId, GrantLookup, GrantQuery,
    NewGrant, Result,
};
use time::UtcDateTime;

use super::state::{GrantPut, World, id_only};
use crate::rules::later;

/// G1, G2: a live row that matches the five things; this thread before every thread, then
/// this requester before anyone.
pub(super) fn find_grant(world: &World, now: UtcDateTime, lookup: &GrantLookup) -> Option<Grant> {
    let account = lookup.account.as_deref().unwrap_or_default();
    let requester = lookup.requested_by.as_ref().map(Author::id);
    world
        .grants
        .iter()
        .filter(|row| row.is_live(now))
        .map(|row| &row.grant)
        .filter(|grant| {
            grant.agent == lookup.agent
                && grant.agent_instance == lookup.agent_instance
                && grant.key == lookup.key
                && grant.account.as_deref().unwrap_or_default() == account
                && grant.account_owner == lookup.account_owner
                && grant.target == lookup.target
                && (grant.any_requester || grant.requested_by.as_ref().map(Author::id) == requester)
                && grant
                    .thread
                    .as_ref()
                    .is_none_or(|thread| *thread == lookup.scope)
        })
        .max_by_key(|grant| (grant.thread.is_some(), !grant.any_requester))
        .cloned()
}

pub(super) fn grant_approver(
    world: &World,
    scope: &ExecutionScope,
    agent: &AgentKey,
    grant_id: GrantId,
) -> Option<Author> {
    world
        .grants
        .iter()
        .map(|row| &row.grant)
        .find(|grant| {
            grant.id == grant_id
                && grant.agent == *agent
                && grant.thread.as_ref().is_none_or(|bound| bound == scope)
        })
        .map(|grant| grant.granted_by.clone())
}

pub(super) fn grants(world: &World, now: UtcDateTime, query: &GrantQuery) -> Vec<Grant> {
    world
        .grants
        .iter()
        .filter(|row| query.include_revoked || row.is_live(now))
        .map(|row| &row.grant)
        .filter(|grant| {
            grant
                .thread
                .as_ref()
                .is_none_or(|thread| thread.standalone_root().is_none())
                && query
                    .granted_by
                    .as_ref()
                    .is_none_or(|by| grant.granted_by == *by)
                && query
                    .agent
                    .as_ref()
                    .is_none_or(|agent| grant.agent == *agent)
                && query
                    .agent_instance
                    .as_ref()
                    .is_none_or(|id| grant.agent_instance.as_ref() == Some(id))
                && query.thread.as_ref().is_none_or(|thread| {
                    grant
                        .thread
                        .as_ref()
                        .and_then(ExecutionScope::conversation_id)
                        == Some(thread)
                })
        })
        .cloned()
        .collect()
}

/// G3, G4.
pub(super) fn put_grant(world: &mut World, now: UtcDateTime, grant: &NewGrant) -> Result<Grant> {
    grant.validate()?;
    let Some(granted_by) = grant.granted_by.as_ref() else {
        return Err(Error::invalid_argument(
            "a remembered approval must say who gives it",
        ));
    };
    // G4: an unknown thread, or a deleted one; an archived thread may take a grant.
    let scope = grant.thread.as_ref().map(ExecutionScope::from);
    if let Some(scope) = &scope {
        let Some(data) = world.scopes.get(scope) else {
            return Err(Error::thread_not_found(scope));
        };
        if data.rows.deleted_at.is_some() {
            return Err(Error::new(
                ErrorCode::ThreadDeleted,
                format!("thread `{scope}` is deleted"),
            ));
        }
    }
    let put = GrantPut {
        agent: grant.agent.clone(),
        agent_instance: grant.agent_instance.clone(),
        key: grant.key.clone(),
        account: grant.account.clone().unwrap_or_default(),
        account_owner: grant.account_owner.as_ref().map(id_only),
        target: grant.target.clone(),
        requested_by: grant.requested_by.as_ref().map(id_only),
        thread: scope,
        granted_by: id_only(granted_by),
        question: None,
        // T2: the caller gives the duration; the store computes the time.
        expires_at: grant.expires_in.map(|expires_in| later(now, expires_in)),
    };
    Ok(world.put_grant(now, put))
}

/// G5: once; the row stays.
pub(super) fn revoke_grant(
    world: &mut World,
    now: UtcDateTime,
    grant_id: GrantId,
    by: &Author,
) -> bool {
    let Some(row) = world
        .grants
        .iter_mut()
        .find(|row| row.grant.id == grant_id && row.grant.revoked_at.is_none())
    else {
        return false;
    };
    row.grant.revoked_at = Some(now);
    row.grant.revoked_by = Some(id_only(by));
    true
}
