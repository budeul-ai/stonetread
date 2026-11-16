//! Remembered approvals (storage.md "기억한 승인"; G1 to G5).

use chrono::{DateTime, Utc};
use stonetread_core::{
    Author, Error, ErrorCode, Grant, GrantId, GrantLookup, GrantQuery, NewGrant, Result,
};

use super::state::{GrantPut, World, id_only, later};

/// G1, G2: a live row that matches the five things; this thread before every thread, then
/// this requester before anyone.
pub(super) fn find_grant(world: &World, now: DateTime<Utc>, lookup: &GrantLookup) -> Option<Grant> {
    let account = lookup.account.as_deref().unwrap_or_default();
    let requester = lookup.requested_by.as_ref().map(Author::id);
    world
        .grants
        .iter()
        .filter(|row| row.is_live(now))
        .map(|row| &row.grant)
        .filter(|grant| {
            grant.agent == lookup.agent
                && grant.key == lookup.key
                && grant.account.as_deref().unwrap_or_default() == account
                && (grant.any_requester || grant.requested_by.as_ref().map(Author::id) == requester)
                && grant
                    .thread
                    .as_ref()
                    .is_none_or(|thread| *thread == lookup.thread_id)
        })
        .max_by_key(|grant| (grant.thread.is_some(), !grant.any_requester))
        .cloned()
}

pub(super) fn grants(world: &World, query: &GrantQuery) -> Vec<Grant> {
    world
        .grants
        .iter()
        .map(|row| &row.grant)
        .filter(|grant| {
            (query.include_revoked || grant.revoked_at.is_none())
                && query
                    .granted_by
                    .as_ref()
                    .is_none_or(|by| grant.granted_by == *by)
                && query
                    .agent
                    .as_ref()
                    .is_none_or(|agent| grant.agent == *agent)
                && query
                    .thread
                    .as_ref()
                    .is_none_or(|thread| grant.thread.as_ref() == Some(thread))
        })
        .cloned()
        .collect()
}

/// G3, G4.
pub(super) fn put_grant(world: &mut World, now: DateTime<Utc>, grant: &NewGrant) -> Result<Grant> {
    grant.validate()?;
    let Some(granted_by) = grant.granted_by.as_ref() else {
        return Err(Error::invalid_argument(
            "a remembered approval must say who gives it",
        ));
    };
    // G4: an unknown thread, or a deleted one; an archived thread may take a grant.
    if let Some(thread) = &grant.thread {
        let Some(state) = world.threads.get(thread) else {
            return Err(Error::thread_not_found(thread));
        };
        if state.rows.thread.deleted_at.is_some() {
            return Err(Error::new(
                ErrorCode::ThreadDeleted,
                format!("thread `{thread}` is deleted"),
            ));
        }
    }
    let put = GrantPut {
        agent: grant.agent.clone(),
        key: grant.key.clone(),
        account: grant.account.clone().unwrap_or_default(),
        requested_by: grant.requested_by.as_ref().map(id_only),
        thread: grant.thread.clone(),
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
    now: DateTime<Utc>,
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
