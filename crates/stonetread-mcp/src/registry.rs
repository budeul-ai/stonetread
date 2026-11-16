//! What every `McpToolset` of the process shares: the started clients and the tool lists.
//!
//! The resolver builds a new `McpToolset` for every run, while a tool list stays fresh across
//! runs and a 2025 session is reused inside the process (skills-and-toolsets.md "규칙", "도구
//! 목록은 run이 시작할 때 정해진다"; "MCP에서 쓰는 것", "세션"). So both live here, keyed by
//! the server's address, the fixed headers, the account label and the credential's
//! fingerprint. The fingerprint is a keyed hash whose key exists only in this process; it is
//! never stored, logged or shown.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rmcp::model::Tool;

use crate::connect::{Conn, Http, http_client};
use crate::outcome::Failure;

/// A client nobody used for this long is dropped (its 2025 session is deleted on the way out).
const IDLE_CLIENT: Duration = Duration::from_mins(10);

/// How often idle clients and old lists are dropped without waiting for a call (review F9).
const PRUNE_EVERY: Duration = Duration::from_mins(1);

/// The most fresh lists kept; beyond it the oldest read goes first (review F9).
pub(crate) const MAX_KEPT_LISTS: usize = 1000;

/// The most last lists kept; beyond it the one used longest ago goes first (review F9).
pub(crate) const MAX_LAST_LISTS: usize = 1000;

/// A last list older than this is dropped: a server that has not answered for a day is not
/// stood in for (review F9).
pub(crate) const LAST_LIST_MAX_AGE: Duration = Duration::from_hours(24);

/// The tools a toolset chooses: `.tools([..])` sorted and without repeats, or `None` for the
/// first 64 the server lists. A list is kept as one toolset chooses it (review F9: only what
/// can be offered is kept), so toolsets that choose differently read the list each.
pub(crate) type Chosen = Option<Arc<Vec<String>>>;

/// The server, the fixed headers and the account: what "per account" means without the
/// credential ("규칙": 서버 주소, 고정 헤더, 계정의 이름표).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AccountKey {
    pub(crate) url: String,
    /// Sorted by name.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) account: Option<String>,
    /// The `clientInfo` name and version the client starts with: a server may answer clients
    /// that name themselves differently differently (dogfooding ruling N7).
    pub(crate) client_info: (String, String),
}

/// An account and the fingerprint of the credential sent for it. No `Debug`: the fingerprint
/// must not reach a log.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ClientKey {
    pub(crate) account: AccountKey,
    fingerprint: Option<u128>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ListKey {
    /// A list the server called private, or one it said nothing about.
    Private(ClientKey, Chosen),
    /// A list the server called public: the same for every account and credential.
    Public {
        url: String,
        headers: Vec<(String, String)>,
        client_info: (String, String),
        chosen: Chosen,
    },
}

/// A tool list as read from the server, cut to what one toolset chooses.
#[derive(Clone)]
pub(crate) struct ListEntry {
    pub(crate) tools: Arc<Vec<Tool>>,
    /// How many tools the server listed, also those not kept.
    pub(crate) server_tools: usize,
    pub(crate) revision: String,
    fetched_at: Instant,
    fresh_for: Duration,
}

struct LastEntry {
    entry: ListEntry,
    kept_at: Instant,
    /// When it was last kept or used, as a count: the smallest goes first.
    used: u64,
}

impl ListEntry {
    pub(crate) fn new(
        tools: Vec<Tool>,
        server_tools: usize,
        revision: String,
        fresh_for: Duration,
    ) -> Self {
        Self {
            tools: Arc::new(tools),
            server_tools,
            revision,
            fetched_at: Instant::now(),
            fresh_for,
        }
    }

    fn is_fresh(&self) -> bool {
        self.fetched_at.elapsed() < self.fresh_for
    }
}

/// How long a failed start answers for the callers that queued behind it (review F7): they get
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
    /// never handed to another credential, also not one the server called public (review F1).
    /// One process's memory, as the design says.
    last_lists: Mutex<HashMap<(ClientKey, Chosen), LastEntry>>,
    fingerprint_keys: (RandomState, RandomState),
    /// The task that prunes on a timer, in the runtime that last made a slot.
    pruner: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Counts uses of last lists, for dropping the one used longest ago.
    uses: AtomicU64,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| Registry {
    http: http_client(),
    clients: Mutex::default(),
    lists: Mutex::default(),
    last_lists: Mutex::default(),
    fingerprint_keys: (RandomState::new(), RandomState::new()),
    pruner: Mutex::default(),
    uses: AtomicU64::new(0),
});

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

    /// Takes the slot of `key` out, so the next call starts a new client.
    pub(crate) fn forget_client(&self, key: &ClientKey) -> Option<Slot> {
        lock(&self.clients).remove(key).map(|entry| entry.slot)
    }

    /// Starts the pruning task in the current runtime unless one runs (review F9): a process
    /// that stops calling still drops its idle clients and their 2025 sessions.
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
        // Dropped outside the lock: a client's drop may delete its 2025 session.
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
    pub(crate) fn fresh_list(&self, key: &ClientKey, chosen: &Chosen) -> Option<ListEntry> {
        let lists = lock(&self.lists);
        let public = ListKey::Public {
            url: key.account.url.clone(),
            headers: key.account.headers.clone(),
            client_info: key.account.client_info.clone(),
            chosen: chosen.clone(),
        };
        [ListKey::Private(key.clone(), chosen.clone()), public]
            .iter()
            .filter_map(|list_key| lists.get(list_key))
            .find(|entry| entry.is_fresh())
            .cloned()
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
            ListKey::Public {
                url: key.account.url.clone(),
                headers: key.account.headers.clone(),
                client_info: key.account.client_info.clone(),
                chosen: chosen.clone(),
            }
        } else {
            ListKey::Private(key.clone(), chosen.clone())
        };
        let mut lists = lock(&self.lists);
        lists.retain(|_, other| other.is_fresh());
        lists.insert(list_key, entry.clone());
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
    pub(crate) fn keep_last_list(&self, key: &ClientKey, chosen: &Chosen, entry: &ListEntry) {
        let used = self.uses.fetch_add(1, Ordering::Relaxed);
        let mut last_lists = lock(&self.last_lists);
        last_lists.insert(
            (key.clone(), chosen.clone()),
            LastEntry {
                entry: entry.clone(),
                kept_at: Instant::now(),
                used,
            },
        );
        if last_lists.len() > MAX_LAST_LISTS
            && let Some(unused) = last_lists
                .iter()
                .min_by_key(|(_, last)| last.used)
                .map(|(unused, _)| unused.clone())
        {
            last_lists.remove(&unused);
        }
    }

    /// The last list this credential read, unless it is older than a day.
    pub(crate) fn last_list(&self, key: &ClientKey, chosen: &Chosen) -> Option<ListEntry> {
        let mut last_lists = lock(&self.last_lists);
        let last = last_lists.get_mut(&(key.clone(), chosen.clone()))?;
        if last.kept_at.elapsed() >= LAST_LIST_MAX_AGE {
            return None;
        }
        last.used = self.uses.fetch_add(1, Ordering::Relaxed);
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
            url: "http://127.0.0.1:1/mcp".into(),
            headers: Vec::new(),
            account: Some(label.into()),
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
    fn a_list_is_fresh_only_for_its_lifetime() {
        let fresh = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::from_secs(60));
        let stale = ListEntry::new(Vec::new(), 0, "2026-07-28".into(), Duration::ZERO);
        assert!(fresh.is_fresh());
        assert!(!stale.is_fresh());
    }

    /// Review F9: one process serving many users keeps a bounded number of lists. (Every
    /// test of this binary shares the registry, so only the upper bound is checked.)
    #[test]
    fn the_kept_lists_and_last_lists_are_bounded() {
        let registry = registry();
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

    /// Review F9: a process that stops calling still drops its idle clients.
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
        let registry = registry();
        let key = registry.client_key(&account("chosen"), Some("tok"));
        let all = ListEntry::new(Vec::new(), 3, "2026-07-28".into(), Duration::from_mins(5));
        registry.keep_list(&key, &None, &all, false);
        let some: Chosen = Some(Arc::new(vec!["search".to_owned()]));
        assert!(registry.fresh_list(&key, &None).is_some());
        assert!(registry.fresh_list(&key, &some).is_none());
        assert!(registry.last_list(&key, &some).is_none());
    }
}
