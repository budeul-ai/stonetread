//! Short-lived HTTPS transports for single calls. An entry is removed while in use.
//! Dropping the call, denial and transport failure all discard it. No MCP state is pooled.

use std::hash::{BuildHasher, RandomState};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lru::LruCache;
use stonetread_core::{Author, ToolContext, ToolsetCallError};
use tokio::time::Instant;

use crate::{McpToolset, connect};

const MAX_IDLE: usize = 64;
const LIFETIME: Duration = Duration::from_secs(30);

// Only keyed fingerprints are kept, not the token, account label or custom headers.
type Key = [u64; 2];
type Idle = LruCache<Key, Transport>;
static POOL: LazyLock<Mutex<Idle>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(MAX_IDLE).expect("positive capacity"),
    ))
});
static SALTS: LazyLock<[RandomState; 2]> =
    LazyLock::new(|| std::array::from_fn(|_| RandomState::new()));

fn idle() -> MutexGuard<'static, Idle> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Transport {
    key: Option<Key>,
    created: Instant,
    pub(super) http: reqwest::Client,
}

impl Transport {
    pub(super) fn take(
        set: &McpToolset,
        token: Option<&str>,
        tool: &str,
        cx: &ToolContext,
    ) -> Result<Self, ToolsetCallError> {
        let account = &set.account_key;
        let key = (!set.without_bearer && account.url.starts_with("https://")).then(|| {
            // The account key covers the exact URL, headers, client identity, revision
            // setting, TLS root and retry setting. The effective revision is never cached.
            let scope = (
                tokio::runtime::Handle::current().id(),
                account,
                &set.name,
                &set.chosen,
                set.account_owner.as_ref().map(Author::id),
                cx.requested_by().map(Author::id),
                token,
                tool,
            );
            SALTS.each_ref().map(|salt| salt.hash_one(scope))
        });
        if let Some(key) = key
            && let Some(entry) = idle().pop(&key)
            && entry.created.elapsed() < LIFETIME
        {
            return Ok(entry);
        }
        let http = connect::direct_http(&account.url, account.transport.ca_pem.as_deref())
            .map_err(|_| {
                ToolsetCallError::NotSent("invalid single-call HTTP configuration".into())
            })?;
        Ok(Self {
            key,
            created: Instant::now(),
            http,
        })
    }

    pub(super) fn release(self) {
        if let Some(key) = self.key
            && self.created.elapsed() < LIFETIME
        {
            // A concurrent caller of this scope can finish first. Keep at most one.
            let evicted = idle().push(key, self);
            drop(evicted);
        }
    }
}
