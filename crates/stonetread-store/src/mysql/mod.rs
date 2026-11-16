//! `MysqlStore`: the store on MySQL 9.7, on the schema in `migrations/0001_init.sql`.
//!
//! One method is one transaction. A method that writes for a thread takes the thread's row
//! (`SELECT .. FOR UPDATE`) before any other lock, so the thread's writers take turns, and then
//! the run rows it changes: thread row, then run rows, in every transaction, so no two wait for
//! each other in a cycle. Methods that touch only run rows (`take_over`, `renew_leases`,
//! `release_run`) take no thread row. A deadlock (1213) can still come from two inserters'
//! gap locks, and a lock wait timeout (1205) from a slow holder: either makes the method run
//! its transaction again, a bounded number of times, and is never reported as a lost run.
//!
//! Every time is the store's clock: `UTC_TIMESTAMP(6)` plus the [`ClockOffset`], read once
//! per transaction after the thread row is held, or written into the statement as
//! `UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND`; no column default is relied on.

mod grants;
mod input;
mod own;
mod reads;
mod request;
mod rows;
mod stop;
mod sweeps;
mod tx;
mod writes;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, Executor, SqlSafeStr};
use stonetread_core::{
    AgentKey, Author, CancelOutcome, CancelTarget, ClockOffset, CompactionRecord, Error,
    EventBatch, EventDraft, EventPlan, EventRange, ExpiredQuestion, Fence, Fenced, Grant, GrantId,
    GrantLookup, GrantQuery, InputOutcome, LeaseState, MessageQuery, ModelCallFinish,
    ModelCallRecord, ModelCallStart, NewCompaction, NewGrant, NewRun, ObserverRow, PostQuestion,
    PostedQuestion, Prepared, PruneOutcome, QuestionId, QuestionQuery, QuestionRecord, Release,
    Result, RunFinish, RunFinished, RunPreparation, RunQuery, RunRecord, RunRef, RunRequested,
    RunStartWrite, RunSummary, RunSummaryQuery, StartOutcome, StepInput, StepStart, StepWrite,
    StepWritten, Store, StoreFuture, StoredConversation, StoredEvent, StoredMessage,
    ThreadActivity, ThreadHead, ThreadId, ThreadInput, ThreadRecord, ToolCallQuery, ToolCallRecord,
    ToolCallStart, ToolCallStarted, ToolCallUpdate,
};

/// The schema, applied by [`MysqlStore::migrate`].
const MIGRATION_0001: &str = include_str!("../../migrations/0001_init.sql");

/// Where the applied migrations are recorded. The `st_` prefix keeps it beside the
/// application's own tables (storage.md "앱의 테이블과 한 데이터베이스에 둘 수 있다").
const MIGRATIONS_TABLE: &str = "st_migrations";

/// The connections [`MysqlStore::connect`] opens at most: the engine's 11 with room to spare.
const POOL_SIZE: u32 = 16;

/// The session of every connection of the store's own pool (S-1, S-2, S-7): writes at
/// `READ COMMITTED`, a 2 s lock wait, strict mode with the rest of the modes the schema was
/// checked with (`compose.yaml`).
const SESSION: &str = "SET SESSION transaction_isolation = 'READ-COMMITTED', \
     SESSION innodb_lock_wait_timeout = 2, \
     SESSION sql_mode = 'STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,\
     ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION,ONLY_FULL_GROUP_BY'";

/// How long a method goes on running its transaction again after deadlocks and lock wait
/// timeouts, whatever the tries left: then it is `STORE_FAILED`.
const RETRY_FOR: Duration = Duration::from_secs(6);

/// The version of the last migration this store embeds; a database whose `st_migrations`
/// has less is told to `migrate`.
const LATEST_MIGRATION: i64 = 1;

/// How many times a transaction is run when it meets a deadlock or a lock wait timeout.
const TRIES: u32 = 5;

/// What a method's work ends with: a database error (some of which mean "run it again") or an
/// error of the contract.
pub(crate) enum Failure {
    Db(sqlx::Error),
    Contract(Error),
}

pub(crate) type Res<T> = std::result::Result<T, Failure>;

/// One try of a method's transaction.
type Work<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = Res<T>> + Send + 'a>>;

/// MySQL's error number, for an error the server sent.
fn number(error: &sqlx::Error) -> Option<u16> {
    error
        .as_database_error()
        .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
        .map(sqlx::mysql::MySqlDatabaseError::number)
}

/// MySQL 1213 (deadlock) and 1205 (lock wait timeout): the transaction is run again.
fn runs_again(error: &sqlx::Error) -> bool {
    matches!(number(error), Some(1205 | 1213))
}

/// The pause before try `tried + 1`.
fn pause(tried: u32) -> Duration {
    Duration::from_millis(10 * u64::from(tried))
}

/// Whether a transaction that failed with `error` on try `tried`, begun at `began`, runs
/// again: a deadlock or a lock wait timeout, tries left, and time left (S-2: [`RETRY_FOR`]).
fn again(error: &sqlx::Error, tried: u32, began: std::time::Instant) -> bool {
    runs_again(error) && tried < TRIES && began.elapsed() + pause(tried) < RETRY_FOR
}

/// Logs a transaction about to run again. A deadlock goes to its own target,
/// `stonetread_store::deadlock`, so that it can be watched: with one lock order it comes only
/// from two inserters' gap locks.
fn tell_retry(error: &sqlx::Error, tried: u32) {
    if number(error) == Some(1213) {
        tracing::debug!(target: "stonetread_store::deadlock", %error, tried, "a deadlock: the transaction is run again");
    } else {
        tracing::debug!(%error, tried, "the transaction is run again");
    }
}

/// MySQL errors that say the data will never fit, so that nothing retries them: a value too
/// long (1406), a string not in the column's character set (1366), a number out of range
/// (1264), a JSON document that is not valid (3140) or nested too deep (3157), a value too
/// large for its column (1118, 1153, 3141). The store's checks catch these first; this is the
/// net for what reaches the server anyway.
const NEVER_FITS: [u16; 8] = [1406, 1366, 1264, 3140, 3157, 1118, 1153, 3141];

fn store_failed(error: sqlx::Error) -> Error {
    if number(&error).is_some_and(|number| NEVER_FITS.contains(&number)) {
        return Error::invalid_argument(format!("MySQL refused the value: {error}"))
            .with_source(error);
    }
    Error::store(format!("MySQL: {error}")).with_source(error)
}

/// The prepared statements each connection of [`MysqlStore::connect_options`] keeps (sqlx's
/// statement cache): the store's texts in steady use, lists sent at power-of-two lengths
/// (F5 of the performance review), and room to spare. A process holds at most
/// `pool size × STATEMENT_CACHE` on the server.
const STATEMENT_CACHE: usize = 128;

/// The store on MySQL. A clone is a second handle on the same pool.
#[derive(Clone)]
pub struct MysqlStore {
    pool: MySqlPool,
    clock: ClockOffset,
    /// Thread row ids by key: a thread row is never removed, so an id never goes stale.
    threads: Arc<Mutex<HashMap<ThreadId, u64>>>,
}

impl fmt::Debug for MysqlStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MysqlStore")
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl MysqlStore {
    /// Connects a pool of up to 16 connections to `url`
    /// (`mysql://user:password@host:port/database`), made with [`pool_options`](Self::pool_options):
    /// every connection in UTC, at `READ COMMITTED`, with a 2 s lock wait and strict mode. The
    /// schema is not applied: call [`migrate`](Self::migrate) when the application decides to.
    /// The engine holds up to 11 connections at once (8 write jobs and 3 more). sqlx logs no
    /// statement of this pool ([`connect_options`](Self::connect_options)).
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = Self::pool_options()
            .connect_with(Self::connect_options(url)?)
            .await
            .map_err(store_failed)?;
        Self::from_pool(pool).await
    }

    /// The connect options of the store's own pool for `url`, for an application that makes
    /// the pool itself with [`pool_options`](Self::pool_options): the session in UTC, and
    /// sqlx's statement logging off, slow statements included. sqlx logs a statement only with
    /// its whole text, and the store's statements carry people's messages, answers and event
    /// payloads (the write cycle writes them into its script as hex literals): with sqlx's
    /// defaults, every statement goes to the `sqlx::query` target at `DEBUG` and one that
    /// takes over a second at `WARN`, text and all. Each connection keeps at most 128
    /// prepared statements on the server, so a process holds at most `pool size × 128` of
    /// them (2,048 with the store's pool of 16); the server's `max_prepared_stmt_count`
    /// (16,382 by default) bounds them across all its clients. The
    /// options are sqlx's own, so an
    /// application may change them further (a TLS mode, say); their `Debug` is sqlx's too and
    /// shows the password, so they are not for a log. The store's own `Debug` and its errors
    /// show no part of the URL.
    ///
    /// # Errors
    ///
    /// `STORE_FAILED` when `url` is not a MySQL URL.
    pub fn connect_options(url: &str) -> Result<MySqlConnectOptions> {
        let options: MySqlConnectOptions = url
            .parse()
            .map_err(|error| Error::store(format!("MySQL URL: {error}")))?;
        Ok(options
            .timezone(Some("+00:00".to_owned()))
            .statement_cache_capacity(STATEMENT_CACHE)
            .disable_statement_logging())
    }

    /// The options of the store's own pool, for an application that makes the pool itself (a
    /// size of its own, say) and gives it to [`from_pool`](Self::from_pool). Each connection
    /// gets its session settings when it opens: `READ COMMITTED` (no gap locks, so threads never wait
    /// for each other; `conversation` takes its own `REPEATABLE READ` snapshot), a 2 s lock
    /// wait (a write cycle never waits long on a row; a wait that ends is tried again, up to
    /// 6 s), and strict mode (a value that does not fit is refused, never cut). No ping before
    /// each use (one round trip per write cycle stays one; sqlx still pings a connection when
    /// it goes back to the pool, off the caller's path); connections are renewed after 10
    /// minutes idle and 30 minutes of life. What sqlx logs is set on the connect options, not
    /// here: connect the pool with [`connect_options`](Self::connect_options)
    /// (`MysqlStore::pool_options().max_connections(32).connect_with(MysqlStore::connect_options(url)?)`),
    /// or its statements are logged with their text.
    #[must_use]
    pub fn pool_options() -> MySqlPoolOptions {
        MySqlPoolOptions::new()
            .max_connections(POOL_SIZE)
            .test_before_acquire(false)
            .idle_timeout(Some(Duration::from_mins(10)))
            .max_lifetime(Some(Duration::from_mins(30)))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    conn.execute(SESSION).await?;
                    Ok(())
                })
            })
    }

    /// A store on a pool the application made. The store does not trust a pool it did not
    /// make: it checks on one connection that the session is strict (`STRICT_TRANS_TABLES` or
    /// `STRICT_ALL_TABLES`: in a non-strict session MySQL cuts a value that does not fit, and
    /// two keys can become one) and refuses the pool with `INVALID_ARGUMENT` otherwise.
    ///
    /// What it does not set on someone else's sessions, the pool should have, as
    /// [`pool_options`](Self::pool_options) gives it: `READ COMMITTED` (at `REPEATABLE READ`
    /// the store is still correct, but its locking reads take gap locks that make threads wait
    /// for each other; the write cycle and `conversation` set their own level for their
    /// transaction), a lock wait of about 2 s, and room for the engine's 11 connections. The time zone does not
    /// matter: the store writes and compares only `UTC_TIMESTAMP(6)` and `DATETIME` columns.
    ///
    /// Nor can the store see what sqlx logs: that is the pool's connect options. Connect it
    /// with statement logging off (`MySqlConnectOptions::disable_statement_logging()`, as
    /// [`connect_options`](Self::connect_options) does). With sqlx's defaults every statement
    /// is logged at `DEBUG` and one over a second at `WARN` (target `sqlx::query`), each with
    /// its whole text, and the store's statements carry people's messages, answers and event
    /// payloads; sqlx has no setting that logs a slow statement without its text.
    ///
    /// The store leaves user variables on the connections it uses (the write cycle's
    /// `@ok<i>`, `@last<i>`, `@run<i>`, `@row<i>`, `@thread<i>`) and `LAST_INSERT_ID()`; it sets
    /// each before it reads it. An application that shares the pool sees them.
    pub async fn from_pool(pool: MySqlPool) -> Result<Self> {
        let mode: String = sqlx::query_scalar("SELECT @@SESSION.sql_mode")
            .fetch_one(&pool)
            .await
            .map_err(store_failed)?;
        let strict = mode
            .split(',')
            .any(|flag| matches!(flag, "STRICT_TRANS_TABLES" | "STRICT_ALL_TABLES"));
        if !strict {
            return Err(Error::invalid_argument(format!(
                "the pool's sessions are not strict (sql_mode `{mode}`): give the store a pool \
                 whose sessions have STRICT_TRANS_TABLES, as MysqlStore::pool_options() makes"
            )));
        }
        Ok(Self {
            pool,
            clock: ClockOffset::new(),
            threads: Arc::default(),
        })
    }

    /// The same store with its clock moved by `clock` (T2). Give the same offset to every
    /// handle that should share time.
    #[must_use]
    pub fn with_clock(mut self, clock: ClockOffset) -> Self {
        self.clock = clock;
        self
    }

    /// Applies the embedded migrations that are not applied yet, with sqlx's migrator, which
    /// records them in `st_migrations`.
    pub async fn migrate(&self) -> Result<()> {
        let migration = Migration::new(
            LATEST_MIGRATION,
            Cow::Borrowed("init"),
            MigrationType::Simple,
            AssertSqlSafe(MIGRATION_0001).into_sql_str(),
            false,
        );
        let mut migrator = Migrator::with_migrations(vec![migration]);
        migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
        migrator
            .run(&self.pool)
            .await
            .map_err(|error| Error::store(format!("migration: {error}")).with_source(error))
    }

    /// The pool, for an application that shares it. The store leaves user variables and
    /// `LAST_INSERT_ID()` on its connections (see [`from_pool`](Self::from_pool)).
    #[must_use]
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    fn remember_thread(&self, thread_id: &ThreadId, id: u64) {
        self.threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(thread_id.clone(), id);
    }

    /// The thread's row id, from memory or read without a lock; `None` when it does not exist.
    async fn thread_row_id(&self, thread_id: &ThreadId) -> Res<Option<u64>> {
        let known = self
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(thread_id)
            .copied();
        if known.is_some() {
            return Ok(known);
        }
        let id: Option<u64> = sqlx::query_scalar("SELECT id FROM st_threads WHERE thread_key = ?")
            .bind(thread_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        if let Some(id) = id {
            self.remember_thread(thread_id, id);
        }
        Ok(id)
    }

    /// Runs a method's transaction, again when it met a deadlock or a lock wait timeout.
    /// A database error as the store's error. A missing table (1146) or column (1054) is
    /// looked into, on this failure path only: when the schema is not applied, or older than
    /// this store's migrations, the error says to call [`migrate`](Self::migrate).
    async fn failed(&self, error: sqlx::Error) -> Error {
        if !matches!(number(&error), Some(1146 | 1054)) {
            return store_failed(error);
        }
        let applied: std::result::Result<Option<i64>, sqlx::Error> =
            sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT MAX(version) FROM {MIGRATIONS_TABLE} WHERE success = 1"
            )))
            .fetch_one(&self.pool)
            .await;
        let what = error
            .as_database_error()
            .map_or_else(String::new, |found| found.message().to_owned());
        let told = match applied {
            Ok(Some(version)) if version >= LATEST_MIGRATION => return store_failed(error),
            Ok(Some(version)) => format!(
                "the StoneTread schema of this database is older than this store ({what}; \
                 migration {version} of {LATEST_MIGRATION} applied): call `migrate()` on \
                 the store before it is used"
            ),
            _ => format!(
                "the StoneTread schema is not applied to this database ({what}): call \
                 `migrate()` on the store once before the first use"
            ),
        };
        Error::store(told).with_source(error)
    }

    async fn retry<'a, T>(&'a self, mut work: impl FnMut() -> Work<'a, T>) -> Result<T> {
        let began = std::time::Instant::now();
        let mut tried = 0;
        loop {
            tried += 1;
            match work().await {
                Ok(value) => return Ok(value),
                Err(Failure::Contract(error)) => return Err(error),
                Err(Failure::Db(error)) if again(&error, tried, began) => {
                    tell_retry(&error, tried);
                    tokio::time::sleep(pause(tried)).await;
                }
                Err(Failure::Db(error)) => return Err(self.failed(error).await),
            }
        }
    }
}

impl Store for MysqlStore {
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        Box::pin(async move {
            self.retry(|| {
                Box::pin(async move {
                    let now: DateTime<Utc> =
                        sqlx::query_scalar("SELECT UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND")
                            .bind(self.clock.micros())
                            .fetch_one(&self.pool)
                            .await?;
                    Ok(now)
                })
            })
            .await
        })
    }

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(async move {
            crate::checks::new_run(&request)?;
            self.retry(|| Box::pin(request::request_run(self, request.clone(), plan)))
                .await
        })
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async move {
            crate::checks::input(&input)?;
            self.retry(|| Box::pin(input::record_input(self, input.clone(), plan)))
                .await
        })
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            crate::checks::target(&target, client_tool_timeout)?;
            self.retry(|| {
                Box::pin(stop::cancel(
                    self,
                    target.clone(),
                    client_tool_timeout,
                    plan,
                ))
            })
            .await
        })
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        Box::pin(async move {
            crate::checks::runs(runs)?;
            self.retry(|| Box::pin(reads::cancel_requests(self, runs)))
                .await
        })
    }

    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(async move {
            thread_id.validate()?;
            question_id.validate()?;
            crate::checks::duration("the client tool timeout", client_tool_timeout)?;
            self.retry(|| {
                Box::pin(stop::expire_question(
                    self,
                    thread_id,
                    question_id,
                    client_tool_timeout,
                    plan,
                ))
            })
            .await
        })
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::start(&start)?;
            self.retry(|| Box::pin(own::start_run(self, run, start.clone())))
                .await
        })
    }

    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::lease(lease_owner, lease_duration)?;
            self.retry(|| Box::pin(own::take_over(self, run, lease_owner, lease_duration)))
                .await
        })
    }

    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        Box::pin(async move {
            crate::checks::renewals(lease_owner, runs, lease_duration)?;
            self.retry(|| Box::pin(own::renew_leases(self, lease_owner, runs, lease_duration)))
                .await
        })
    }

    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            stonetread_core::limits::check_lease_owner(lease_owner)?;
            self.retry(|| Box::pin(own::release_run(self, run, lease_owner, attempt, how)))
                .await
        })
    }

    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::preparation(&preparation)?;
            self.retry(|| Box::pin(writes::prepare_run(self, run, fence, preparation.clone())))
                .await
        })
    }

    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_start(&step.model_call)?;
            self.retry(|| Box::pin(writes::begin_step(self, run, fence, step.clone())))
                .await
        })
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::step(&step)?;
            self.retry(|| Box::pin(writes::write_step(self, run, fence, step.clone())))
                .await
        })
    }

    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::starts(&calls)?;
            self.retry(|| Box::pin(writes::start_tool_calls(self, run, fence, calls.clone())))
                .await
        })
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::updates(&updates)?;
            crate::checks::events(&events)?;
            self.retry(|| {
                Box::pin(writes::update_tool_calls(
                    self,
                    run,
                    fence,
                    updates.clone(),
                    events.clone(),
                ))
            })
            .await
        })
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::post(&post)?;
            self.retry(|| Box::pin(writes::post_question(self, run, fence, post.clone())))
                .await
        })
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        Box::pin(async move {
            crate::checks::batches(&batches)?;
            writes::flush_events(self, batches).await
        })
    }

    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::compaction(&compaction)?;
            self.retry(|| {
                Box::pin(writes::save_compaction(
                    self,
                    run,
                    fence,
                    compaction.clone(),
                ))
            })
            .await
        })
    }

    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_start(&call)?;
            self.retry(|| Box::pin(writes::start_model_call(self, run, fence, call.clone())))
                .await
        })
    }

    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_finish(Some(&finish))?;
            self.retry(|| Box::pin(writes::finish_model_call(self, run, fence, finish.clone())))
                .await
        })
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::finish(&finish)?;
            self.retry(|| Box::pin(writes::finish_run(self, run, fence, finish.clone(), plan)))
                .await
        })
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(async move {
            self.retry(|| Box::pin(sweeps::startable_runs(self, limit)))
                .await
        })
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(async move {
            crate::checks::duration("the grace", grace)?;
            self.retry(|| Box::pin(sweeps::expired_leases(self, grace, limit)))
                .await
        })
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>> {
        Box::pin(async move {
            self.retry(|| Box::pin(sweeps::expired_questions(self, limit)))
                .await
        })
    }

    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>> {
        Box::pin(async move {
            crate::checks::duration("the age of an event to prune", older_than)?;
            self.retry(|| Box::pin(sweeps::threads_to_prune(self, older_than, limit)))
                .await
        })
    }

    fn prune_events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        Box::pin(async move {
            thread_id.validate()?;
            crate::checks::duration("the age of an event to prune", older_than)?;
            self.retry(|| Box::pin(sweeps::prune_events(self, thread_id, older_than, max_rows)))
                .await
        })
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        Box::pin(async move {
            self.retry(|| Box::pin(sweeps::due_observers(self, limit)))
                .await
        })
    }

    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer(observer)?;
            crate::checks::duration("an observer's hold", hold_for)?;
            self.retry(|| Box::pin(sweeps::claim_observer(self, run, observer, hold_for)))
                .await
        })
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer(observer)?;
            self.retry(|| Box::pin(sweeps::observer_delivered(self, run, observer)))
                .await
        })
    }

    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer_failure(observer, error, retry_in)?;
            self.retry(|| {
                Box::pin(sweeps::observer_failed(
                    self, run, observer, error, retry_in,
                ))
            })
            .await
        })
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        Box::pin(async move {
            self.retry(|| Box::pin(sweeps::undelivered_observers(self)))
                .await
        })
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        Box::pin(async move {
            crate::checks::lookup(lookup)?;
            self.retry(|| Box::pin(grants::find_grant(self, lookup)))
                .await
        })
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        Box::pin(async move { self.retry(|| Box::pin(grants::grants(self, query))).await })
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        Box::pin(async move {
            self.retry(|| Box::pin(grants::put_grant(self, grant.clone())))
                .await
        })
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            by.validate()?;
            self.retry(|| Box::pin(grants::revoke_grant(self, grant_id, by)))
                .await
        })
    }

    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(reads::thread(self, thread_id)))
                .await
        })
    }

    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(reads::conversation(self, thread_id)))
                .await
        })
    }

    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>> {
        Box::pin(async move {
            crate::checks::threads(thread_ids)?;
            self.retry(|| Box::pin(reads::thread_heads(self, thread_ids)))
                .await
        })
    }

    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(sweeps::thread_activity(self, thread_id)))
                .await
        })
    }

    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(stop::archive_thread(self, thread_id)))
                .await
        })
    }

    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(stop::delete_thread(self, thread_id, plan)))
                .await
        })
    }

    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| Box::pin(stop::purge_thread(self, thread_id, max_rows)))
                .await
        })
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            self.retry(|| Box::pin(reads::run(self, run))).await
        })
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        Box::pin(async move {
            query.thread_id.validate()?;
            self.retry(|| Box::pin(reads::runs(self, query))).await
        })
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            query.thread_id.validate()?;
            self.retry(|| Box::pin(reads::messages(self, query))).await
        })
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        Box::pin(async move {
            crate::checks::calls_query(query)?;
            self.retry(|| Box::pin(reads::tool_calls(self, query)))
                .await
        })
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        Box::pin(async move {
            crate::checks::questions_query(query)?;
            self.retry(|| Box::pin(reads::questions(self, query))).await
        })
    }

    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        Box::pin(async move {
            thread_id.validate()?;
            agent.validate()?;
            self.retry(|| Box::pin(reads::latest_compaction(self, thread_id, agent)))
                .await
        })
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            self.retry(|| Box::pin(reads::model_calls(self, run))).await
        })
    }

    fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            thread_id.validate()?;
            self.retry(|| {
                Box::pin(reads::events(
                    self,
                    thread_id,
                    after_seq,
                    through_seq,
                    limit,
                ))
            })
            .await
        })
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        Box::pin(async move {
            crate::checks::summaries(query)?;
            self.retry(|| Box::pin(reads::run_summaries(self, query)))
                .await
        })
    }
}
