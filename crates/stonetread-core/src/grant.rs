//! Remembered approvals (api.md "권한"; permissions.md "승인을 기억한다"; storage.md "기억한
//! 승인").
//!
//! A remembered approval matches the agent, key, connection (including owner), fixed
//! destination, requester (or anyone), and thread (or every thread).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::UtcDateTime;

use crate::error::{Error, Result};
use crate::id::{AgentKey, Author, ExecutionScope, GrantId, MAX_ID_LEN, QuestionId, ThreadId};
use crate::limits::check_duration;

mod resource;

/// Checks a grant key. Application keys are 1 to 128 printable ASCII characters
/// without spaces. The runtime also accepts the opaque, versioned keys of
/// [resource offers](crate::RememberOffer::for_resource).
pub fn check_grant_key(key: &str) -> Result<()> {
    if crate::limits::is_key(key, MAX_ID_LEN) || resource::lifetime(key).is_some() {
        Ok(())
    } else {
        let shown: String = key.chars().take(64).collect();
        Err(Error::invalid_argument(format!(
            "grant key `{shown}` must be 1 to 128 printable ASCII characters without spaces"
        )))
    }
}

/// A remembered approval (`st_grants`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    /// Its number.
    pub id: GrantId,
    /// The agent it holds for.
    pub agent: AgentKey,
    /// The stable assignee. Unassigned grants never apply to a named instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// The key the asking code chose (SQL `grant_key`).
    pub key: String,
    /// The account. `None`: a call without an account (SQL '').
    pub account: Option<String>,
    /// The verified connection owner, independent of who granted access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_owner: Option<Author>,
    /// The fixed destination of this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::ToolTarget>,
    /// Whose requests it covers. `None` with `any_requester`.
    pub requested_by: Option<Author>,
    /// It covers anyone who asks.
    pub any_requester: bool,
    /// The execution scope it holds in. `None`: every scope.
    pub thread: Option<ExecutionScope>,
    /// Who gave it.
    pub granted_by: Author,
    /// The question whose answer made it. `None`: put in without a question, or the
    /// question went with its thread's contents.
    pub question_id: Option<QuestionId>,
    /// When it was made.
    #[serde(with = "crate::timestamp")]
    pub created_at: UtcDateTime,
    /// When it stops matching. `None`: never.
    #[serde(default, with = "crate::timestamp::option")]
    pub expires_at: Option<UtcDateTime>,
    /// When it was revoked. A revoked approval stays and no longer matches.
    #[serde(default, with = "crate::timestamp::option")]
    pub revoked_at: Option<UtcDateTime>,
    /// Who revoked it.
    pub revoked_by: Option<Author>,
}

impl Grant {
    /// The selected connection, excluding any fixed execution destination.
    #[must_use]
    pub fn connection(&self) -> Option<crate::ToolConnection> {
        crate::ToolConnection::from_binding(self.account.as_deref(), self.account_owner.as_ref())
    }
}

/// A remembered approval put in without a question (a settings screen). It must say whose
/// requests it covers and where. Built with its methods; the fields read back what was given.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NewGrant {
    /// The agent it holds for.
    pub agent: AgentKey,
    /// The stable assignee. Unassigned grants never apply to a named instance.
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// The grant key.
    pub key: String,
    /// The account, if any.
    pub account: Option<String>,
    /// The verified connection owner, independent of who granted access.
    pub account_owner: Option<Author>,
    /// The fixed destination of this grant.
    pub target: Option<crate::ToolTarget>,
    /// Whose requests it covers, unless it covers anyone.
    pub requested_by: Option<Author>,
    /// It covers anyone who asks.
    pub any_requester: bool,
    /// The named conversation it holds in, unless it holds in every thread.
    pub thread: Option<ThreadId>,
    /// It holds in every thread of the agent.
    pub every_thread: bool,
    /// Who gives it.
    pub granted_by: Option<Author>,
    /// How long it lives. `None`: no end. The store computes the expiry (T2).
    pub expires_in: Option<Duration>,
}

impl NewGrant {
    /// Restrict this grant to a host-selected assignee.
    #[must_use]
    pub fn agent_instance(mut self, id: impl Into<crate::AgentInstanceId>) -> Self {
        self.agent_instance = Some(id.into());
        self
    }

    /// A remembered approval of `key` for `agent`.
    pub fn new(agent: impl Into<AgentKey>, key: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            agent_instance: None,
            key: key.into(),
            account: None,
            account_owner: None,
            target: None,
            requested_by: None,
            any_requester: false,
            thread: None,
            every_thread: false,
            granted_by: None,
            expires_in: None,
        }
    }

    /// For a connection that has no owner. If the tool has a registered
    /// owner, use [`Self::with_connection`] even when that owner grants access.
    #[must_use]
    pub fn account(mut self, account: impl Into<String>) -> Self {
        let account = account.into();
        // G1 uses the empty string for a grant without a connection.
        self.account = (!account.is_empty()).then_some(account);
        self.account_owner = None;
        self
    }

    /// For one connection and its owner.
    #[must_use]
    pub fn with_connection(mut self, connection: &crate::ToolConnection) -> Self {
        self.account = Some(connection.id().into());
        self.account_owner = connection.owner().cloned();
        self
    }

    /// Pin this grant to a particular execution destination.
    #[must_use]
    pub fn target(mut self, target: &crate::ToolTarget) -> Self {
        self.target = Some(target.clone());
        self
    }

    /// For runs this person asked for.
    #[must_use]
    pub fn requested_by(mut self, author: impl Into<Author>) -> Self {
        self.requested_by = Some(author.into());
        self
    }

    /// For runs anyone asked for.
    #[must_use]
    pub fn any_requester(mut self) -> Self {
        self.any_requester = true;
        self
    }

    /// In this thread.
    #[must_use]
    pub fn thread(mut self, thread: &ThreadId) -> Self {
        self.thread = Some(thread.clone());
        self
    }

    /// In every thread of the agent.
    #[must_use]
    pub fn every_thread(mut self) -> Self {
        self.every_thread = true;
        self
    }

    /// Who gives it.
    #[must_use]
    pub fn granted_by(mut self, author: impl Into<Author>) -> Self {
        self.granted_by = Some(author.into());
        self
    }

    /// How long it lives; `put_grant` stores `expires_at = now + expires_in` (T2).
    #[must_use]
    pub fn expires_in(mut self, d: Duration) -> Self {
        self.expires_in = Some(d);
        self
    }

    /// `INVALID_ARGUMENT` unless exactly one of `requested_by` and `any_requester`, exactly one
    /// of `thread` and `every_thread`, and `granted_by` were given (storage.md "앱이 넣는 행도
    /// 누구와 어디를 밝힌다"), the key passes [`check_grant_key`], the account passes
    /// [`crate::limits::check_toolset_account`] (at most 255 characters) and `expires_in`
    /// passes [`check_duration`]. `INVALID_ID` for a bad agent
    /// key, requester, granter or thread id.
    pub fn validate(&self) -> Result<()> {
        if self.requested_by.is_some() == self.any_requester {
            return Err(Error::invalid_argument(
                "a remembered approval must say whose requests it covers: `.requested_by(author)` or `.any_requester()`, not both",
            ));
        }
        if self.thread.is_some() == self.every_thread {
            return Err(Error::invalid_argument(
                "a remembered approval must say where it holds: `.thread(&thread)` or `.every_thread()`, not both",
            ));
        }
        let Some(granter) = &self.granted_by else {
            return Err(Error::invalid_argument(
                "a remembered approval must say who gives it: `.granted_by(author)`",
            ));
        };
        check_grant_key(&self.key)?;
        if resource::lifetime(&self.key).is_some() {
            return Err(Error::invalid_argument(
                "a resource grant requires an answer to its approval question",
            ));
        }
        if let Some(owner) = &self.account_owner {
            owner.validate()?;
        }
        if let Some(account) = &self.account {
            crate::limits::check_toolset_account(account)?;
        }
        if let Some(expires_in) = self.expires_in {
            check_duration("a remembered approval's lifetime", expires_in)?;
        }
        self.agent.validate()?;
        granter.validate()?;
        if let Some(requester) = &self.requested_by {
            requester.validate()?;
        }
        if let Some(id) = &self.agent_instance {
            id.validate()?;
        }
        if let Some(thread) = &self.thread {
            thread.validate()?;
        }
        Ok(())
    }
}

/// Which remembered approvals to read. By default, the store returns
/// unrevoked approvals whose expiry is still in the future or unset.
/// [`include_revoked`](Self::include_revoked) also returns historical rows.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct GrantQuery {
    /// Those this person gave. `None`: anyone's.
    pub granted_by: Option<Author>,
    /// Those of this agent. `None`: any.
    pub agent: Option<AgentKey>,
    /// Only grants bound to this host-assigned instance.
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// Those that hold in this named conversation only. `None`: any.
    pub thread: Option<ThreadId>,
    /// Include both revoked and expired approvals.
    pub include_revoked: bool,
}

impl GrantQuery {
    /// Restrict this grant to a host-selected assignee.
    #[must_use]
    pub fn agent_instance(mut self, id: impl Into<crate::AgentInstanceId>) -> Self {
        self.agent_instance = Some(id.into());
        self
    }

    /// Every live remembered approval.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Those this person gave.
    #[must_use]
    pub fn granted_by(mut self, author: impl Into<Author>) -> Self {
        self.granted_by = Some(author.into());
        self
    }

    /// Those of this agent.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// Those that hold in this thread only.
    #[must_use]
    pub fn thread(mut self, thread: &ThreadId) -> Self {
        self.thread = Some(thread.clone());
        self
    }

    /// Include both revoked and expired approvals.
    #[must_use]
    pub fn include_revoked(mut self) -> Self {
        self.include_revoked = true;
        self
    }

    /// Checks any supplied granter, agent, and conversation identifiers.
    pub fn validate(&self) -> Result<()> {
        if let Some(by) = &self.granted_by {
            by.validate()?;
        }
        if let Some(agent) = &self.agent {
            agent.validate()?;
        }
        if let Some(id) = &self.agent_instance {
            id.validate()?;
        }
        if let Some(thread) = &self.thread {
            thread.validate()?;
        }
        Ok(())
    }
}

/// What the engine asks for before it opens an approval question.
#[derive(Debug, Clone, PartialEq)]
pub struct GrantLookup {
    /// The asking agent.
    pub agent: AgentKey,
    /// The stable assignee. Unassigned grants never apply to a named instance.
    pub agent_instance: Option<crate::AgentInstanceId>,
    /// The key the gate offered.
    pub key: String,
    /// The call's account. `None`: a call without one.
    pub account: Option<String>,
    /// The verified connection owner, independent of who granted access.
    pub account_owner: Option<Author>,
    /// The fixed destination of this grant.
    pub target: Option<crate::ToolTarget>,
    /// Who asked for the run. `None`: a run nobody asked for, which matches only approvals
    /// for anyone.
    pub requested_by: Option<Author>,
    /// The thread.
    pub scope: ExecutionScope,
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorCode;

    use super::*;

    fn refused(grant: &NewGrant) -> ErrorCode {
        grant.validate().unwrap_err().code()
    }

    #[test]
    fn a_new_grant_must_say_whose_and_where() {
        let thread = ThreadId::from("t-1");
        let base = || NewGrant::new("assistant", "github.push").granted_by("user:1");
        assert_eq!(refused(&base().thread(&thread)), ErrorCode::InvalidArgument);
        assert_eq!(
            refused(&base().requested_by("user:1")),
            ErrorCode::InvalidArgument
        );
        base()
            .requested_by("user:1")
            .thread(&thread)
            .validate()
            .unwrap();
        base().any_requester().every_thread().validate().unwrap();
    }

    #[test]
    fn saying_both_of_a_pair_is_refused() {
        let thread = ThreadId::from("t-1");
        let base = || NewGrant::new("assistant", "github.push").granted_by("user:1");
        assert_eq!(
            refused(
                &base()
                    .requested_by("user:1")
                    .any_requester()
                    .thread(&thread)
            ),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(&base().requested_by("user:1").thread(&thread).every_thread()),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_grant_key_follows_the_id_rule() {
        for good in ["github.push", "github.push:acme/site", &"k".repeat(128)] {
            check_grant_key(good).unwrap();
        }
        for bad in ["", "has space", "notion.page:회의록", &"k".repeat(129)] {
            assert_eq!(
                check_grant_key(bad).unwrap_err().code(),
                ErrorCode::InvalidArgument,
                "{bad:?}"
            );
        }
        let grant = NewGrant::new("assistant", "notion.page:회의록")
            .any_requester()
            .every_thread()
            .granted_by("user:1");
        assert_eq!(refused(&grant), ErrorCode::InvalidArgument);
    }

    #[test]
    fn a_new_grant_checks_its_account_and_ids() {
        let base = || {
            NewGrant::new("assistant", "notion.write")
                .any_requester()
                .every_thread()
                .granted_by("user:1")
        };
        base().account("a".repeat(255)).validate().unwrap();
        assert_eq!(
            refused(&base().account("a".repeat(256))),
            ErrorCode::InvalidArgument
        );
        let bad_agent = NewGrant::new("조수", "notion.write")
            .any_requester()
            .every_thread()
            .granted_by("user:1");
        assert_eq!(refused(&bad_agent), ErrorCode::InvalidId);
        let bad_granter = NewGrant::new("assistant", "notion.write")
            .any_requester()
            .every_thread()
            .granted_by("user 1");
        assert_eq!(refused(&bad_granter), ErrorCode::InvalidId);
        let bad_requester = NewGrant::new("assistant", "notion.write")
            .requested_by("user 1")
            .every_thread()
            .granted_by("user:1");
        assert_eq!(refused(&bad_requester), ErrorCode::InvalidId);
        let bad_thread = NewGrant::new("assistant", "notion.write")
            .any_requester()
            .thread(&ThreadId::from("t 1"))
            .granted_by("user:1");
        assert_eq!(refused(&bad_thread), ErrorCode::InvalidId);
    }

    #[test]
    fn a_new_grant_needs_a_granter() {
        let grant = NewGrant::new("assistant", "github.push")
            .any_requester()
            .every_thread();
        assert_eq!(refused(&grant), ErrorCode::InvalidArgument);
    }

    #[test]
    fn a_new_grant_reads_back_what_it_was_given() {
        let thread = ThreadId::from("t-1");
        let day = Duration::from_hours(24);
        let grant = NewGrant::new("assistant", "notion.write")
            .account("jiyoung@example.com")
            .requested_by(Author::user("jiyoung"))
            .thread(&thread)
            .granted_by("user:jiyoung")
            .expires_in(day);
        assert_eq!(grant.agent, AgentKey::from("assistant"));
        assert_eq!(grant.key, "notion.write");
        assert_eq!(grant.account.as_deref(), Some("jiyoung@example.com"));
        assert_eq!(grant.requested_by, Some(Author::user("jiyoung")));
        assert!(!grant.any_requester);
        assert_eq!(grant.thread, Some(thread));
        assert!(!grant.every_thread);
        assert_eq!(grant.granted_by, Some(Author::user("jiyoung")));
        assert_eq!(grant.expires_in, Some(day));
        assert_eq!(NewGrant::new("assistant", "k").expires_in, None);
    }

    #[test]
    fn a_grant_query_keeps_its_filters() {
        let thread = ThreadId::from("t-1");
        let query = GrantQuery::new()
            .granted_by("user:1")
            .agent("assistant")
            .thread(&thread)
            .include_revoked();
        assert_eq!(query.granted_by, Some(Author::user("1")));
        assert_eq!(query.agent, Some(AgentKey::from("assistant")));
        assert_eq!(query.thread, Some(thread));
        assert!(query.include_revoked);
        assert!(!GrantQuery::new().include_revoked);
    }
}
