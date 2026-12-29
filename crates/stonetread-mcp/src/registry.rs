//! What every `McpToolset` of the process shares: the started clients and the tool lists.
//!
//! The registry shares connections and fresh tool lists across runs. They are keyed by
//! the server address, fixed headers, account label and credential fingerprint. The
//! fingerprint uses a per-process keyed hash and stays in memory.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lru::LruCache;
use moka::future::Cache;
use rmcp::model::Tool;

use crate::connect::{Conn, Http, Transport, http_client};
use crate::outcome::Failure;

/// Close connections after this much time without a request.
const IDLE_CLIENT: Duration = Duration::from_mins(10);

/// How often idle clients and old lists are dropped without waiting for a call.
const PRUNE_EVERY: Duration = Duration::from_mins(1);

/// The most fresh lists kept; beyond it the oldest read goes first.
pub(crate) const MAX_KEPT_LISTS: usize = 1000;

/// The most last lists kept; beyond it the one used longest ago goes first.
pub(crate) const MAX_LAST_LISTS: usize = 1000;

/// A last list older than this is dropped: a server that has not answered for a day is not
/// stood in for.
pub(crate) const LAST_LIST_MAX_AGE: Duration = Duration::from_hours(24);

/// The tools a toolset chooses: `.tools([..])` sorted and without repeats, or `None` for the
/// first 64 the server lists. Toolsets with different choices read separate lists.
pub(crate) type Chosen = Option<Arc<Vec<String>>>;

/// The server, the fixed headers and the account: what "per account" means without the
/// credential ("규칙": 서버 주소, 고정 헤더, 계정의 이름표).
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct AccountKey {
    pub(crate) transport: Transport,
    pub(crate) url: String,
    /// Sorted by name.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) account: Option<String>,
    pub(crate) owner_id: Option<String>,
    pub(crate) target: Option<stonetread_core::ToolTarget>,
    /// The `clientInfo` name and version the client starts with: a server may answer clients
    /// that use different identities differently.
    pub(crate) client_info: (String, String),
}

/// An account and the fingerprint of the credential sent for it. No `Debug`: the fingerprint
/// must not reach a log.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ClientKey {
    pub(crate) account: AccountKey,
    negotiated: Option<crate::ProtocolRevision>,
    fingerprint: Option<u128>,
}

impl ClientKey {
    /// The connection slot is chosen before negotiation. Every Auto listing,
    /// including a preflight or invalidation, uses the negotiated revision.
    pub(crate) fn for_listing(mut self, conn: &Conn) -> Self {
        if self.account.transport.revision == crate::ProtocolRevision::Auto {
            self.negotiated = Some(conn.revision);
        }
        self
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ListKey {
    /// A list the server called private.
    Private(ClientKey, Chosen),
    /// A list the server called public: the same for every account and credential.
    Public(AccountKey, Chosen),
}

impl ListKey {
    /// A public listing omits just the identity. All transport settings stay in the key.
    fn public(key: &ClientKey, chosen: &Chosen) -> Self {
        let mut endpoint = key.account.clone();
        endpoint.account = None;
        Self::Public(endpoint, chosen.clone())
    }
}

/// A tool list as read from the server, cut to what one toolset chooses.
#[derive(Clone)]
pub(crate) struct ListEntry {
    pub(crate) tools: Arc<Vec<Tool>>,
    /// How many tools the server listed, also those not kept.
    pub(crate) server_tools: usize,
    pub(crate) revision: String,
    fetched_at: Instant,
    /// The shortest lifetime reported by any page.
    server_limit: Duration,
}

struct LastEntry {
    entry: ListEntry,
    kept_at: tokio::time::Instant,
}

impl ListEntry {
    pub(crate) fn new(
        tools: Vec<Tool>,
        server_tools: usize,
        revision: String,
        server_limit: Duration,
    ) -> Self {
        Self {
            tools: Arc::new(tools),
            server_tools,
            revision,
            fetched_at: Instant::now(),
            server_limit,
        }
    }

    fn is_fresh(&self) -> bool {
        self.fetched_at.elapsed() < self.server_limit
    }
}

/// How long a failed start answers for the callers that queued behind it: they get
/// that failure instead of each starting again and waiting a full time limit.
pub(crate) const FAILED_START_MEMORY: Duration = Duration::from_secs(2);

/// What a slot holds.
#[derive(Default)]
pub(crate) enum SlotState {
    #[default]
    Empty,
    Ready(Arc<Conn>),
    /// The last start failed at this moment.
    Failed {
        failure: Failure,
        at: Instant,
    },
}

/// One client's place. Its lock is held while the client starts, so two calls with the same
/// new credential start one client, and a slow server does not hold up other keys.
pub(crate) type Slot = Arc<tokio::sync::Mutex<SlotState>>;

struct SlotEntry {
    slot: Slot,
    /// Tokio's clock, so a test can let time pass.
    last_used: tokio::time::Instant,
}

pub(crate) struct Registry {
    pub(crate) http: Http,
    clients: Mutex<HashMap<ClientKey, SlotEntry>>,
    lists: Mutex<HashMap<ListKey, ListEntry>>,
    /// The last list each credential read, for a run that starts while the server does not
    /// answer ("규칙", "서버가 답이 없어도 run은 시작한다"). Keyed like the clients: a list is
    /// never handed to another credential, also not one the server called public.
    /// One process's memory, as the design says.
    last_lists: Mutex<LruCache<(ClientKey, Chosen), LastEntry>>,
    /// Coordinate simultaneous misses for one credential, selection and timeout only.
    /// No list is retained here. Our two bounded stores control freshness and fallback.
    reads: Cache<(ClientKey, Chosen, Duration), ListEntry>,
    fingerprint_keys: (RandomState, RandomState),
    /// The task that prunes on a timer, in the runtime that last made a slot.
    pruner: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::new);

impl Registry {
    fn new() -> Self {
        Self {
            http: http_client(),
            clients: Mutex::default(),
            lists: Mutex::default(),
            last_lists: Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_LAST_LISTS).expect("nonzero last-list limit"),
            )),
            reads: Cache::new(0),
            fingerprint_keys: (RandomState::new(), RandomState::new()),
            pruner: Mutex::default(),
        }
    }
}

/// The process's registry.
pub(crate) fn registry() -> &'static Registry {
    &REGISTRY
}

/// A poisoned lock only means another thread panicked while holding it; the maps stay usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Registry {
    /// The key of the client for this account and credential.
    pub(crate) fn client_key(&self, account: &AccountKey, token: Option<&str>) -> ClientKey {
        ClientKey {
            account: account.clone(),
            negotiated: None,
            fingerprint: token.map(|token| self.fingerprint(token)),
        }
    }

    fn fingerprint(&self, token: &str) -> u128 {
        let mut high = self.fingerprint_keys.0.build_hasher();
        let mut low = self.fingerprint_keys.1.build_hasher();
        high.write(token.as_bytes());
        low.write(token.as_bytes());
        (u128::from(high.finish()) << 64) | u128::from(low.finish())
    }

    /// The slot of `key`, made when there is none. Drops clients idle for too long.
    pub(crate) fn slot(&'static self, key: &ClientKey) -> Slot {
        self.keep_pruning();
        let mut clients = lock(&self.clients);
        clients.retain(|other, entry| other == key || entry.last_used.elapsed() < IDLE_CLIENT);
        let entry = clients.entry(key.clone()).or_insert_with(|| SlotEntry {
            slot: Slot::default(),
            last_used: tokio::time::Instant::now(),
        });
        entry.last_used = tokio::time::Instant::now();
        entry.slot.clone()
    }

    /// Starts the pruning task in the current runtime unless one runs: a process
    /// that stops calling still drops its idle clients .
    fn keep_pruning(&'static self) {
        let mut pruner = lock(&self.pruner);
        if pruner.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        *pruner = Some(runtime.spawn(async move {
            let mut every = tokio::time::interval(PRUNE_EVERY);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                self.prune();
            }
        }));
    }

    /// Drops idle clients, lists no longer fresh and last lists too old.
    pub(crate) fn prune(&self) {
        let idle: Vec<SlotEntry> = {
            let mut clients = lock(&self.clients);
            let keys: Vec<ClientKey> = clients
                .iter()
                .filter(|(_, entry)| entry.last_used.elapsed() >= IDLE_CLIENT)
                .map(|(key, _)| key.clone())
                .collect();
            keys.iter().filter_map(|key| clients.remove(key)).collect()
        };
        drop(idle);
        lock(&self.lists).retain(|_, entry| entry.is_fresh());
        lock(&self.last_lists).retain(|_, last| last.kept_at.elapsed() < LAST_LIST_MAX_AGE);
    }

    /// A fresh list for this credential, as `chosen` cuts it: its own, or a public one for the
    /// server.
    fn fresh_list(&self, key: &ClientKey, chosen: &Chosen) -> Option<ListEntry> {
        let private = ListKey::Private(key.clone(), chosen.clone());
        let lists = lock(&self.lists);
        lists
            .get(&private)
            .filter(|entry| entry.is_fresh())
            .or_else(|| {
                let public = ListKey::public(key, chosen);
                lists.get(&public).filter(|entry| entry.is_fresh())
            })
            .cloned()
    }

    /// Share an in-flight list read, never a credential callback or a tool call. A cancelled
    /// reader lets a waiter take over. Each waiter still handles a refusal with its own resolver.
    pub(crate) async fn list_or_read<F, Fut>(
        &self,
        key: &ClientKey,
        chosen: &Chosen,
        timeout: Duration,
        read: F,
    ) -> Result<ListEntry, Failure>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<ListEntry, Failure>>,
    {
        // A shared public list becomes this credential's last list too.
        let cached = || {
            self.fresh_list(key, chosen)
                .inspect(|entry| self.keep_last_list(key, chosen, entry))
        };
        if let Some(entry) = cached() {
            return Ok(entry);
        }
        // A zero-TTL result cannot serve another caller. Once the server has told us
        // this, skip the wait for the same credential and selection. Peeking must
        // neither refresh the fallback nor change its eviction order.
        let lookup = (key.clone(), chosen.clone());
        let zero_ttl = lock(&self.last_lists).peek(&lookup).is_some_and(|last| {
            last.entry.server_limit.is_zero() && last.kept_at.elapsed() < LAST_LIST_MAX_AGE
        });
        if !zero_ttl {
            // Keep the shared loader off the stack of cache hits and zero-TTL reads.
            let entry = self.reads.entry((lookup.0, lookup.1, timeout));
            let result = Box::pin(entry.or_try_insert_with(async {
                // Another worker may have finished between the lookup and this election.
                if let Some(entry) = cached() {
                    return Ok(entry);
                }
                read().await
            }))
            .await
            .map_err(Arc::unwrap_or_clone)?;
            // Moka's is_fresh means this caller ran the loader. Only that caller may use a
            // zero-TTL response. Other callers read independently if the list already expired.
            if result.is_fresh() || result.value().is_fresh() {
                return Ok(result.into_value());
            }
        }
        read().await
    }

    /// Keeps a list just read: while fresh, for everyone when the server called it public,
    /// otherwise for this credential only. It is also this credential's last list.
    pub(crate) fn keep_list(
        &self,
        key: &ClientKey,
        chosen: &Chosen,
        entry: &ListEntry,
        public: bool,
    ) {
        let list_key = if public {
            ListKey::public(key, chosen)
        } else {
            ListKey::Private(key.clone(), chosen.clone())
        };
        let mut lists = lock(&self.lists);
        if entry.is_fresh() {
            if lists.len() >= MAX_KEPT_LISTS && !lists.contains_key(&list_key) {
                lists.retain(|_, other| other.is_fresh());
            }
            lists.insert(list_key, entry.clone());
        } else {
            lists.remove(&list_key);
        }
        if lists.len() > MAX_KEPT_LISTS
            && let Some(oldest) = lists
                .iter()
                .min_by_key(|(_, other)| other.fetched_at)
                .map(|(oldest, _)| oldest.clone())
        {
            lists.remove(&oldest);
        }
        drop(lists);
        self.keep_last_list(key, chosen, entry);
    }

    /// Makes `entry` this credential's last list.
    fn keep_last_list(&self, key: &ClientKey, chosen: &Chosen, entry: &ListEntry) {
        let last = LastEntry {
            entry: entry.clone(),
            kept_at: tokio::time::Instant::now(),
        };
        lock(&self.last_lists).put((key.clone(), chosen.clone()), last);
    }

    /// An explicit invalid response supersedes the previous listing. An
    /// outage alone does not. Keep valid lists completed after the start
    /// of this read and never drop another credential's private fallback.
    pub(crate) fn reject_list(&self, key: &ClientKey, chosen: &Chosen, began: Instant) {
        let mut lists = lock(&self.lists);
        for entry in [
            ListKey::Private(key.clone(), chosen.clone()),
            ListKey::public(key, chosen),
        ] {
            if lists
                .get(&entry)
                .is_some_and(|value| value.fetched_at <= began)
            {
                lists.remove(&entry);
            }
        }
        drop(lists);
        let lookup = (key.clone(), chosen.clone());
        let mut last = lock(&self.last_lists);
        if last
            .peek(&lookup)
            .is_some_and(|v| v.entry.fetched_at <= began)
        {
            last.pop(&lookup);
        }
    }

    /// The last list this credential read, unless it is older than a day. A fallback
    /// lookup changes eviction order but does not extend the maximum age.
    pub(crate) fn last_list(&self, key: &ClientKey, chosen: &Chosen) -> Option<ListEntry> {
        let key = (key.clone(), chosen.clone());
        let mut last_lists = lock(&self.last_lists);
        let last = last_lists.get(&key)?;
        if last.kept_at.elapsed() >= LAST_LIST_MAX_AGE {
            last_lists.pop(&key);
            return None;
        }
        Some(last.entry.clone())
    }

    #[cfg(test)]
    fn counts(&self) -> (usize, usize) {
        (lock(&self.lists).len(), lock(&self.last_lists).len())
    }

    #[cfg(test)]
    fn has_client(&self, key: &ClientKey) -> bool {
        lock(&self.clients).contains_key(key)
    }

    /// Stops the pruning task, so the next slot starts one in the test's own runtime.
    #[cfg(test)]
    fn stop_pruning(&self) {
        if let Some(task) = lock(&self.pruner).take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(label: &str) -> AccountKey {
        AccountKey {
            transport: Transport::default(),
            url: "http://127.0.0.1:1/mcp".into(),
            headers: Vec::new(),
            account: Some(label.into()),
            owner_id: None,
            target: None,
            client_info: ("mcp-client".into(), "0".into()),
        }
    }

    #[test]
    fn the_same_token_has_the_same_fingerprint_and_another_token_another() {
        let registry = registry();
        let a = registry.client_key(&account("x"), Some("tok-A"));
        assert!(a == registry.client_key(&account("x"), Some("tok-A")));
        assert!(a != registry.client_key(&account("x"), Some("tok-B")));
        assert!(a != registry.client_key(&account("y"), Some("tok-A")));
        assert!(a != registry.client_key(&account("x"), None));
    }

    #[test]
    fn server_caches_cannot_cross_owners_or_fixed_destinations() {
        let registry = Registry::new();
        let mut binding = account("card");
        binding.owner_id = Some("user:lee".into());
        binding.target = Some(stonetread_core::ToolTarget::new("archive", "east").unwrap());
        let one = registry.client_key(&binding, Some("same"));
        let mut other = binding.clone();
        other.owner_id = Some("user:kim".into());
        assert!(one != registry.client_key(&other, Some("same")));
        let mut other = binding.clone();
        other.target = Some(stonetread_core::ToolTarget::new("archive", "west").unwrap());
        assert!(one != registry.client_key(&other, Some("same")));
        binding.target = None;
        assert!(one != registry.client_key(&binding, Some("same")));
    }

    /// One process serving many users keeps a bounded number of lists.
    #[test]
    fn the_kept_lists_and_last_lists_are_bounded() {
        let registry = Registry::new();
        let entry = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::from_mins(5));
        for user in 0..MAX_LAST_LISTS + 50 {
            let key = registry.client_key(&account("x"), Some(&format!("tok-{user}")));
            registry.keep_list(&key, &None, &entry, false);
        }
        let (lists, last_lists) = registry.counts();
        assert!(lists <= MAX_KEPT_LISTS, "{lists}");
        assert!(last_lists <= MAX_LAST_LISTS, "{last_lists}");
        // The newest stays; the one used longest ago went first.
        let newest =
            registry.client_key(&account("x"), Some(&format!("tok-{}", MAX_LAST_LISTS + 49)));
        assert!(registry.last_list(&newest, &None).is_some());
        let first = registry.client_key(&account("x"), Some("tok-0"));
        assert!(registry.last_list(&first, &None).is_none());
    }

    #[test]
    fn a_rejected_list_retires_only_older_entries_for_this_selection() {
        let registry = Registry::new();
        let owner = registry.client_key(&account("library"), Some("visitor-a"));
        let other = registry.client_key(&account("library"), Some("visitor-b"));
        let chosen = Some(Arc::new(vec!["status".into()]));
        let entry = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::from_mins(5));
        registry.keep_list(&owner, &None, &entry, true);
        registry.keep_list(&owner, &chosen, &entry, false);
        registry.keep_list(&other, &None, &entry, false);
        let began = Instant::now();
        registry.reject_list(&owner, &None, began);
        assert!(registry.fresh_list(&owner, &None).is_none());
        assert!(registry.last_list(&owner, &None).is_none());
        assert!(registry.fresh_list(&owner, &chosen).is_some());
        assert!(registry.last_list(&owner, &chosen).is_some());
        assert!(registry.fresh_list(&other, &None).is_some());
        assert!(registry.last_list(&other, &None).is_some());

        // Simulate a delayed failure from a read already in flight.
        let mut newer = entry;
        newer.fetched_at = began + Duration::from_millis(1);
        registry.keep_list(&owner, &None, &newer, false);
        registry.reject_list(&owner, &None, began);
        assert!(registry.fresh_list(&owner, &None).is_some());
        assert!(registry.last_list(&owner, &None).is_some());
    }

    #[test]
    fn using_a_fallback_changes_which_last_list_is_evicted() {
        let registry = Registry::new();
        let key = |i| registry.client_key(&account(&format!("user-{i}")), None);
        let entry = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::ZERO);
        for i in 0..MAX_LAST_LISTS {
            registry.keep_list(&key(i), &None, &entry, false);
        }
        assert_eq!(registry.counts(), (0, MAX_LAST_LISTS));
        assert!(registry.last_list(&key(0), &None).is_some());
        registry.keep_list(&key(MAX_LAST_LISTS), &None, &entry, false);
        assert!(registry.last_list(&key(0), &None).is_some());
        assert!(registry.last_list(&key(1), &None).is_none());
        assert_eq!(registry.counts(), (0, MAX_LAST_LISTS));
    }

    #[tokio::test(start_paused = true)]
    async fn using_a_fallback_does_not_renew_its_age() {
        let registry = Registry::new();
        let key = registry.client_key(&account("a"), None);
        let entry = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::ZERO);
        registry.keep_list(&key, &None, &entry, false);
        let tick = Duration::from_millis(1);
        tokio::time::advance(LAST_LIST_MAX_AGE.saturating_sub(tick)).await;
        assert!(registry.last_list(&key, &None).is_some());
        tokio::time::advance(tick).await;
        assert!(registry.last_list(&key, &None).is_none());
        assert_eq!(registry.counts(), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_known_zero_ttl_skips_a_pending_reader_until_the_hint_expires() {
        let registry = Registry::new();
        let key = registry.client_key(&account("a"), None);
        let old = ListEntry::new(Vec::new(), 0, "old".into(), Duration::ZERO);
        registry.keep_list(&key, &None, &old, false);
        let timeout = Duration::from_secs(10);
        let pending = || registry.list_or_read(&key, &None, timeout, std::future::pending);
        let load = || async { Ok(ListEntry::new(Vec::new(), 0, "new".into(), Duration::ZERO)) };
        let mut first = Box::pin(pending());
        assert!(futures::poll!(&mut first).is_pending());
        let mut second = Box::pin(registry.list_or_read(&key, &None, timeout, load));
        let std::task::Poll::Ready(Ok(entry)) = futures::poll!(&mut second) else {
            panic!("a zero-TTL reader should not wait for its predecessor");
        };
        assert_eq!(entry.revision, "new");
        drop(first);

        tokio::time::advance(LAST_LIST_MAX_AGE).await;
        let mut first = Box::pin(pending());
        assert!(futures::poll!(&mut first).is_pending());
        let mut second = Box::pin(registry.list_or_read(&key, &None, timeout, load));
        assert!(futures::poll!(&mut second).is_pending());
    }

    #[tokio::test]
    async fn a_waiter_takes_over_a_cancelled_read_and_a_shorter_timeout_does_not_wait() {
        let registry = Registry::new();
        let key = registry.client_key(&account("a"), None);
        let long = Duration::from_secs(30);
        let short = Duration::from_secs(1);
        let mut first = Box::pin(registry.list_or_read(&key, &None, long, std::future::pending));
        assert!(futures::poll!(&mut first).is_pending());

        let read = || async { Ok(ListEntry::new(Vec::new(), 0, "revision".into(), long)) };
        let mut second = Box::pin(registry.list_or_read(&key, &None, long, read));
        assert!(futures::poll!(&mut second).is_pending());
        let different = registry.list_or_read(&key, &None, short, read);
        assert!(
            tokio::time::timeout(short, different)
                .await
                .expect("separate timeout")
                .is_ok()
        );
        drop(first);
        assert!(
            tokio::time::timeout(short, second)
                .await
                .expect("reader handoff")
                .is_ok()
        );
        registry.reads.run_pending_tasks().await;
        assert_eq!(registry.reads.entry_count(), 0);
    }

    /// A process that stops calling still drops its idle clients.
    #[tokio::test(start_paused = true)]
    async fn idle_clients_are_dropped_without_another_call() {
        let registry = registry();
        registry.stop_pruning();
        let key = registry.client_key(&account("idle"), Some("tok-idle"));
        drop(registry.slot(&key));
        assert!(registry.has_client(&key));
        tokio::time::sleep(IDLE_CLIENT.saturating_sub(PRUNE_EVERY)).await;
        assert!(registry.has_client(&key), "not idle long enough yet");
        tokio::time::sleep(PRUNE_EVERY * 2).await;
        assert!(!registry.has_client(&key));
    }

    #[test]
    fn lists_are_kept_as_each_toolset_chooses_them() {
        let registry = Registry::new();
        let key = registry.client_key(&account("chosen"), Some("tok"));
        let ttl = Duration::from_mins(5);
        let all = ListEntry::new(Vec::new(), 3, "2026-07-28".into(), ttl);
        registry.keep_list(&key, &None, &all, false);
        let some: Chosen = Some(Arc::new(vec!["search".to_owned()]));
        assert!(registry.fresh_list(&key, &None).is_some());
        assert!(registry.fresh_list(&key, &some).is_none());
        assert!(registry.last_list(&key, &some).is_none());
    }
}
