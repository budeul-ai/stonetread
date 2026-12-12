//! The imaginary shop's own data: orders, the side effects tools leave, the feed, thread
//! members, and a few switches the scenarios flip. On MySQL (`app_*` tables next to the
//! framework's `st_*` tables in one database) for the server, in memory for the tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};

use sqlx::Row;
use sqlx::mysql::{MySqlPool, MySqlPoolOptions};
use stonetread::ToolTarget;

/// One order of the shop.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Order {
    pub order_id: String,
    /// The customer who placed it, as an author id (`user:alice`).
    pub owner: String,
    pub items: String,
    pub total_cents: i64,
    pub status: String,
    pub address: String,
}

/// A side effect a tool left behind. Scenarios count these to see whether a call ran twice.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Effect {
    pub thread_id: String,
    pub kind: String,
    pub order_id: String,
    pub tool_call_id: String,
    pub worker: String,
    pub detail: String,
}

/// One entry of a person's feed: a finished run written by the `feed` observer.
#[derive(Clone, Debug, serde::Serialize)]
pub struct FeedItem {
    pub thread_id: String,
    pub run_id: String,
    pub to: String,
    pub agent: String,
    pub request: String,
    pub response: String,
}

#[derive(Default)]
struct Mem {
    orders: BTreeMap<String, Order>,
    effects: Vec<Effect>,
    effect_keys: BTreeSet<(String, String)>,
    feed: BTreeMap<(String, String), FeedItem>,
    flags: BTreeMap<String, String>,
    members: BTreeSet<(String, String)>,
}

/// The shop's data. Cheap to clone.
#[derive(Clone)]
pub struct Shop {
    backend: Backend,
    target: ToolTarget,
}

#[derive(Clone)]
enum Backend {
    Memory(Arc<Mutex<Mem>>),
    Mysql(MySqlPool),
}

pub type ShopResult<T> = Result<T, sqlx::Error>;

fn seed() -> Vec<Order> {
    let o = |id: &str, owner: &str, items: &str, total: i64, status: &str, address: &str| Order {
        order_id: id.into(),
        owner: owner.into(),
        items: items.into(),
        total_cents: total,
        status: status.into(),
        address: address.into(),
    };
    vec![
        o(
            "A-1001",
            "user:alice",
            "2 ceramic mugs",
            2400,
            "shipped",
            "12 Elm Street, Springfield",
        ),
        o(
            "A-1002",
            "user:alice",
            "1 teapot, 1 tea towel",
            3900,
            "processing",
            "12 Elm Street, Springfield",
        ),
        o(
            "B-2001",
            "user:bob",
            "1 desk lamp",
            5600,
            "delivered",
            "8 Oak Avenue, Shelbyville",
        ),
        o(
            "C-3001",
            "user:carol",
            "3 notebooks",
            1500,
            "processing",
            "77 Pine Road, Ogdenville",
        ),
    ]
}

impl Shop {
    /// An in-memory shop with the seed orders, for tests.
    pub fn memory() -> Shop {
        let mut mem = Mem::default();
        for o in seed() {
            mem.orders.insert(o.order_id.clone(), o);
        }
        let key = format!("memory/{}", uuid::Uuid::new_v4());
        Self {
            backend: Backend::Memory(Arc::new(Mutex::new(mem))),
            target: ToolTarget::new("deskhand", &key).expect("a UUID is a valid target"),
        }
    }

    /// Clones share this identity. A separate shop starts a new approval scope.
    pub fn target(&self) -> &ToolTarget {
        &self.target
    }

    pub(crate) fn mysql_pool(&self) -> Option<&MySqlPool> {
        match &self.backend {
            Backend::Mysql(pool) => Some(pool),
            Backend::Memory(_) => None,
        }
    }

    /// The shop on MySQL: creates its tables when they are missing and seeds the orders.
    pub async fn connect(url: &str) -> ShopResult<Shop> {
        // Workers connected to this single-primary demo shop must agree on the database
        // and the effective account. Reject a reconnect to a different shop, even if the
        // connection URL stayed the same. Never put the URL or credentials in a tool.
        let identity = Arc::new(OnceLock::new());
        let expected = Arc::clone(&identity);
        let pool = MySqlPoolOptions::new()
            .max_connections(3)
            .after_connect(move |conn, _| {
                let expected = Arc::clone(&expected);
                Box::pin(async move {
                    let key: String = sqlx::query_scalar(
                        "SELECT SHA2(JSON_ARRAY(@@GLOBAL.server_uuid, DATABASE(), CURRENT_USER()), 256)",
                    )
                    .fetch_one(conn)
                    .await?;
                    if expected.get_or_init(|| key.clone()) != &key {
                        return Err(sqlx::Error::Protocol("the shop database changed".into()));
                    }
                    Ok(())
                })
            })
            .connect(url)
            .await?;
        let key = identity
            .get()
            .ok_or_else(|| sqlx::Error::Protocol("missing shop identity".into()))?;
        let target = ToolTarget::new("deskhand", &format!("mysql/{key}"))
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        for ddl in [
            "CREATE TABLE IF NOT EXISTS app_orders (order_id VARCHAR(32) PRIMARY KEY, owner VARCHAR(64) NOT NULL, \
             items TEXT NOT NULL, total_cents BIGINT NOT NULL, status VARCHAR(32) NOT NULL, address TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS app_effects (id BIGINT AUTO_INCREMENT PRIMARY KEY, thread_id VARCHAR(128) NOT NULL, kind VARCHAR(32) NOT NULL, \
             order_id VARCHAR(32) NOT NULL, tool_call_id VARCHAR(128) NOT NULL, worker VARCHAR(64) NOT NULL, \
             detail TEXT NOT NULL, dedup_key VARCHAR(200) NULL UNIQUE, at TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3))",
            "CREATE TABLE IF NOT EXISTS app_feed (thread_id VARCHAR(128) NOT NULL, run_id VARCHAR(128) NOT NULL, \
             to_ref VARCHAR(64) NOT NULL, agent VARCHAR(64) NOT NULL, request TEXT NOT NULL, response TEXT NOT NULL, \
             at TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3), PRIMARY KEY (thread_id, run_id))",
            "CREATE TABLE IF NOT EXISTS app_flags (name VARCHAR(64) PRIMARY KEY, value VARCHAR(255) NOT NULL)",
            "CREATE TABLE IF NOT EXISTS app_members (thread_id VARCHAR(128) NOT NULL, user_id VARCHAR(64) NOT NULL, \
             PRIMARY KEY (thread_id, user_id))",
        ] {
            sqlx::query(ddl).execute(&pool).await?;
        }
        for o in seed() {
            sqlx::query(
                "INSERT IGNORE INTO app_orders (order_id, owner, items, total_cents, status, address) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(&o.order_id)
            .bind(&o.owner)
            .bind(&o.items)
            .bind(o.total_cents)
            .bind(&o.status)
            .bind(&o.address)
            .execute(&pool)
            .await?;
        }
        Ok(Self {
            backend: Backend::Mysql(pool),
            target,
        })
    }

    pub async fn order(&self, order_id: &str) -> ShopResult<Option<Order>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m.lock().expect("shop lock").orders.get(order_id).cloned()),
            Backend::Mysql(pool) => {
                let row = sqlx::query(
                    "SELECT order_id, owner, items, total_cents, status, address FROM app_orders WHERE order_id = ?",
                )
                .bind(order_id)
                .fetch_optional(pool)
                .await?;
                Ok(row.map(|r| Order {
                    order_id: r.get(0),
                    owner: r.get(1),
                    items: r.get(2),
                    total_cents: r.get(3),
                    status: r.get(4),
                    address: r.get(5),
                }))
            }
        }
    }

    pub async fn orders_of(&self, owner: &str) -> ShopResult<Vec<Order>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m
                .lock()
                .expect("shop lock")
                .orders
                .values()
                .filter(|o| o.owner == owner)
                .cloned()
                .collect()),
            Backend::Mysql(pool) => {
                let rows = sqlx::query(
                    "SELECT order_id, owner, items, total_cents, status, address FROM app_orders WHERE owner = ? ORDER BY order_id",
                )
                .bind(owner)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| Order {
                        order_id: r.get(0),
                        owner: r.get(1),
                        items: r.get(2),
                        total_cents: r.get(3),
                        status: r.get(4),
                        address: r.get(5),
                    })
                    .collect())
            }
        }
    }

    pub async fn set_status(&self, order_id: &str, status: &str) -> ShopResult<()> {
        match &self.backend {
            Backend::Memory(m) => {
                if let Some(o) = m.lock().expect("shop lock").orders.get_mut(order_id) {
                    o.status = status.into();
                }
                Ok(())
            }
            Backend::Mysql(pool) => {
                sqlx::query("UPDATE app_orders SET status = ? WHERE order_id = ?")
                    .bind(status)
                    .bind(order_id)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    /// Records a side effect. With a `dedup_key`, a second effect with the same key is a no-op
    /// and `false` comes back (that is what makes a tool idempotent).
    pub async fn record_effect(&self, e: Effect, dedup_key: Option<String>) -> ShopResult<bool> {
        match &self.backend {
            Backend::Memory(m) => {
                let mut m = m.lock().expect("shop lock");
                if let Some(k) = dedup_key
                    && !m.effect_keys.insert((e.kind.clone(), k))
                {
                    return Ok(false);
                }
                m.effects.push(e);
                Ok(true)
            }
            Backend::Mysql(pool) => {
                let done = sqlx::query(
                    "INSERT IGNORE INTO app_effects (thread_id, kind, order_id, tool_call_id, worker, detail, dedup_key) VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&e.thread_id)
                .bind(&e.kind)
                .bind(&e.order_id)
                .bind(&e.tool_call_id)
                .bind(&e.worker)
                .bind(&e.detail)
                .bind(dedup_key)
                .execute(pool)
                .await?;
                Ok(done.rows_affected() == 1)
            }
        }
    }

    pub async fn effects(&self) -> ShopResult<Vec<Effect>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m.lock().expect("shop lock").effects.clone()),
            Backend::Mysql(pool) => {
                let rows =
                    sqlx::query("SELECT thread_id, kind, order_id, tool_call_id, worker, detail FROM app_effects ORDER BY id")
                        .fetch_all(pool)
                        .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| Effect {
                        thread_id: r.get(0),
                        kind: r.get(1),
                        order_id: r.get(2),
                        tool_call_id: r.get(3),
                        worker: r.get(4),
                        detail: r.get(5),
                    })
                    .collect())
            }
        }
    }

    /// Writes a feed item once per (thread, run): a second write does nothing.
    pub async fn insert_feed_once(&self, item: FeedItem) -> ShopResult<()> {
        match &self.backend {
            Backend::Memory(m) => {
                m.lock()
                    .expect("shop lock")
                    .feed
                    .entry((item.thread_id.clone(), item.run_id.clone()))
                    .or_insert(item);
                Ok(())
            }
            Backend::Mysql(pool) => {
                sqlx::query(
                    "INSERT IGNORE INTO app_feed (thread_id, run_id, to_ref, agent, request, response) VALUES (?, ?, ?, ?, ?, ?)",
                )
                .bind(&item.thread_id)
                .bind(&item.run_id)
                .bind(&item.to)
                .bind(&item.agent)
                .bind(&item.request)
                .bind(&item.response)
                .execute(pool)
                .await?;
                Ok(())
            }
        }
    }

    pub async fn feed_for(&self, to: &str) -> ShopResult<Vec<FeedItem>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m
                .lock()
                .expect("shop lock")
                .feed
                .values()
                .filter(|f| f.to == to)
                .cloned()
                .collect()),
            Backend::Mysql(pool) => {
                let rows = sqlx::query(
                    "SELECT thread_id, run_id, to_ref, agent, request, response FROM app_feed WHERE to_ref = ? ORDER BY at",
                )
                .bind(to)
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| FeedItem {
                        thread_id: r.get(0),
                        run_id: r.get(1),
                        to: r.get(2),
                        agent: r.get(3),
                        request: r.get(4),
                        response: r.get(5),
                    })
                    .collect())
            }
        }
    }

    /// A switch the scenarios flip (both processes read the same table).
    pub async fn flag(&self, name: &str) -> ShopResult<Option<String>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m.lock().expect("shop lock").flags.get(name).cloned()),
            Backend::Mysql(pool) => {
                let row = sqlx::query("SELECT value FROM app_flags WHERE name = ?")
                    .bind(name)
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(|r| r.get(0)))
            }
        }
    }

    pub async fn set_flag(&self, name: &str, value: Option<&str>) -> ShopResult<()> {
        match &self.backend {
            Backend::Memory(m) => {
                let mut m = m.lock().expect("shop lock");
                match value {
                    Some(v) => m.flags.insert(name.into(), v.into()),
                    None => m.flags.remove(name),
                };
                Ok(())
            }
            Backend::Mysql(pool) => {
                match value {
                    Some(v) => {
                        sqlx::query("REPLACE INTO app_flags (name, value) VALUES (?, ?)")
                            .bind(name)
                            .bind(v)
                            .execute(pool)
                            .await?
                    }
                    None => {
                        sqlx::query("DELETE FROM app_flags WHERE name = ?")
                            .bind(name)
                            .execute(pool)
                            .await?
                    }
                };
                Ok(())
            }
        }
    }

    pub async fn flag_on(&self, name: &str) -> bool {
        matches!(self.flag(name).await, Ok(Some(v)) if v == "1" || v == "on" || v == "true")
    }

    pub async fn add_member(&self, thread: &str, user: &str) -> ShopResult<()> {
        match &self.backend {
            Backend::Memory(m) => {
                m.lock()
                    .expect("shop lock")
                    .members
                    .insert((thread.into(), user.into()));
                Ok(())
            }
            Backend::Mysql(pool) => {
                sqlx::query("INSERT IGNORE INTO app_members (thread_id, user_id) VALUES (?, ?)")
                    .bind(thread)
                    .bind(user)
                    .execute(pool)
                    .await?;
                Ok(())
            }
        }
    }

    pub async fn is_member(&self, thread: &str, user: &str) -> bool {
        match &self.backend {
            Backend::Memory(m) => m
                .lock()
                .expect("shop lock")
                .members
                .contains(&(thread.to_owned(), user.to_owned())),
            Backend::Mysql(pool) => {
                sqlx::query("SELECT 1 FROM app_members WHERE thread_id = ? AND user_id = ?")
                    .bind(thread)
                    .bind(user)
                    .fetch_optional(pool)
                    .await
                    .map(|r| r.is_some())
                    .unwrap_or(false)
            }
        }
    }

    /// The other threads a person is a member of (for `RecentRuns`).
    pub async fn threads_of(&self, user: &str) -> ShopResult<Vec<String>> {
        match &self.backend {
            Backend::Memory(m) => Ok(m
                .lock()
                .expect("shop lock")
                .members
                .iter()
                .filter(|(_, u)| u == user)
                .map(|(t, _)| t.clone())
                .collect()),
            Backend::Mysql(pool) => {
                let rows = sqlx::query(
                    "SELECT thread_id FROM app_members WHERE user_id = ? ORDER BY thread_id",
                )
                .bind(user)
                .fetch_all(pool)
                .await?;
                Ok(rows.into_iter().map(|r| r.get(0)).collect())
            }
        }
    }
}
