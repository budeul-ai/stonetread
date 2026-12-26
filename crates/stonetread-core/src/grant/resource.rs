//! Resource offers use the normal thread-grant row and the normal answer transaction.
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::Grant;
use crate::{Author, Error, Remember, RememberOffer, Result, limits};

// The separator is outside the application key alphabet. No pre-existing
// manual or declarative grant can collide with this representation.
const PREFIX: &str = "resource v1:";

pub(super) fn lifetime(key: &str) -> Option<Duration> {
    let (ms, digest) = key.strip_prefix(PREFIX)?.split_once(':')?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let count = ms.parse::<u64>().ok()?;
    let ttl = Duration::from_millis(count);
    (count != 0 && count.to_string() == ms && ttl <= limits::MAX_DURATION).then_some(ttl)
}

impl RememberOffer {
    /// Offer to remember a single action on a versioned resource, for a
    /// limited time in the originating conversation. Supply a stable encoding
    /// of server-verified IDs and policy revisions, never unverified model input.
    /// The resource bytes are not stored. The engine further binds the key to
    /// the actual tool and account owner when preparing the question.
    ///
    /// The action is an ordinary grant key. The resource must not be empty and
    /// the lifetime must be positive, with whole millisecond precision.
    /// The task must separately opt in to resource grants. An answer can only
    /// use [`Remember::Thread`]. A manual grant cannot supply this approval.
    pub fn for_resource(
        action: &str,
        resource: impl AsRef<[u8]>,
        expires_in: Duration,
    ) -> Result<Self> {
        let resource = resource.as_ref();
        if !limits::is_key(action, limits::MAX_ID_LEN) || resource.is_empty() {
            return Err(Error::invalid_argument(
                "a resource offer needs an action key and a nonempty resource",
            ));
        }
        limits::check_duration("a resource offer's lifetime", expires_in)?;
        if expires_in.is_zero() || !expires_in.subsec_nanos().is_multiple_of(1_000_000) {
            return Err(Error::invalid_argument(
                "a resource offer needs a positive whole number of milliseconds",
            ));
        }
        let digest = Sha256::new()
            .chain_update(PREFIX)
            .chain_update(action)
            .chain_update([0])
            .chain_update(resource)
            .finalize();
        let key = format!("{PREFIX}{}:{}", expires_in.as_millis(), hex::encode(digest));
        Ok(Self::new(key).expires_in(expires_in))
    }

    /// Compute the same key the engine puts on a resource question. Use
    /// this for listing or revoking grants, never inside the gate itself.
    /// Pass the complete name (`"docs__get"`), the toolset name (`Some("docs")`),
    /// and the registered account owner (`None` by default). For local tools,
    /// pass the registered name and two `None` values.
    ///
    /// Returns `None` for an ordinary offer or an invalid binding. Match the
    /// agent, account, requester, conversation and approver separately.
    #[must_use]
    pub fn bind_tool(
        &self,
        name: &str,
        toolset: Option<&str>,
        account_owner: Option<&Author>,
    ) -> Option<Self> {
        if !self.valid_resource_terms()
            || name.is_empty()
            || toolset.is_some_and(|set| {
                crate::split_toolset_tool(name).is_none_or(|(prefix, _)| prefix != set)
            })
            || (toolset.is_none() && account_owner.is_some())
        {
            return None;
        }
        let binding =
            serde_json::to_vec(&(&self.key, name, toolset, account_owner.map(Author::id))).ok()?;
        Self::for_resource("tool", binding, self.expires_in?).ok()
    }

    /// Whether this is an offer bound to one action and resource.
    #[must_use]
    pub fn is_resource(&self) -> bool {
        lifetime(&self.key).is_some()
    }

    pub(crate) fn valid_resource_terms(&self) -> bool {
        !self.any_requester
            && self.upto == Remember::Thread
            && self.expires_in.is_some()
            && self.expires_in == lifetime(&self.key)
    }
}

impl Grant {
    /// Whether this row records a person's resource approval. This identifies
    /// its origin, not whether the grant is still live. Execution checks expiry,
    /// revocation, scope and the current gate independently.
    #[must_use]
    pub fn is_resource(&self) -> bool {
        self.question_id.is_some()
            && self.expires_at.is_some()
            && self
                .thread
                .as_ref()
                .is_some_and(|s| s.conversation_id().is_some())
            && !self.any_requester
            && self.requested_by.is_some()
            && lifetime(&self.key).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewGrant, ThreadId, check_grant_key};

    #[test]
    fn bounded_resource_terms_and_key_space() {
        let ttl = Duration::from_secs(60);
        let offer = RememberOffer::for_resource("preview", b"document/1", ttl).unwrap();
        assert!(offer.is_resource());
        assert!(offer.bind_tool("get", Some("docs"), None).is_none());
        assert!(
            offer
                .bind_tool("docs__get", Some("calendar"), None)
                .is_none()
        );
        assert!(
            RememberOffer::new("other")
                .bind_tool("get", None, None)
                .is_none()
        );
        assert!(offer.allows(Remember::Thread));
        assert!(!offer.allows(Remember::Always));
        assert!(!offer.clone().any_requester().allows(Remember::Thread));
        assert!(
            !offer
                .clone()
                .upto(Remember::Always)
                .allows(Remember::Thread)
        );
        assert!(!offer.clone().expires_in(ttl * 2).allows(Remember::Thread));
        assert!(check_grant_key(&offer.key).is_ok());
        assert!(offer.key.len() <= limits::MAX_ID_LEN);
        assert!(!offer.key.contains("document"));
        assert_eq!(
            serde_json::from_slice::<RememberOffer>(&serde_json::to_vec(&offer).unwrap()).unwrap(),
            offer
        );
        let thread = ThreadId::generate();
        let person = Author::user("reader");
        assert!(
            NewGrant::new("docs", &offer.key)
                .thread(&thread)
                .requested_by(&person)
                .granted_by(&person)
                .expires_in(ttl)
                .validate()
                .is_err()
        );
        for invalid in [
            Duration::ZERO,
            Duration::from_nanos(1),
            limits::MAX_DURATION + ttl,
        ] {
            assert!(RememberOffer::for_resource("read", "doc", invalid).is_err());
        }
        assert!(RememberOffer::for_resource("read", "", ttl).is_err());
        assert!(RememberOffer::for_resource("invalid action", "doc", ttl).is_err());
        assert!(!RememberOffer::new("ordinary").is_resource());
    }
}
