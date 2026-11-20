//! A fresh MySQL database for one test, for every crate's tests (feature `testing`).
//!
//! A test that runs against MySQL asks for its own empty database with the schema applied,
//! and gets a [`MysqlStore`] on it:
//!
//! ```ignore
//! use stonetread_store::testing::TestDatabase;
//!
//! #[tokio::test]
//! async fn something_on_mysql() {
//!     let Some(database) = TestDatabase::create("st_engine").await else {
//!         return; // no server: skipped, and said so on stderr
//!     };
//!     let store = database.store();          // the first process
//!     let other = database.second_store().await; // a second process: its own pool
//!     // .. the test ..
//! } // the database is dropped here, also when the test panics
//! ```
//!
//! **The server.** `STONETREAD_TEST_MYSQL_URL` names it: a URL without a database, such as
//! `mysql://root:stonetread-root@127.0.0.1:3316` (the `compose.yaml` server). The user must be
//! allowed to create and drop databases.
//!
//! **Skipping.** Without that variable [`TestDatabase::create`] returns `None` and the process
//! prints once that the MySQL tests are skipped, so a developer without a server still runs the
//! rest. With `STONETREAD_REQUIRE_MYSQL` set (CI sets it), a missing URL fails the test instead:
//! a CI run can never pass with the MySQL tests quietly skipped.
//!
//! **One database per test.** Each [`TestDatabase`] is a new database,
//! `<prefix>_<uuid>`, migrated with [`MysqlStore::migrate`]. Tests never share one: thread ids
//! in tests are fixed strings, and the sweeps and counts look across threads.
//!
//! **Nothing left behind.** Dropping the value drops the database: first it ends the
//! connections still open on it (a test's pools are often still alive), then it drops it, tried
//! a few times. It runs during a panic's unwinding too, so a failing test cleans up as well. A
//! database it cannot drop fails the test (unless the test is failing already). A process
//! killed before its drops ran (a timeout) leaves its database; the next
//! [`TestDatabase::create`] with the same prefix drops every one older than an hour, read from
//! the time in its name.
//!
//! **Time.** The stores share one [`ClockOffset`], so `advance` moves the clock of both, as the
//! contract suite's harness expects.

use std::sync::Once;
use std::time::Duration;

use sqlx::Executor;
use stonetread_core::ClockOffset;
use stonetread_store::MysqlStore;

/// The server of the tests.
const URL: &str = "STONETREAD_TEST_MYSQL_URL";

/// Set to fail, not skip, when [`URL`] is missing.
const REQUIRE: &str = "STONETREAD_REQUIRE_MYSQL";

/// How many times dropping the database is tried before the test gives up and says so.
const DROP_TRIES: u32 = 10;

/// How old a test database must be before another test drops it: no test runs this long.
const STALE: Duration = Duration::from_secs(3600);

/// Says once per process that the MySQL tests are skipped.
static SKIPPED: Once = Once::new();

/// A fresh, migrated MySQL database for one test, and a store on it. Dropping it drops the
/// database. See the [module](self) for the whole story.
pub struct TestDatabase {
    server: String,
    name: String,
    clock: ClockOffset,
    store: MysqlStore,
}

impl TestDatabase {
    /// A new database named `<prefix>_<uuid>` with the schema, and a store on it with a clock
    /// of its own. `None` when `STONETREAD_TEST_MYSQL_URL` is not set (the test should return:
    /// it is skipped).
    ///
    /// `prefix` names the crate or the suite, such as `st_engine`: ASCII letters, digits and
    /// `_`. Old databases of the same prefix left by killed test processes are dropped first.
    ///
    /// # Panics
    ///
    /// When `STONETREAD_REQUIRE_MYSQL` is set and the URL is not; when the server cannot be
    /// reached, refuses to create the database, or the migration fails.
    pub async fn create(prefix: &str) -> Option<Self> {
        Self::create_with_clock(prefix, ClockOffset::new()).await
    }

    /// As [`create`](Self::create), with the stores on `clock`: give the same offset to stores
    /// that should share time with others the test made.
    ///
    /// # Panics
    ///
    /// As [`create`](Self::create).
    pub async fn create_with_clock(prefix: &str, clock: ClockOffset) -> Option<Self> {
        Self::make(prefix, clock, None, true).await
    }

    /// As [`create`](Self::create), in a database whose default character set is `charset`
    /// (such as `latin1`): for a test that the schema does not depend on the database's
    /// default.
    ///
    /// # Panics
    ///
    /// As [`create`](Self::create).
    pub async fn create_in_charset(prefix: &str, charset: &str) -> Option<Self> {
        Self::make(prefix, ClockOffset::new(), Some(charset), true).await
    }

    /// An empty database for tests that install a previous schema themselves.
    /// # Panics
    /// As [`create`](Self::create).
    pub async fn empty(prefix: &str) -> Option<Self> {
        Self::make(prefix, ClockOffset::new(), None, false).await
    }

    async fn make(
        prefix: &str,
        clock: ClockOffset,
        charset: Option<&str>,
        migrate: bool,
    ) -> Option<Self> {
        let server = server()?;
        let name = format!(
            "{prefix}_{}",
            stonetread_core::ThreadId::generate()
                .as_str()
                .replace('-', "_")
        );
        let root = sqlx::MySqlPool::connect(&server)
            .await
            .expect("the MySQL test server could not be reached");
        drop_stale(&root, &server, prefix).await;
        let charset =
            charset.map_or_else(String::new, |charset| format!(" CHARACTER SET {charset}"));
        root.execute(sqlx::AssertSqlSafe(format!(
            "CREATE DATABASE `{name}`{charset}"
        )))
        .await
        .expect("the test database could not be created");
        root.close().await;
        let url = format!("{server}/{name}");
        let store = logged_store(&url)
            .await
            .expect("the test database could not be connected to")
            .with_clock(clock.clone());
        // From here on the value exists, so a failed migration still drops the database.
        let database = Self {
            server,
            name,
            clock,
            store,
        };
        if migrate {
            database
                .store
                .migrate()
                .await
                .expect("the schema could not be applied to the test database");
        }
        Some(database)
    }

    /// The store on the database: the first process. A clone shares its pool.
    #[must_use]
    pub fn store(&self) -> MysqlStore {
        self.store.clone()
    }

    /// Another store on the database, on a pool of its own, with the same clock: a second
    /// process, as takeovers and races need.
    ///
    /// # Panics
    ///
    /// When the server cannot be reached.
    pub async fn second_store(&self) -> MysqlStore {
        logged_store(&self.url())
            .await
            .expect("a second pool on the test database could not be opened")
            .with_clock(self.clock.clone())
    }

    /// The clock both stores add to the database's time; `advance` it to let time pass.
    #[must_use]
    pub fn clock(&self) -> &ClockOffset {
        &self.clock
    }

    /// The database's URL, for a test that builds a pool of its own (another session time
    /// zone, a short lock wait).
    #[must_use]
    pub fn url(&self) -> String {
        format!("{}/{}", self.server, self.name)
    }

    /// The database's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let server = self.server.clone();
        let name = self.name.clone();
        // The test's runtime may be ending, or busy in this very call: a thread of its own,
        // with a runtime of its own, runs the drop to the end. A failed try (the server busy
        // with the other tests) is tried again, a bounded number of times.
        let done = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime to drop the test database could not be built");
            runtime.block_on(async {
                let mut last = None;
                for _ in 0..DROP_TRIES {
                    match drop_database(&server, &name).await {
                        Ok(()) => return None,
                        Err(error) => {
                            eprintln!("dropping `{name}` failed, trying again: {error}");
                            last = Some(error.to_string());
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                last
            })
        });
        let failure = match done.join() {
            Ok(None) => return,
            Ok(Some(error)) => {
                format!("the test database `{}` was not dropped: {error}", self.name)
            }
            Err(_) => format!("the test database `{}` was not dropped", self.name),
        };
        // A database left behind fails the test, unless it is failing already.
        if std::thread::panicking() {
            eprintln!("{failure}");
        } else {
            panic!("{failure}");
        }
    }
}

/// The server's URL, or `None` (skipped, said once).
fn server() -> Option<String> {
    let Ok(server) = std::env::var(URL) else {
        assert!(
            std::env::var_os(REQUIRE).is_none(),
            "{REQUIRE} is set but {URL} is not"
        );
        SKIPPED.call_once(|| eprintln!("MySQL tests skipped: {URL} is not set"));
        return None;
    };
    Some(server.trim_end_matches('/').to_owned())
}

/// Drops the databases of this prefix that a test process left behind when it was killed
/// before its drops ran. The UUID v7 in a name says when it was made.
async fn drop_stale(root: &sqlx::MySqlPool, server: &str, prefix: &str) {
    let Ok(names) = sqlx::query_scalar::<_, String>(
        "SELECT schema_name FROM information_schema.schemata WHERE schema_name LIKE ?",
    )
    .bind(format!("{prefix}\\_%"))
    .fetch_all(root)
    .await
    else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    for name in names {
        let Some(uuid) = name.get(prefix.len() + 1..) else {
            continue;
        };
        if made_at(uuid).is_some_and(|made| now.saturating_sub(made) > STALE) {
            // Another test may be dropping it as well; either way it goes.
            let _ = drop_database(server, &name).await;
        }
    }
}

/// When a UUID v7 (written with `_` for `-`) was made: its first 48 bits are milliseconds since
/// the epoch.
fn made_at(uuid: &str) -> Option<Duration> {
    let hex: String = uuid.chars().filter(|c| *c != '_').take(12).collect();
    let millis = u64::from_str_radix(&hex, 16).ok()?;
    (hex.len() == 12).then(|| Duration::from_millis(millis))
}

/// Ends the connections still open on the database, so the drop never waits for a lock one of
/// them holds, and drops it.
/// A store as [`MysqlStore::connect`] makes it, except that sqlx logs its statements as it does
/// by default (each at `DEBUG` on `sqlx::query`), so a test can count the statements a call
/// sends. Test data only: an application's store logs none (`MysqlStore::connect_options`).
async fn logged_store(url: &str) -> stonetread_core::Result<MysqlStore> {
    let options: sqlx::mysql::MySqlConnectOptions = url
        .parse()
        .map_err(|error| stonetread_core::Error::store(format!("MySQL URL: {error}")))?;
    let pool = MysqlStore::pool_options()
        .connect_with(options.timezone(Some("+00:00".to_owned())))
        .await
        .map_err(|error| stonetread_core::Error::store(error.to_string()))?;
    MysqlStore::from_pool(pool).await
}

/// How long a drop waits for a statement still running on the test database before it kills
/// that connection.
const KILL_AFTER: Duration = Duration::from_secs(5);

async fn drop_database(server: &str, name: &str) -> Result<(), sqlx::Error> {
    let pool = sqlx::MySqlPool::connect(server).await?;
    let result = async {
        let open = idle_or_late(&pool, name).await?;
        for id in open {
            // A connection that ended meanwhile is no error.
            let _ = pool
                .execute(sqlx::AssertSqlSafe(format!("KILL {id}")))
                .await;
        }
        pool.execute(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS `{name}`"
        )))
        .await?;
        Ok(())
    }
    .await;
    pool.close().await;
    result
}

/// The connections still on the database, once none of them runs a statement, or after
/// [`KILL_AFTER`]. A test may end while a task of its own still writes (an engine's run
/// finishing, a writer's job): a `KILL` in the middle of that statement is what the server
/// crashed on once (2026-11-16, a run's finish), so a drop waits for the statement to end, and
/// names on stderr a connection it must kill while busy.
///
/// Not `information_schema.processlist`: it converts every session's statement text to
/// utf8mb3 and fails (3854) on one whose parameters, shown in the text, are not (the
/// migrator's binary checksum); and no statement text is read here at all.
async fn idle_or_late(pool: &sqlx::MySqlPool, name: &str) -> Result<Vec<u64>, sqlx::Error> {
    let began = std::time::Instant::now();
    loop {
        let open: Vec<(u64, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT processlist_id, processlist_command, processlist_state \
             FROM performance_schema.threads \
             WHERE processlist_db = ? AND processlist_id <> CONNECTION_ID()",
        )
        .bind(name)
        .fetch_all(pool)
        .await?;
        let busy: Vec<_> = open
            .iter()
            .filter(|(_, command, _)| command.as_deref() != Some("Sleep"))
            .collect();
        if busy.is_empty() {
            return Ok(open.into_iter().map(|(id, ..)| id).collect());
        }
        if began.elapsed() >= KILL_AFTER {
            for (id, command, state) in busy {
                eprintln!(
                    "the test database `{name}` is dropped while connection {id} still runs a \
                     statement ({}, {}): a task outlived its test",
                    command.as_deref().unwrap_or("?"),
                    state.as_deref().unwrap_or("?"),
                );
            }
            return Ok(open.into_iter().map(|(id, ..)| id).collect());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::made_at;

    #[test]
    fn a_uuid_v7_says_when_it_was_made() {
        // 0x01a1e0a1049f ms after the epoch.
        let made = made_at("01a1e0a1_049f_7222_b685_2f2227bd90a5").unwrap();
        assert_eq!(made.as_millis(), 0x01a1_e0a1_049f);
        assert_eq!(made_at("short"), None);
    }
}
