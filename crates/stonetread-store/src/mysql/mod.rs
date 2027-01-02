//! `MysqlStore`: the store on MySQL 9.7, on the schema in `migrations/0001_init.sql`.
//!
//! Each conversation and each standalone operation has its own execution scope. A writer
//! takes the scope row (`SELECT .. FOR UPDATE`) before the run rows it changes. Lease-only
//! operations (`take_over`, `renew_leases`, `release_run`) lock only run rows. Two inserts
//! can still deadlock on gap locks (1213), and a slow lock holder can cause a timeout (1205).
//! The store retries those transactions a bounded number of times.
//!
//! The transaction clock is `UTC_TIMESTAMP(6)` plus the [`ClockOffset`], read after the
//! scope row is locked or evaluated in the SQL statement.

pub(crate) mod agents;
mod dispatch;
mod grants;
mod input;
pub(crate) mod jobs;
mod migrations;
mod own;
mod reads;
mod reconcile;
mod request;
mod retention;
mod rows;
mod stop;
mod sweeps;
mod team;
mod tx;
mod usage;
mod writes;

use std::fmt;
use std::time::Duration;

use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, Executor};
use stonetread_core::store::RunAdmission;
use stonetread_core::{
    AgentKey, Author, CancelOutcome, CancelTarget, ClockOffset, CompactionRecord, Error,
    EventBatch, EventDraft, EventPlan, EventRange, ExecutionScope, ExpiredQuestion, Fence, Fenced,
    Grant, GrantId, GrantLookup, GrantQuery, InputOutcome, LeaseState, MessageQuery,
    ModelCallFinish, ModelCallRecord, ModelCallStart, NewCompaction, NewGrant, NewRun, ObserverRow,
    PostQuestion, PostedQuestion, Prepared, PruneOutcome, QuestionId, QuestionQuery,
    QuestionRecord, Release, ResponseRecorded, Result, RunFinish, RunFinished, RunId,
    RunPreparation, RunQuery, RunRecord, RunRef, RunRequested, RunStartWrite, RunSummary,
    RunSummaryQuery, StartOutcome, StepInput, StepStart, StepWrite, StepWritten, Store,
    StoreFuture, StoredConversation, StoredEvent, StoredMessage, SubagentPark, ThreadActivity,
    ThreadHead, ThreadInput, ThreadRecord, ToolCallQuery, ToolCallRecord, ToolCallStart,
    ToolCallStarted, ToolCallUpdate,
};
use time::UtcDateTime;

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

const INITIAL_MIGRATION: i64 = 1;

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

fn read_only(error: &sqlx::Error) -> bool {
    number(error) == Some(1836)
        || (number(error) == Some(1290)
            && error.to_string().to_ascii_lowercase().contains("read-only"))
}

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
                    let read_only: bool = sqlx::query_scalar("SELECT @@GLOBAL.read_only")
                        .fetch_one(&mut *conn)
                        .await?;
                    if read_only {
                        return Err(sqlx::Error::Protocol(
                            "the configured MySQL primary is read-only".into(),
                        ));
                    }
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
        migrations::apply(&self.pool).await
    }

    /// The pool, for an application that shares it. The store leaves user variables and
    /// `LAST_INSERT_ID()` on its connections (see [`from_pool`](Self::from_pool)).
    #[must_use]
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    /// Resolve the public key on the connection performing the operation. Numeric row IDs
    /// can refer to a different scope after a restored database replaces a primary.
    async fn scope_row_id(
        conn: &mut sqlx::MySqlConnection,
        scope: &ExecutionScope,
    ) -> Res<Option<u64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM st_execution_scopes WHERE scope_key = ?")
                .bind(scope.storage_key())
                .fetch_optional(conn)
                .await?,
        )
    }

    /// A missing table in an uninitialized database tells the caller to run `migrate`.
    async fn failed(&self, error: sqlx::Error) -> Error {
        if read_only(&error) {
            // A demoted server may still answer ping. Evict idle connections on this
            // signal; the next operation resolves the configured primary endpoint again.
            // A failed operation can have an uncertain commit and is not blindly replayed.
            // The transaction drops its connection through sqlx's asynchronous return
            // path. Waiting briefly for the first handle also works on a one-connection pool.
            if let Ok(Ok(mut returned)) =
                tokio::time::timeout(Duration::from_secs(1), self.pool.acquire()).await
            {
                returned.close_on_drop();
            }
            for _ in 0..self.pool.num_idle() {
                let Some(mut connection) = self.pool.try_acquire() else {
                    break;
                };
                connection.close_on_drop();
            }
        }
        if number(&error) != Some(1146) {
            return store_failed(error);
        }
        let initialized: std::result::Result<bool, sqlx::Error> =
            sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS (SELECT 1 FROM {MIGRATIONS_TABLE} WHERE version = ? AND success = 1)"
            )))
            .bind(INITIAL_MIGRATION)
            .fetch_one(&self.pool)
            .await;
        match initialized {
            Ok(false) => {}
            Err(ref migration_error) if number(migration_error) == Some(1146) => {}
            _ => return store_failed(error),
        }
        let what = error
            .as_database_error()
            .map_or_else(String::new, |found| found.message().to_owned());
        Error::store(format!(
            "the StoneTread schema is not applied to this database ({what}): call \
             `migrate()` on the store once before the first use"
        ))
        .with_source(error)
    }

    /// Retries a transaction when it met a deadlock or a lock wait timeout.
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
    fn team_store(&self) -> Option<&dyn stonetread_core::TeamStore> {
        Some(self)
    }
    fn now(&self) -> StoreFuture<'_, UtcDateTime> {
        Box::pin(async move {
            self.retry(|| {
                Box::pin(async move {
                    let now: time::OffsetDateTime =
                        sqlx::query_scalar("SELECT UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND")
                            .bind(self.clock.micros())
                            .fetch_one(&self.pool)
                            .await?;
                    Ok(now.into())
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
            if request.request.team.is_some() {
                return Err(stonetread_core::Error::invalid_argument(
                    "team runs require admit_team_run",
                ));
            }
            crate::checks::new_run(&request)?;
            self.retry(|| Box::pin(request::request_run(self, request.clone(), plan)))
                .await
        })
    }

    fn dispatch_input<'a>(
        &'a self,
        input: ThreadInput,
        routes: std::collections::BTreeMap<
            stonetread_core::MessageId,
            stonetread_core::DispatchPlan,
        >,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async move {
            crate::checks::input(&input)?;
            input.scope.validate_conversation()?;
            self.retry(|| Box::pin(dispatch::batch(self, input.clone(), &routes, events)))
                .await
        })
    }
    fn record_dispatch<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        message: stonetread_core::Message,
        plan: stonetread_core::DispatchPlan,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, stonetread_core::DispatchAdmission> {
        Box::pin(async move {
            let record = crate::dispatch::Record::new(thread, &message, &plan)?;
            self.retry(|| {
                Box::pin(dispatch::admit(
                    self,
                    record.clone(),
                    message.clone(),
                    events,
                ))
            })
            .await
        })
    }

    fn dispatch_snapshot<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        id: &'a stonetread_core::MessageId,
    ) -> StoreFuture<'a, stonetread_core::DispatchSnapshot> {
        Box::pin(async move {
            thread.validate()?;
            id.validate()?;
            self.retry(|| Box::pin(dispatch::snapshot(self, thread, id)))
                .await
        })
    }

    fn request_tool_invocation<'a>(
        &'a self,
        input: stonetread_core::ToolInvocation,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(async move {
            input.validate()?;
            self.retry(|| Box::pin(request::invoke(self, &input, plan)))
                .await
        })
    }

    fn tool_invocation<'a>(
        &'a self,
        root: &'a RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::ToolInvocation>> {
        Box::pin(async move {
            root.validate()?;
            self.retry(|| Box::pin(request::invocation(self, root)))
                .await
        })
    }

    fn accept_external_message<'a>(
        &'a self,
        request: stonetread_core::ExternalMessageAdmission,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, stonetread_core::ExternalMessageAccepted> {
        Box::pin(async move {
            let admission = crate::receipt::ExternalInput::prepare(request)?;
            self.retry(|| Box::pin(request::accept_external_message(self, &admission, plan)))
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

    fn record_answer_once<'a>(
        &'a self,
        input: ThreadInput,
        request_id: &'a str,
        submitted: &'a [stonetread_core::Answer],
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<InputOutcome>> {
        Box::pin(async move {
            let key = crate::receipt::Control::answers(&input, request_id, submitted)?;
            self.retry(|| {
                Box::pin(input::answer_once(
                    self,
                    input.clone(),
                    &key,
                    &submitted[0].question_id,
                    plan,
                ))
            })
            .await
        })
    }

    fn supports_delegated_approvals(&self) -> bool {
        true
    }

    fn finish_response<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
        end: stonetread_core::ResponseEnd,
    ) -> StoreFuture<'a, stonetread_core::ResponseEnd> {
        Box::pin(async move {
            crate::receipt::check_end(scope, request, &end)?;
            self.retry(|| Box::pin(input::finish_response(self, scope, request, &end)))
                .await
        })
    }

    fn record_response<'a>(
        &'a self,
        input: ThreadInput,
        agent: AgentKey,
        candidate_run_id: RunId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ResponseRecorded> {
        Box::pin(async move {
            let mut input = input;
            let response =
                crate::receipt::ResponseInput::prepare(&mut input, agent, candidate_run_id)?;
            self.retry(|| Box::pin(input::record_response(self, input.clone(), &response, plan)))
                .await
        })
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        self.cancel_observed(target, client_tool_timeout, plan, &[])
    }

    fn supports_stop_observers(&self) -> bool {
        true
    }

    fn cancel_observed<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
        observers: &'a [String],
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            crate::checks::target(&target, client_tool_timeout)?;
            crate::checks::stop_observers(observers)?;
            self.retry(|| {
                Box::pin(stop::cancel(
                    self,
                    target.clone(),
                    client_tool_timeout,
                    plan,
                    observers,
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
        scope: &'a ExecutionScope,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(async move {
            scope.validate()?;
            question_id.validate()?;
            crate::checks::duration("the client tool timeout", client_tool_timeout)?;
            self.retry(|| {
                Box::pin(stop::expire_question(
                    self,
                    scope,
                    question_id,
                    client_tool_timeout,
                    plan,
                ))
            })
            .await
        })
    }

    fn withdraw_approval<'a>(
        &'a self,
        run: &'a RunRef,
        expected: &'a stonetread_core::PendingQuestion,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async move {
            crate::checks::run(run)?;
            expected.id.validate()?;
            crate::checks::duration("the client tool timeout", client_tool_timeout)?;
            self.retry(|| {
                Box::pin(stop::withdraw_approval(
                    self,
                    run,
                    expected,
                    client_tool_timeout,
                    plan,
                ))
            })
            .await
        })
    }

    fn reconcile_retry<'a>(
        &'a self,
        target: &'a stonetread_core::store::RetryTarget,
        observation: &'a stonetread_core::store::ToolObservation,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async move {
            crate::checks::retry_target(target, client_tool_timeout)?;
            self.retry(|| {
                Box::pin(reconcile::record(
                    self,
                    target,
                    observation,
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

    fn park_subagents<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        park: SubagentPark,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::park(&park)?;
            self.retry(|| Box::pin(writes::park_subagents(self, run, fence, park.clone())))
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

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ExecutionScope, QuestionId)>> {
        Box::pin(async move {
            self.retry(|| Box::pin(sweeps::expired_questions(self, limit)))
                .await
        })
    }

    fn threads_to_prune(
        &self,
        older_than: Duration,
        limit: u32,
    ) -> StoreFuture<'_, Vec<ExecutionScope>> {
        Box::pin(async move {
            crate::checks::duration("the age of an event to prune", older_than)?;
            self.retry(|| Box::pin(sweeps::threads_to_prune(self, older_than, limit)))
                .await
        })
    }

    fn prune_events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        Box::pin(async move {
            scope.validate()?;
            crate::checks::duration("the age of an event to prune", older_than)?;
            self.retry(|| Box::pin(sweeps::prune_events(self, scope, older_than, max_rows)))
                .await
        })
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        Box::pin(async move {
            Ok(self
                .retry(|| Box::pin(sweeps::due_observers(self, None, limit)))
                .await?
                .into_iter()
                .map(|(row, _)| row)
                .collect())
        })
    }

    fn due_observers_for<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<ObserverRow>> {
        Box::pin(async move {
            Ok(self
                .due_observer_times(names, limit)
                .await?
                .into_iter()
                .map(|(row, _)| row)
                .collect())
        })
    }
    fn due_observer_times<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<(ObserverRow, Option<time::UtcDateTime>)>> {
        Box::pin(async move {
            for name in names {
                crate::checks::observer(name)?;
            }
            if names.is_empty() || limit == 0 {
                return Ok(Vec::new());
            }
            self.retry(|| Box::pin(sweeps::due_observers(self, Some(names), limit)))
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

    fn grant_approver<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        grant_id: GrantId,
    ) -> StoreFuture<'a, Option<Author>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            self.retry(|| Box::pin(grants::grant_approver(self, scope, agent, grant_id)))
                .await
        })
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        Box::pin(async move {
            query.validate()?;
            self.retry(|| Box::pin(grants::grants(self, query))).await
        })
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

    fn thread<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, Option<ThreadRecord>> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(reads::thread(self, scope))).await
        })
    }

    fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| {
                Box::pin(async {
                    let state: Option<Option<serde_json::Value>> = sqlx::query_scalar(
                        "SELECT state FROM st_execution_scopes WHERE scope_key = ?",
                    )
                    .bind(scope.storage_key())
                    .fetch_optional(&self.pool)
                    .await?;
                    Ok(state.flatten())
                })
            })
            .await
        })
    }

    fn conversation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, StoredConversation> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(reads::conversation(self, scope)))
                .await
        })
    }

    fn thread_heads<'a>(
        &'a self,
        thread_ids: &'a [ExecutionScope],
    ) -> StoreFuture<'a, Vec<ThreadHead>> {
        Box::pin(async move {
            crate::checks::threads(thread_ids)?;
            self.retry(|| Box::pin(reads::thread_heads(self, thread_ids)))
                .await
        })
    }

    fn thread_usage<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        by: &'a Author,
    ) -> StoreFuture<'a, stonetread_core::ThreadUsage> {
        Box::pin(async move {
            thread.validate()?;
            by.validate()?;
            self.retry(|| Box::pin(usage::thread_usage(self, thread, by, None)))
                .await
        })
    }

    fn task_journal<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        task_id: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<stonetread_core::store::TaskJournal>> {
        Box::pin(async move {
            thread.validate()?;
            by.validate()?;
            let report = self
                .retry(|| Box::pin(usage::thread_usage(self, thread, by, Some(task_id))))
                .await?;
            Ok(report.into_task_journal(task_id))
        })
    }

    fn thread_activity<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, ThreadActivity> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(sweeps::thread_activity(self, scope)))
                .await
        })
    }

    fn archive_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(stop::archive_thread(self, scope, plan)))
                .await
        })
    }

    fn delete_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(stop::delete_thread(self, scope, plan)))
                .await
        })
    }

    fn prune_history(
        &self,
        inactive_grants_before: Option<time::UtcDateTime>,
        completed_model_calls_before: Option<time::UtcDateTime>,
        max_rows: u32,
    ) -> StoreFuture<'_, u32> {
        Box::pin(async move {
            crate::checks::cleanup_batch("history cleanup", max_rows)?;
            self.retry(|| {
                Box::pin(retention::prune_history(
                    self,
                    inactive_grants_before,
                    completed_model_calls_before,
                    max_rows,
                ))
            })
            .await
        })
    }

    fn purge_standalone<'a>(
        &'a self,
        root: &'a RunId,
        finished_before: UtcDateTime,
        max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            root.validate()?;
            crate::checks::cleanup_batch("standalone purge", max_rows)?;
            self.retry(|| {
                Box::pin(stop::purge_standalone(
                    self,
                    root,
                    finished_before,
                    max_rows,
                ))
            })
            .await
        })
    }

    fn purge_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(stop::purge_thread(self, scope, max_rows)))
                .await
        })
    }

    fn run_admission<'a>(
        &'a self,
        run: &'a RunRef,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, RunAdmission> {
        Box::pin(async move {
            crate::checks::run(run)?;
            agent.validate()?;
            self.retry(|| Box::pin(reads::run_admission(self, run, agent)))
                .await
        })
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            self.retry(|| Box::pin(reads::run(self, run))).await
        })
    }

    fn run_event_range<'a>(
        &'a self,
        run: &'a RunRef,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<stonetread_core::store::RunEventRange>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            by.validate()?;
            if run
                .scope
                .standalone_root()
                .is_some_and(stonetread_core::ToolInvocation::is_root)
            {
                return Ok(None);
            }
            self.retry(|| Box::pin(reads::run_event_range(self, run, by)))
                .await
        })
    }

    fn progress_rows<'a>(
        &'a self,
        runs: &'a [RunRef],
    ) -> StoreFuture<'a, Vec<(RunRecord, Vec<QuestionRecord>)>> {
        Box::pin(async move {
            crate::checks::runs(runs)?;
            self.retry(|| Box::pin(reads::progress_rows(self, runs)))
                .await
        })
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        Box::pin(async move {
            query.scope.validate()?;
            if let Some(id) = &query.agent {
                id.validate()?;
            }
            self.retry(|| Box::pin(reads::runs(self, query))).await
        })
    }

    fn dispatch_links<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        inputs: &'a [stonetread_core::MessageId],
    ) -> StoreFuture<'a, Vec<(RunId, stonetread_core::MessageId)>> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(reads::dispatch_links(self, scope, inputs)))
                .await
        })
    }

    fn response_boundary<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::store::ResponseBoundary>> {
        Box::pin(async move {
            scope.validate()?;
            request.validate()?;
            self.retry(|| Box::pin(input::response_boundary(self, scope, request)))
                .await
        })
    }

    fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a RunId,
    ) -> StoreFuture<'a, Option<RunId>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            asking.validate()?;
            self.retry(|| Box::pin(reads::first_continuation(self, scope, agent, asking)))
                .await
        })
    }

    fn message_tails<'a>(
        &'a self,
        threads: &'a [stonetread_core::ThreadId],
    ) -> StoreFuture<'a, Vec<stonetread_core::store::MessageTail>> {
        Box::pin(async move {
            crate::checks::message_tails(threads)?;
            self.retry(|| Box::pin(reads::message_tails(self, threads)))
                .await
        })
    }

    fn public_messages<'a>(
        &'a self,
        keys: &'a [(stonetread_core::ThreadId, stonetread_core::MessageId)],
    ) -> StoreFuture<'a, Vec<Option<StoredMessage>>> {
        Box::pin(async move {
            crate::checks::public_messages(keys)?;
            self.retry(|| Box::pin(reads::public_messages(self, keys)))
                .await
        })
    }

    fn supports_public_id_hint(&self) -> bool {
        true
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            crate::checks::messages_query(query)?;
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

    fn question_candidates<'a>(
        &'a self,
        query: &'a stonetread_core::store::QuestionSearch,
    ) -> StoreFuture<'a, stonetread_core::store::QuestionBatch> {
        Box::pin(async move {
            let known = std::collections::BTreeMap::new();
            Ok(self.recheck_questions(query, &known).await?.0)
        })
    }

    fn recheck_questions<'a>(
        &'a self,
        query: &'a stonetread_core::store::QuestionSearch,
        known: &'a std::collections::BTreeMap<String, (stonetread_core::ThreadId, u64)>,
    ) -> StoreFuture<'a, (stonetread_core::store::QuestionBatch, Vec<String>)> {
        Box::pin(async move {
            crate::checks::question_search(query)?;
            self.retry(|| Box::pin(reads::question_candidates(self, query, known)))
                .await
        })
    }

    fn delegated_questions<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        ids: &'a [QuestionId],
    ) -> StoreFuture<'a, Vec<QuestionRecord>> {
        Box::pin(async move {
            thread.validate()?;
            ids.iter().try_for_each(QuestionId::validate)?;
            self.retry(|| Box::pin(reads::delegated_questions(self, thread, ids)))
                .await
        })
    }

    fn latest_compaction<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            self.retry(|| Box::pin(reads::latest_compaction(self, scope, agent)))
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
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| Box::pin(reads::events(self, scope, after_seq, through_seq, limit)))
                .await
        })
    }

    fn event_page<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
        byte_limit: usize,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            scope.validate()?;
            self.retry(|| {
                Box::pin(reads::event_page(
                    self,
                    scope,
                    after_seq,
                    through_seq,
                    limit,
                    byte_limit,
                ))
            })
            .await
        })
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        Box::pin(async move {
            query.validate()?;
            self.retry(|| Box::pin(reads::run_summaries(self, query)))
                .await
        })
    }
}
