//! True concurrency on MySQL: real tasks on separate pools, started together behind a barrier,
//! each case repeated. The races every store must win (R3, O2, O6, V3, A2, G3, K3) are the
//! shared suite's (`contract::concurrent`, run on MySQL by `contract_mysql.rs`). This suite
//! adds overlapping operations to exercise deadlock handling and MySQL-specific cases: a session in another time zone (T1), a write cycle
//! that fails half-way (W6), lock wait timeouts retried (1205), and values that survive the
//! write cycle's literals.
//!
//! Skipped, saying so, without `STONETREAD_TEST_MYSQL_URL` (see `contract_mysql.rs`).
#![cfg(feature = "mysql")]
#![allow(clippy::missing_panics_doc, clippy::unwrap_used)]

// The suite's builders; its tests run in `contract_mysql.rs`.
#[allow(dead_code, unused_macros)]
mod contract;
// `stonetread_store::testing`, compiled from its file (see `contract_mysql.rs`).
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;
use std::time::Duration;

use contract::Harness;
use contract::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEASE, LEE, POD_1, POD_2, Writer, answering, by_approval,
    call_of, draft, ended_on, finish, input, new_run, quiet, run, run_ref, running, said, start_by,
};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
use sqlx::{Executor, Row};
use stonetread_core::{
    Answer, CancelTarget, ErrorCode, EventBatch, EventDraft, ExecutionScope, Fenced, LeaseState,
    NewGrant, RequestOutcome, RunStatus, RunSummaryQuery, RunsOn, StartOutcome, Store, ThreadId,
    ThreadMoment, ToolCallStart, ToolCallStarted, ToolCallStatus,
};
use stonetread_store::{ClockOffset, MysqlStore};
use testing::TestDatabase;
use time::Duration as TimeDelta;
use tokio::sync::Barrier;

/// How many times each race is run.
const ROUNDS: usize = 12;

/// Another agent.
const OTHER: &str = contract::build::OTHER_AGENT;

/// An empty database with the schema, dropped at the end, and stores on it that share a clock.
struct Db {
    url: String,
    clock: ClockOffset,
    harness: Harness,
    database: Arc<TestDatabase>,
}

impl Db {
    /// One more pool on the database.
    async fn store(&self) -> Arc<MysqlStore> {
        Arc::new(self.database.second_store().await)
    }
}

async fn database() -> Option<Db> {
    let database = Arc::new(TestDatabase::create("st_race").await?);
    let harness = Harness::new(
        Arc::new(database.store()),
        database.clock().clone(),
        Arc::new(database.second_store().await),
    )
    .cleaned_up_by(database.clone());
    Some(Db {
        url: database.url(),
        clock: database.clock().clone(),
        harness,
        database,
    })
}

/// Runs `a` and `b` at once, started together.
async fn together<A, B, RA, RB>(a: A, b: B) -> (RA, RB)
where
    A: std::future::Future<Output = RA> + Send + 'static,
    B: std::future::Future<Output = RB> + Send + 'static,
    RA: Send + 'static,
    RB: Send + 'static,
{
    let barrier = Arc::new(Barrier::new(2));
    let (first, second) = (barrier.clone(), barrier);
    let a = tokio::spawn(async move {
        first.wait().await;
        a.await
    });
    let b = tokio::spawn(async move {
        second.wait().await;
        b.await
    });
    (a.await.unwrap(), b.await.unwrap())
}

fn news(moment: &ThreadMoment) -> Vec<EventDraft> {
    if moment.running_run.is_some() {
        vec![draft("CUSTOM")]
    } else {
        vec![draft("RUN_STARTED"), draft("RUN_FINISHED")]
    }
}

/// The longest public id fits in both namespaces, with independent rows and cancellation.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn standalone_rows_and_cancellation_are_disjoint_from_the_same_named_conversation() {
    let Some(db) = database().await else { return };
    let (writer, remote) = (db.store().await, db.store().await);
    let root = "r".repeat(128);
    let mut private = new_run(&root, &root, AGENT, Some(KIM));
    private.scope = ExecutionScope::standalone(&private.run_id);
    private.messages = vec![said("same-id", "private")];
    let run = writer
        .request_run(private.clone(), &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let rows: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM st_threads), (SELECT COUNT(*) FROM st_execution_scopes), \
         (SELECT COUNT(*) FROM st_execution_scopes WHERE standalone_admission IS NOT NULL)",
    )
    .fetch_one(remote.pool())
    .await
    .unwrap();
    assert_eq!(rows, (0, 1, 1));

    let mut named = new_run(&root, &root, AGENT, Some(KIM));
    named.messages = vec![said("same-id", "conversation")];
    let named = remote
        .request_run(named, &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM st_threads WHERE thread_key = ?), \
         (SELECT COUNT(*) FROM st_execution_scopes)",
    )
    .bind(&root)
    .fetch_one(writer.pool())
    .await
    .unwrap();
    assert_eq!(rows, (1, 2));
    assert!(matches!(
        writer.start_run(&run, start_by(POD_1)).await.unwrap(),
        StartOutcome::Started(_)
    ));
    assert!(matches!(
        remote.start_run(&named, start_by(POD_2)).await.unwrap(),
        StartOutcome::Started(_)
    ));
    remote
        .cancel(CancelTarget::Run(run.clone()), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    let cancelled = writer.cancel_requests(&[named, run.clone()]).await.unwrap();
    assert_eq!(cancelled, [run]);
    private.messages = vec![said("different-delivery-id", "private")];
    assert_eq!(
        remote
            .request_run(private.clone(), &quiet)
            .await
            .unwrap()
            .how,
        RequestOutcome::Existing
    );
    private.messages[0].content = "changed".into();
    assert_eq!(
        remote
            .request_run(private, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
}

/// An approval found by another process resumes in the original private scope. The
/// continuation remains fenced, cancellable, and attachable after its worker changes.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn standalone_approval_continues_across_pools_without_a_thread() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    let mut initial = new_run("unused", "root", AGENT, Some(KIM));
    initial.scope = ExecutionScope::standalone(&initial.run_id);
    let root = a
        .request_run(initial.clone(), &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let StartOutcome::Started(started) = a.start_run(&root, start_by(POD_1)).await.unwrap() else {
        panic!("root did not start")
    };
    let mut writer = Writer::of(&started);
    writer.call(&*a, "m-call", &["send"]).await;
    writer
        .finish(
            &*a,
            contract::build::ending_on(vec![contract::build::approval("send")]),
        )
        .await;

    let mut answer = answering("unused", KIM, vec![Answer::approve("send")]);
    answer.scope = root.scope.clone();
    let continued = b.record_input(answer, &quiet).await.unwrap().continued;
    assert_eq!(continued.len(), 1);
    let child = continued[0].run_ref();
    assert_eq!(child.scope, root.scope);
    assert_eq!(continued[0].continues.as_ref(), Some(&root.run_id));
    assert_eq!(
        a.startable_runs(10).await.unwrap(),
        std::slice::from_ref(&child)
    );
    let StartOutcome::Started(started) = b.start_run(&child, start_by(POD_2)).await.unwrap() else {
        panic!("approval continuation did not start")
    };
    let mut writer = Writer::of(&started);
    assert_eq!(
        writer.start_calls(&*b, vec![by_approval("send")]).await,
        [ToolCallStarted::Started]
    );
    b.release_run(
        &child,
        POD_2,
        started.attempt,
        stonetread_core::Release::HandOver,
    )
    .await
    .unwrap();
    let resumed = a.take_over(&child, POD_1, LEASE).await.unwrap().unwrap();
    assert_eq!(resumed.scope, root.scope);
    assert_eq!(resumed.attempt, started.attempt + 1);
    b.cancel(CancelTarget::Run(root.clone()), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    assert_eq!(
        a.cancel_requests(std::slice::from_ref(&child))
            .await
            .unwrap(),
        [child]
    );
    Writer::of(&resumed)
        .finish(&*a, finish(RunStatus::Cancelled))
        .await;
    assert_eq!(
        b.request_run(initial, &quiet).await.unwrap().how,
        RequestOutcome::Existing
    );
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM st_threads), (SELECT COUNT(*) FROM st_execution_scopes), \
         (SELECT COUNT(*) FROM st_runs), (SELECT COUNT(*) FROM st_questions WHERE status = 'answered')",
    ).fetch_one(b.pool()).await.unwrap();
    assert_eq!(counts, (0, 1, 2, 1));
}

/// 3. Two requests with the same run id: one run row; the second gets `Existing`.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_requests_with_one_run_id_make_one_run() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    for round in 0..ROUNDS {
        let thread = format!("t-{round}");
        let (one, two) = (
            new_run(&thread, "r-1", AGENT, Some(KIM)),
            new_run(&thread, "r-1", AGENT, Some(LEE)),
        );
        let (sa, sb) = (a.clone(), b.clone());
        let (x, y) = together(
            async move { sa.request_run(one, &quiet).await.unwrap() },
            async move { sb.request_run(two, &quiet).await.unwrap() },
        )
        .await;
        let mut hows = [x.how, y.how];
        hows.sort_by_key(|how| *how == RequestOutcome::Existing);
        assert_eq!(
            hows,
            [RequestOutcome::Queued, RequestOutcome::Existing],
            "round {round}"
        );
        assert_eq!(contract::build::runs(&db.harness, &thread).await.len(), 1);
    }
}

/// 5. The owner writes in a loop while another process takes the run over: every batch the
/// old owner got `Applied` for is before the new owner's first event; afterwards the old fence
/// only gets `Lost`; the thread's events have no gap.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_cuts_the_old_owner_off_cleanly() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    for round in 0..4 {
        let thread = format!("t-{round}");
        let owner = running(&db.harness, &thread, "r-1", AGENT, Some(KIM)).await;
        let clock = db.clock.clone();
        let (sa, sb) = (a.clone(), b.clone());
        let thread_for_b = thread.clone();
        // The takeover comes once the owner has written a few batches; every loop is bounded.
        let written = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = written.clone();
        let (old, new) = together(
            async move {
                let mut fence = owner.fence;
                let mut applied = Vec::new();
                let mut lost = 0;
                for _ in 0..1000 {
                    if lost == 3 {
                        break;
                    }
                    let batch = EventBatch {
                        run: owner.run.clone(),
                        fence,
                        events: vec![draft("TEXT_MESSAGE_CONTENT")],
                    };
                    match sa.flush_events(vec![batch]).await.unwrap().remove(0) {
                        Fenced::Applied(range) => {
                            applied.push(range);
                            fence = fence.next();
                            written.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        Fenced::Lost => lost += 1,
                        other => panic!("the owner got {other:?}"),
                    }
                }
                assert_eq!(lost, 3, "the owner never lost the run");
                applied
            },
            async move {
                for _ in 0..10_000 {
                    if seen.load(std::sync::atomic::Ordering::SeqCst) >= 3 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                clock.advance(LEASE + Duration::from_secs(1));
                let run = run_ref(&thread_for_b, "r-1");
                let taken = sb
                    .take_over(&run, POD_2, LEASE)
                    .await
                    .unwrap()
                    .expect("the lease had passed");
                let mut writer = Writer::of(&taken);
                writer.flush(&*sb, vec![draft("TEXT_MESSAGE_START")]).await
            },
        )
        .await;
        assert!(
            old.iter().all(|range| range.last_seq < new.first_seq),
            "round {round}"
        );
        let seqs: Vec<u64> = contract::build::events(&db.harness, &thread)
            .await
            .iter()
            .map(|event| event.seq)
            .collect();
        assert_eq!(seqs, (1..=new.last_seq).collect::<Vec<_>>());
    }
}

/// 6. News from outside a run while runs start, write and finish: no wrapping event lies inside
/// a run's range, every in-run news event lies inside its run's, and news never moved a run's
/// `write_seq` (W5).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn news_lands_inside_the_run_in_progress_or_outside_every_run() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    let thread = "t-news".to_owned();
    let (thread_a, thread_b) = (thread.clone(), thread.clone());
    let harness_store = db.harness.store.clone();
    together(
        async move {
            for i in 0..30 {
                let mut sent = input(&thread_a, LEE);
                sent.messages.push(said(&format!("m-{i}"), "끼어든 말"));
                a.record_input(sent, &news).await.unwrap();
            }
        },
        async move {
            for i in 0..10 {
                let run_id = format!("r-{i}");
                b.request_run(new_run(&thread_b, &run_id, AGENT, None), &quiet)
                    .await
                    .unwrap();
                let StartOutcome::Started(started) = b
                    .start_run(&run_ref(&thread_b, &run_id), start_by(POD_1))
                    .await
                    .unwrap()
                else {
                    panic!("run {run_id} did not start");
                };
                let mut writer = Writer::of(&started);
                writer.flush(&*b, vec![draft("TEXT_MESSAGE_START")]).await;
                writer.finish(&*b, finish(RunStatus::Succeeded)).await;
            }
        },
    )
    .await;
    let events = harness_store
        .events(&thread.as_str().into(), 0, None, 10_000)
        .await
        .unwrap();
    let runs = contract::build::runs(&db.harness, &thread).await;
    for record in &runs {
        let (first, last) = (
            record.first_event_seq.unwrap(),
            record.last_event_seq.unwrap(),
        );
        assert_eq!(
            record.write_seq, 2,
            "run {} was written by news",
            record.run_id
        );
        for event in &events {
            let inside = first <= event.seq && event.seq <= last;
            if event.run_id.is_none() {
                assert!(
                    !inside,
                    "a wrapping event at {} lies inside {}",
                    event.seq, record.run_id
                );
            }
            if event.run_id.as_ref() == Some(&record.run_id) {
                assert!(
                    inside,
                    "an event of {} at {} lies outside it",
                    record.run_id, event.seq
                );
            }
        }
    }
    let seqs: Vec<u64> = events.iter().map(|event| event.seq).collect();
    assert_eq!(
        seqs,
        (1..=u64::try_from(seqs.len()).unwrap()).collect::<Vec<_>>()
    );
}

/// 8. An answer and `cancel(Thread)` at once: the call ends cancelled whichever came first, and
/// it does not start.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_racing_a_stop_leaves_the_call_cancelled() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    for round in 0..ROUNDS {
        let thread = format!("t-{round}");
        ended_on(
            &db.harness,
            &thread,
            "r-1",
            Some(KIM),
            "call-1",
            contract::build::approval("call-1"),
        )
        .await;
        let answer = answering(&thread, KIM, vec![Answer::approve("call-1")]);
        let target = CancelTarget::Thread(thread.as_str().into());
        let (sa, sb) = (a.clone(), b.clone());
        together(
            async move { sa.record_input(answer, &quiet).await.unwrap() },
            async move {
                sb.cancel(target, CLIENT_TOOL_TIMEOUT, &quiet)
                    .await
                    .unwrap()
            },
        )
        .await;
        assert_eq!(
            call_of(&db.harness, &thread, "call-1").await.status,
            ToolCallStatus::Cancelled,
            "round {round}"
        );
        let mut writer = running(&db.harness, &thread, "r-later", AGENT, Some(LEE)).await;
        let started = writer
            .start_calls(&*db.harness.store, vec![by_approval("call-1")])
            .await;
        assert_eq!(
            started,
            [ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled)]
        );
    }
}

fn by_grant(call: &str, grant: stonetread_core::GrantId) -> ToolCallStart {
    ToolCallStart {
        allowed_by: stonetread_core::AllowedBy::Grant,
        grant_id: Some(grant),
        ..contract::build::by_gate(call)
    }
}

/// 9. A revoke that has returned stops a start by that grant on another connection; started
/// together, the start is either `Started` or `GrantGone`, and afterwards the grant lets
/// nothing through.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_stops_every_later_start() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    for round in 0..ROUNDS {
        let thread = format!("t-{round}");
        let mut writer = running(&db.harness, &thread, "r-1", AGENT, Some(KIM)).await;
        writer
            .call(&*db.harness.store, "a-1", &["call-1", "call-2"])
            .await;
        let grant = db
            .harness
            .store
            .put_grant(
                NewGrant::new(AGENT, "mail.send")
                    .requested_by(KIM)
                    .thread(&thread.as_str().into())
                    .granted_by(KIM),
            )
            .await
            .unwrap();
        let (run, fence) = (writer.run.clone(), writer.fence);
        let (sa, sb) = (a.clone(), b.clone());
        let (_, raced) = together(
            async move { sa.revoke_grant(grant.id, &KIM.into()).await.unwrap() },
            async move {
                sb.start_tool_calls(&run, fence, vec![by_grant("call-1", grant.id)])
                    .await
                    .unwrap()
            },
        )
        .await;
        let raced = raced.applied().unwrap();
        assert!(
            matches!(
                raced[..],
                [ToolCallStarted::Started | ToolCallStarted::GrantGone]
            ),
            "round {round}: {raced:?}"
        );
        writer.fence = writer.fence.next();
        let later = b
            .start_tool_calls(
                &writer.run,
                writer.fence,
                vec![by_grant("call-2", grant.id)],
            )
            .await
            .unwrap();
        assert_eq!(later, Fenced::Applied(vec![ToolCallStarted::GrantGone]));
    }
}

/// A start blocked behind the previous writer must sample the DB clock
/// after acquiring the scope. Advancing the shared clock avoids timing races.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_start_uses_the_time_after_the_scope_lock() {
    let Some(db) = database().await else { return };
    let h = &db.harness;
    let queued = h
        .store
        .request_run(new_run("room", "next", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 'room' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let worker = h.second.clone();
    let starting = tokio::spawn(async move {
        worker
            .start_run(&queued.run.run_ref(), start_by(POD_1))
            .await
    });
    waiting(&holder, 1).await;
    db.clock.advance(LEASE + Duration::from_secs(1));
    let boundary = h.store.now().await.unwrap();
    held.rollback().await.unwrap();
    let StartOutcome::Started(started) = starting.await.unwrap().unwrap() else {
        panic!("queued run did not start");
    };
    assert!(started.started_at.unwrap() >= boundary);
    assert_eq!(
        started.lease_until.unwrap(),
        started.started_at.unwrap() + LEASE
    );
    assert_eq!(run(h, "room", "next").await, started);
    holder.close().await;
}

/// 10. A third connection holds the thread row; a store whose lock wait is 1 s gets 1205,
/// tries again, and succeeds once the row is released; nothing is reported lost. One thread
/// runs the test, so the store's own log of the second try can be watched.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_lock_wait_timeout_is_tried_again() {
    let Some(db) = database().await else { return };
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MySqlPoolOptions::new()
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET SESSION innodb_lock_wait_timeout = 1")
                    .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap();
    let impatient = Arc::new(
        MysqlStore::from_pool(pool)
            .await
            .unwrap()
            .with_clock(db.clock.clone()),
    );
    let writer = running(&db.harness, "t-1", "r-1", AGENT, Some(KIM)).await;
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 't-1' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let (run, fence) = (writer.run.clone(), writer.fence);
    let store = impatient.clone();
    let tried_again = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = trace_this_thread(Count {
        target: "stonetread_store",
        seen: tried_again.clone(),
    });
    let write = tokio::spawn(async move {
        store
            .flush_events(vec![EventBatch {
                run,
                fence,
                events: vec![draft("TEXT_MESSAGE_START")],
            }])
            .await
    });
    // The row is held until the store says it runs the transaction again (the first try gave
    // up after the 1 s lock wait), at most 10 s.
    let mut waited = 0;
    while tried_again.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(waited < 100, "the write never met the lock wait timeout");
        tokio::time::sleep(Duration::from_millis(100)).await;
        waited += 1;
    }
    held.rollback().await.unwrap();
    let written = write.await.unwrap().unwrap();
    drop(counting);
    assert!(written[0].is_applied(), "{written:?}");
}

/// 12. Renewing leases while the runs are written on another connection: renewals take run
/// rows only and writes take the thread row first, so the two never wait in a cycle (no
/// deadlock is retried), and renewals never move `write_seq`. One thread runs the test, so
/// the store's log of a deadlock retry is seen.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn renewals_and_writes_never_wait_in_a_cycle() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    let mut writers = Vec::new();
    for i in 0..3 {
        writers.push(running(&db.harness, &format!("t-{i}"), "r-1", AGENT, Some(KIM)).await);
    }
    // Renewed in the opposite order of the writes.
    let held: Vec<_> = writers
        .iter()
        .rev()
        .map(|writer| (writer.run.clone(), 1))
        .collect();
    let retried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let watching = trace_this_thread(Count {
        target: "stonetread_store::deadlock",
        seen: retried.clone(),
    });
    let renewals = async {
        for _ in 0..30 {
            let states = a.renew_leases(POD_1, &held, LEASE).await.unwrap();
            assert!(
                states
                    .iter()
                    .all(|state| matches!(state, LeaseState::Renewed { .. }))
            );
        }
    };
    let cycles = async {
        for _ in 0..10 {
            let batches = writers
                .iter()
                .map(|writer| EventBatch {
                    run: writer.run.clone(),
                    fence: writer.fence,
                    events: vec![draft("TEXT_MESSAGE_CONTENT")],
                })
                .collect();
            let written = b.flush_events(batches).await.unwrap();
            assert!(written.iter().all(Fenced::is_applied));
            for writer in &mut writers {
                writer.fence = writer.fence.next();
            }
        }
    };
    tokio::join!(renewals, cycles);
    drop(watching);

    assert_eq!(retried.load(std::sync::atomic::Ordering::SeqCst), 0);
    for i in 0..3 {
        assert_eq!(
            run(&db.harness, &format!("t-{i}"), "r-1").await.write_seq,
            10
        );
    }
}

/// The server's deadlock count (all its databases).
async fn server_deadlocks(db: &Db) -> u64 {
    let pool = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count FROM information_schema.innodb_metrics WHERE name = 'lock_deadlocks'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    u64::try_from(count).unwrap()
}

/// 13. One lock order (thread row, then run rows): a running run flushes and writes steps on
/// one handle while people's messages, an answer, a cancel and an expiry arrive on another,
/// and no transaction meets a deadlock (none is retried, and the server counts none).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_mixed_workload_on_one_thread_meets_no_deadlock() {
    let Some(db) = database().await else { return };
    let (a, b) = (db.store().await, db.store().await);
    let mut owner = running(&db.harness, "t-mix", "r-1", AGENT, Some(KIM)).await;
    owner.call(&*a, "a-0", &["call-0"]).await;
    let mut expiring = contract::build::posted("call-0", 1);
    expiring.question.expires_in = Some(Duration::from_secs(1));
    owner.post(&*a, expiring).await;
    db.clock.advance(Duration::from_secs(2));
    let server_before = server_deadlocks(&db).await;
    let retried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let watching = trace_this_thread(Count {
        target: "stonetread_store::deadlock",
        seen: retried.clone(),
    });

    let writes = async {
        for i in 1..=12 {
            owner
                .flush(&*a, vec![draft("TEXT_MESSAGE_CONTENT"), draft("CUSTOM")])
                .await;
            let call = format!("call-{i}");
            owner.call(&*a, &format!("a-{i}"), &[&call]).await;
            owner
                .start_calls(&*a, vec![contract::build::by_gate(&call)])
                .await;
            owner.post(&*a, contract::build::posted(&call, 1)).await;
        }
    };
    let news = async {
        for i in 1..=12 {
            // Each of these writes its news inside the running run (an event with its id),
            // so it needs that run's row after the thread's.
            let mut sent = input("t-mix", LEE);
            sent.messages.push(said(&format!("m-{i}"), "끼어든 말"));
            // The answer to a card the owner may have posted by now; skipped if not.
            sent.messages.push(contract::build::answer_message(
                &format!("ans-{i}"),
                &format!("call-{i}:q1"),
                "네",
            ));
            b.record_input(sent, &news).await.unwrap();
            let queued = new_run("t-mix", &format!("q-{i}"), OTHER, Some(LEE));
            b.request_run(queued, &news).await.unwrap();
            b.cancel(
                CancelTarget::Run(run_ref("t-mix", &format!("q-{i}"))),
                CLIENT_TOOL_TIMEOUT,
                &news,
            )
            .await
            .unwrap();
            // A stop of the running run, which changes its row after the thread's: its owner
            // goes on writing until it ends the run.
            b.cancel(
                CancelTarget::Run(run_ref("t-mix", "r-1")),
                CLIENT_TOOL_TIMEOUT,
                &news,
            )
            .await
            .unwrap();
            if i == 6 {
                b.expire_question(
                    &"t-mix".into(),
                    &"call-0:q1".into(),
                    CLIENT_TOOL_TIMEOUT,
                    &news,
                )
                .await
                .unwrap();
            }
        }
    };
    tokio::join!(writes, news);
    drop(watching);

    assert_eq!(retried.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(server_deadlocks(&db).await, server_before);
    assert_eq!(
        run(&db.harness, "t-mix", "r-1").await.status,
        RunStatus::Running
    );
}

/// The sessions of the test database, other than the asking one, with a transaction open.
/// Read from `performance_schema` (no column of it holds a statement's text): not from
/// `information_schema.innodb_trx`, which converts every session's statement to utf8mb3 and
/// fails (3854) on one with binary parameters, another test's or another client's.
const OPEN_HERE: &str = "FROM performance_schema.events_transactions_current e \
     JOIN performance_schema.threads p ON p.thread_id = e.thread_id \
     WHERE e.state = 'ACTIVE' AND p.processlist_db = DATABASE() \
     AND p.processlist_id <> CONNECTION_ID()";

/// Transactions open and locks held on the test database, by any session but the asking one;
/// `Err` with the reason when the server could not say.
async fn open_on(holder: &sqlx::MySqlPool) -> Result<(i64, i64), String> {
    let open: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) {OPEN_HERE}")))
        .fetch_one(holder)
        .await
        .map_err(|error| error.to_string())?;
    let locks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM performance_schema.data_locks WHERE object_schema = DATABASE()",
    )
    .fetch_one(holder)
    .await
    .map_err(|error| error.to_string())?;
    Ok((open, locks))
}

/// Waits, at most `bound`, until no transaction is open and no lock is held on the test
/// database; the last count when the bound runs out (`(-1, -1)` if the server never said).
/// What is still open is written on stderr then; a diagnostic that fails says so beside it,
/// and never fails the test itself.
async fn settled(holder: &sqlx::MySqlPool, bound: Duration) -> (i64, i64) {
    let began = std::time::Instant::now();
    let mut last;
    loop {
        last = open_on(holder).await;
        if last == Ok((0, 0)) {
            return (0, 0);
        }
        if began.elapsed() >= bound {
            eprintln!(
                "still open after {bound:?} ({last:?}): {}",
                open_transactions(holder).await
            );
            return last.unwrap_or((-1, -1));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What the open transactions on the test database are, for a failure message, one line each:
/// the session, the transaction's state, access mode, isolation and autocommit, its locks, and
/// the session's command, state and seconds in it. No statement text.
async fn open_transactions(holder: &sqlx::MySqlPool) -> String {
    let found: Result<Vec<sqlx::mysql::MySqlRow>, _> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(p.processlist_id AS SIGNED) AS session, CAST(e.state AS CHAR) AS state, \
         CAST(e.access_mode AS CHAR) AS access, e.isolation_level AS isolation, \
         CAST(e.autocommit AS CHAR) AS autocommit, \
         (SELECT COUNT(*) FROM performance_schema.data_locks l WHERE l.thread_id = e.thread_id) \
         AS locks, p.processlist_command AS command, p.processlist_state AS session_state, \
         CAST(p.processlist_time AS SIGNED) AS seconds {OPEN_HERE}"
    )))
    .fetch_all(holder)
    .await;
    match found {
        Ok(rows) => rows
            .iter()
            .map(|row| {
                let text = |name: &str| {
                    row.try_get::<Option<String>, _>(name)
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                };
                let number = |name: &str| row.try_get::<i64, _>(name).unwrap_or(-1);
                format!(
                    "session {} {} {} {} autocommit {} locks {} command {} state {} for {} s",
                    number("session"),
                    text("state"),
                    text("access"),
                    text("isolation"),
                    text("autocommit"),
                    number("locks"),
                    text("command"),
                    text("session_state"),
                    number("seconds"),
                )
            })
            .collect::<Vec<_>>()
            .join("; "),
        Err(error) => format!("the diagnostic failed: {error}"),
    }
}

/// How long a test here waits for a condition on a busy shared server: these tests check
/// what ends up so (no transaction open, a write made once), not how fast.
const SETTLE: Duration = Duration::from_secs(30);

/// Waits, at most [`SETTLE`], until `n` lock waits are seen on the test database.
async fn waiting(holder: &sqlx::MySqlPool, n: i64) {
    let began = std::time::Instant::now();
    loop {
        let waits: Result<i64, _> = sqlx::query_scalar(
            "SELECT COUNT(*) FROM performance_schema.data_lock_waits w \
             JOIN performance_schema.data_locks l ON l.engine_lock_id = w.requesting_engine_lock_id \
             WHERE l.object_schema = DATABASE()",
        )
        .fetch_one(holder)
        .await;
        if waits.as_ref().is_ok_and(|waits| *waits >= n) {
            return;
        }
        assert!(
            began.elapsed() < SETTLE,
            "{waits:?} lock waits seen, {n} expected"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A store on a pool of two connections whose lock waits last `wait` seconds, with the thread
/// ids of t-1 and t-2 cached (so a flush is its script alone), and the batches that write one
/// event to each of r-1 in t-1 and t-2 with their current fences.
async fn two_thread_flush(db: &Db, wait: u32) -> (MysqlStore, impl Fn() -> Vec<EventBatch>) {
    let w1 = running(&db.harness, "t-1", "r-1", AGENT, Some(KIM)).await;
    let w2 = running(&db.harness, "t-2", "r-1", AGENT, Some(KIM)).await;
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                conn.execute(sqlx::AssertSqlSafe(format!(
                    "SET SESSION innodb_lock_wait_timeout = {wait}"
                )))
                .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap();
    let store = MysqlStore::from_pool(pool)
        .await
        .unwrap()
        .with_clock(db.clock.clone());
    for id in ["t-1", "t-2"] {
        store.thread(&id.into()).await.unwrap();
        let _ = store.run(&run_ref(id, "r-1")).await.unwrap();
    }
    let batches = move || {
        vec![
            EventBatch {
                run: w1.run.clone(),
                fence: w1.fence,
                events: vec![draft("TEXT_MESSAGE_CONTENT")],
            },
            EventBatch {
                run: w2.run.clone(),
                fence: w2.fence,
                events: vec![draft("TEXT_MESSAGE_CONTENT")],
            },
        ]
    };
    (store, batches)
}

/// Each thread's `TEXT_MESSAGE_CONTENT` events.
async fn written(db: &Db) -> Vec<usize> {
    let mut found = Vec::new();
    for id in ["t-1", "t-2"] {
        found.push(
            contract::build::events(&db.harness, id)
                .await
                .iter()
                .filter(|event| event.event_type == "TEXT_MESSAGE_CONTENT")
                .count(),
        );
    }
    found
}

/// B-1, W6: a caller that drops `flush_events` while its script waits (a timeout, an abort)
/// leaves no transaction open: the script still ends, with a rollback or a commit, no lock
/// stays, and the same batches with the same fences are then written at once on the same
/// pool, once in all.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_dropped_flush_leaves_no_transaction_open() {
    let Some(db) = database().await else { return };
    let (store, batches) = two_thread_flush(&db, 1).await;
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 't-2' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let gave_up =
        tokio::time::timeout(Duration::from_millis(300), store.flush_events(batches())).await;
    assert!(
        gave_up.is_err(),
        "the flush was expected to wait on t-2's row"
    );
    // The server ends the waiting statement after its 1 s lock wait (InnoDB checks lock waits
    // about once a second, later on a busy server), and the script's task rolls its
    // transaction back; or the wait is still on when the row is let go below, and the script
    // commits. Either way it ends, so the test waits for that end (bounded), not for a moment.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    held.rollback().await.unwrap();
    assert_eq!(
        settled(&holder, SETTLE).await,
        (0, 0),
        "a transaction stayed open or a lock stayed held on the test database"
    );
    // Nothing is left to wait for (no lock, as just seen), so the bound is only there to end
    // the test if that were wrong.
    let again = tokio::time::timeout(SETTLE, store.flush_events(batches()))
        .await
        .expect("the flush again waited")
        .unwrap();
    // All or nothing either way: rolled back, the second flush applies both batches; committed,
    // it finds both written with these fences.
    assert!(
        again.iter().all(Fenced::is_applied)
            || again.iter().all(|done| *done == Fenced::AlreadyApplied),
        "{again:?}"
    );
    assert_eq!(written(&db).await, [1, 1]);
    holder.close().await;
}

/// W2, B-1: a flush whose caller has gone is not tried again by the store (the retries belong
/// to the call that was dropped), but its script, already sent, ends on its own; when it
/// commits late, after the writer sent the same batches again with the same fences, the
/// events are written once: the scripts meet on the thread rows, one after the other, and the
/// one that comes second finds the fences moved on and writes nothing (`AlreadyApplied`).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn an_abandoned_flush_that_commits_late_and_its_resend_write_once() {
    let Some(db) = database().await else { return };
    let (store, batches) = two_thread_flush(&db, 20).await;
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 't-2' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let before: Vec<u64> = sqlx::query_scalar(
        "SELECT r.write_seq FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         ORDER BY t.scope_key",
    )
    .fetch_all(&holder)
    .await
    .unwrap();
    // The first flush holds t-1's row and waits for t-2's; its caller gives up.
    let gave_up =
        tokio::time::timeout(Duration::from_millis(300), store.flush_events(batches())).await;
    assert!(gave_up.is_err(), "the flush was expected to wait");
    waiting(&holder, 1).await;
    // The writer sends the same batches again: that script waits behind the first, on t-1.
    let resend = tokio::spawn({
        let store = store.clone();
        let batches = batches();
        async move { store.flush_events(batches).await }
    });
    waiting(&holder, 2).await;
    held.rollback().await.unwrap();

    let again = tokio::time::timeout(SETTLE, resend)
        .await
        .expect("the resend did not end")
        .unwrap()
        .unwrap();
    assert_eq!(again, [Fenced::AlreadyApplied, Fenced::AlreadyApplied]);
    assert_eq!(written(&db).await, [1, 1]);
    let after: Vec<u64> = sqlx::query_scalar(
        "SELECT r.write_seq FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         ORDER BY t.scope_key",
    )
    .fetch_all(&holder)
    .await
    .unwrap();
    assert_eq!(after, before.iter().map(|seq| seq + 1).collect::<Vec<_>>());
    assert_eq!(settled(&holder, SETTLE).await, (0, 0));
    holder.close().await;
}

/// B-3, K1: bursts of first requests for new threads at once (UUID v7 keys, all in the last
/// gap of the key index) all succeed, and none meets a deadlock: a new thread is inserted
/// first, so no gap lock is taken. One thread runs the test, so the store's log of a deadlock
/// retry is seen; the requests still meet on the server through their own connections.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn first_requests_for_new_threads_never_deadlock() {
    let Some(db) = database().await else { return };
    let store = db.store().await;
    let server_before = server_deadlocks(&db).await;
    let retried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let watching = trace_this_thread(Count {
        target: "stonetread_store::deadlock",
        seen: retried.clone(),
    });
    for round in 0..5 {
        let barrier = Arc::new(Barrier::new(24));
        let mut tasks = Vec::new();
        for _ in 0..24 {
            let (store, barrier) = (store.clone(), barrier.clone());
            tasks.push(tokio::spawn(async move {
                let thread = stonetread_core::ThreadId::generate();
                barrier.wait().await;
                store
                    .request_run(new_run(thread.as_str(), "r-1", AGENT, Some(KIM)), &quiet)
                    .await
            }));
        }
        for task in tasks {
            let made = task.await.unwrap();
            assert!(made.is_ok(), "round {round}: {made:?}");
        }
    }
    drop(watching);

    assert_eq!(retried.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(server_deadlocks(&db).await, server_before);
}

// ---- what only MySQL can show ----

/// D1, RD10: an empty list of threads, tool calls or questions reads nothing and sends
/// nothing to the database.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn an_empty_scope_list_sends_no_statement() {
    let Some(db) = database().await else { return };
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = trace_this_thread(Count {
        target: "sqlx::query",
        seen: sent.clone(),
    });
    let query = RunSummaryQuery::new()
        .agent(contract::build::AGENT)
        .threads(Vec::<ThreadId>::new());
    let read = db.harness.store.run_summaries(&query).await.unwrap();
    let calls = db
        .harness
        .store
        .tool_calls(&contract::build::calls_query("t-1", &[]))
        .await
        .unwrap();
    let no_ids = stonetread_core::QuestionQuery::new("t-1").ids(Vec::<&str>::new());
    let questions = db.harness.store.questions(&no_ids).await.unwrap();
    drop(counting);

    assert!(read.is_empty(), "{read:?}");
    assert!(calls.is_empty(), "{calls:?}");
    assert!(questions.is_empty(), "{questions:?}");
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// S-4: the schema states every text column's character set, so a database whose default is
/// `latin1` still stores Korean tool arguments, a Korean error and a Korean summary.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn the_schema_does_not_take_the_databases_character_set() {
    let Some(database) = TestDatabase::create_in_charset("st_race", "latin1").await else {
        return;
    };
    let store = database.store();
    let mut writer = running_on(&store, "t-1").await;
    let mut step = contract::build::step_with_calls("a-1", &["call-1"], RunsOn::Server);
    step.tool_calls[0].arguments = r#"{"q":"서울 날씨"}"#.into();
    writer.write_step(&store, step).await;
    let summary = stonetread_core::NewCompaction {
        agent: AGENT.into(),
        through_seq: 1,
        summary: "요약입니다".into(),
        detail: serde_json::json!({}),
        model_call: None,
    };
    let saved = store
        .save_compaction(&writer.run, writer.fence, summary)
        .await
        .unwrap();
    assert!(saved.is_applied());
    writer.fence = writer.fence.next();
    let failed = stonetread_core::RunFinish {
        error: Some(stonetread_core::Error::new(
            ErrorCode::ModelFailed,
            "모델이 응답하지 않았습니다",
        )),
        ..finish(RunStatus::Failed)
    };
    writer.finish(&store, failed).await;

    let calls = store
        .tool_calls(&contract::build::calls_query("t-1", &["call-1"]))
        .await
        .unwrap();
    assert_eq!(calls[0].arguments, r#"{"q":"서울 날씨"}"#);
    let kept = store
        .latest_compaction(&"t-1".into(), &AGENT.into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.summary, "요약입니다");
    let run = store.run(&run_ref("t-1", "r-1")).await.unwrap().unwrap();
    assert_eq!(run.error.unwrap().message(), "모델이 응답하지 않았습니다");
}

/// A running `r-1` in `thread` on `store`, and its writer.
async fn running_on(store: &MysqlStore, thread: &str) -> Writer {
    store
        .request_run(new_run(thread, "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let StartOutcome::Started(record) = store
        .start_run(&run_ref(thread, "r-1"), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("r-1 did not start");
    };
    Writer::of(&record)
}

/// An uninitialized database tells the caller to run the explicit initial migration.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_missing_schema_says_to_call_migrate() {
    let Some(db) = database().await else { return };
    let admin = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE()",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    let mut conn = admin.acquire().await.unwrap();
    conn.execute("SET FOREIGN_KEY_CHECKS = 0").await.unwrap();
    for table in tables {
        conn.execute(sqlx::AssertSqlSafe(format!("DROP TABLE `{table}`")))
            .await
            .unwrap();
    }
    drop(conn);
    let refused = db
        .harness
        .store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::StoreFailed);
    assert!(
        refused.message().contains("schema is not applied")
            && refused.message().contains("st_execution_scopes")
            && refused
                .message()
                .contains("call `migrate()` on the store once before the first use"),
        "{}",
        refused.message()
    );
    db.database.store().migrate().await.unwrap();
    let initialized = db
        .harness
        .store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(initialized.how, RequestOutcome::Queued);
    admin.close().await;
}

/// S-7: the store does not take a pool whose sessions are not strict, where MySQL cuts a
/// value that does not fit instead of refusing it.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_pool_that_is_not_strict_is_refused() {
    let Some(db) = database().await else { return };
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET SESSION sql_mode = ''").await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap();
    let refused = MysqlStore::from_pool(pool).await.unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
}

/// T1: the store's times are UTC though the session's time zone is `+09:00`.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn t1_times_are_utc_whatever_the_sessions_zone() {
    let Some(db) = database().await else { return };
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MySqlPoolOptions::new()
        .connect_with(options.timezone(Some("+09:00".to_owned())))
        .await
        .unwrap();
    let zone: String = sqlx::query_scalar("SELECT @@session.time_zone")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(zone, "+09:00");
    let store = MysqlStore::from_pool(pool)
        .await
        .unwrap()
        .with_clock(db.clock.clone());
    store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let created_at = store
        .thread(&"t-1".into())
        .await
        .unwrap()
        .unwrap()
        .created_at;
    // Compared with a UTC session's clock on the same server, not with this host's: a zone
    // error would be nine hours.
    let utc = db.harness.store.now().await.unwrap();
    assert!(
        (created_at - utc).abs() < TimeDelta::minutes(1),
        "{created_at} against {utc}"
    );
    assert!((store.now().await.unwrap() - utc).abs() < TimeDelta::minutes(1));
}

/// W6, S-2: a write cycle whose second batch cannot get its thread row (held by another
/// session past the store's retry time) fails as a whole, `STORE_FAILED`: nothing of the
/// first batch, written before, stays. The store's sessions here wait 1 s for a lock.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn w6_a_write_cycle_that_fails_writes_nothing() {
    let Some(db) = database().await else { return };
    let first = running(&db.harness, "t-1", "r-1", AGENT, Some(KIM)).await;
    let second = running(&db.harness, "t-2", "r-1", AGENT, Some(KIM)).await;
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MySqlPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET SESSION innodb_lock_wait_timeout = 1")
                    .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .unwrap();
    let store = MysqlStore::from_pool(pool)
        .await
        .unwrap()
        .with_clock(db.clock.clone());
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 't-2' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let began = std::time::Instant::now();
    let refused = store
        .flush_events(vec![
            EventBatch {
                run: first.run.clone(),
                fence: first.fence,
                events: vec![draft("TEXT_MESSAGE_START")],
            },
            EventBatch {
                run: second.run.clone(),
                fence: second.fence,
                events: vec![draft("TEXT_MESSAGE_START")],
            },
        ])
        .await
        .unwrap_err();
    // Bounded by the retry time (6 s), not by the tries' lock waits alone.
    assert!(began.elapsed() < Duration::from_secs(8));
    held.rollback().await.unwrap();

    assert_eq!(refused.code(), ErrorCode::StoreFailed);
    assert_eq!(contract::build::events(&db.harness, "t-1").await.len(), 1);
    assert_eq!(
        run(&db.harness, "t-1", "r-1").await.write_seq,
        first.fence.write_seq
    );
    assert_eq!(
        run(&db.harness, "t-2", "r-1").await.write_seq,
        second.fence.write_seq
    );
    holder.close().await;
}

/// M4: no `Debug` of the store and no error text shows any part of a connection URL's
/// credentials: not a store's, and not those of a URL that is refused (a wrong password with
/// an `@` in it, as given and percent-encoded, and a URL that does not parse).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn no_store_text_shows_the_urls_credentials() {
    let Some(db) = database().await else { return };
    // `mysql://user:password@host:port/database`: the credentials are what comes before the
    // last `@` of the authority.
    let (scheme, rest) = db.url.split_once("://").unwrap();
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let at = rest[..authority_end].rfind('@').unwrap();
    let (credentials, place) = (&rest[..at], &rest[at + 1..]);
    let (user, password) = credentials.split_once(':').unwrap();
    let store = MysqlStore::connect(&db.url).await.unwrap();
    let shown = format!("{store:?}");
    assert!(
        !shown.contains(password) && !shown.contains(place),
        "{shown}"
    );

    let secret = "s3cr@t-pa55";
    let host = place.split('/').next().unwrap();
    for url in [
        format!("{scheme}://{user}:{secret}@{place}"),
        format!("{scheme}://{user}:s3cr%40t-pa55@{place}"),
        format!("{scheme}://{user}:{secret}@{host}:no-port/x"),
    ] {
        let refused = MysqlStore::connect(&url).await.unwrap_err();
        for text in [refused.to_string(), format!("{refused:?}")] {
            assert!(
                !text.contains("s3cr") && !text.contains("pa55") && !text.contains(password),
                "{url}: {text}"
            );
        }
    }
}

// With just one registered dispatch, tracing-core can cache the first thread's
// interest for all threads. A concurrent test without a subscriber can then
// silence our SQL events. Keep the silent dispatch registered, without changing
// any thread's default, so each event checks the current thread's subscriber.
fn trace_this_thread(
    subscriber: impl tracing::Subscriber + Send + Sync + 'static,
) -> tracing::subscriber::DefaultGuard {
    use std::sync::LazyLock;
    static IDLE: LazyLock<tracing::Dispatch> =
        LazyLock::new(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    LazyLock::force(&IDLE);
    tracing::subscriber::set_default(subscriber)
}

/// Every event's fields, as text, whatever its target and level.
struct Capture {
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = format!("{} {}", event.metadata().level(), event.metadata().target());
        event.record(&mut Fields(&mut text));
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(text);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// One flush of an event whose payload holds `secret`, held for over a second by a lock on the
/// thread row, so sqlx sees a slow statement: everything logged meanwhile.
async fn logged_while_slow(
    db: &Db,
    store: &MysqlStore,
    writer: &Writer,
    fence: stonetread_core::Fence,
    secret: &str,
) -> Vec<String> {
    let holder = sqlx::MySqlPool::connect(&db.url).await.unwrap();
    let mut held = holder.begin().await.unwrap();
    sqlx::query("SELECT id FROM st_execution_scopes WHERE scope_key = 't-1' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capturing = trace_this_thread(Capture { seen: seen.clone() });
    let flush = store.flush_events(vec![EventBatch {
        run: writer.run.clone(),
        fence,
        events: vec![EventDraft::new(
            "TEXT_MESSAGE_CONTENT",
            serde_json::json!({ "type": "TEXT_MESSAGE_CONTENT", "delta": secret }),
        )],
    }]);
    let release = async {
        tokio::time::sleep(Duration::from_millis(1300)).await;
        held.rollback().await.unwrap();
    };
    let (flushed, ()) = tokio::join!(flush, release);
    drop(capturing);
    assert!(flushed.unwrap()[0].is_applied());
    holder.close().await;
    seen.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Follow-up in two existing conversations: screen input and reply, and a
/// single model step in between. Count database statements on this task only.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_plain_turn_limits_transaction_round_trips() {
    let Some(db) = database().await else { return };
    let h = &db.harness;
    let store = &*h.store;
    let append = |id: &str| {
        let mut request = input("screen", KIM);
        request.messages.push(said(id, "hello"));
        request
    };
    store.record_input(append("initial"), &news).await.unwrap();
    running(h, "model", "earlier", AGENT, Some(KIM))
        .await
        .finish(store, finish(RunStatus::Succeeded))
        .await;

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capturing = trace_this_thread(Capture { seen: seen.clone() });
    store.record_input(append("input"), &news).await.unwrap();
    let mut request = new_run("model", "next", AGENT, Some(KIM));
    request.messages.push(said("input", "hello").author(KIM));
    let queued = store.request_run(request, &news).await.unwrap();
    let StartOutcome::Started(started) = store
        .start_run(&queued.run.run_ref(), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("the new run did not start");
    };
    let mut writer = Writer::of(&started);
    writer.prepare(store, vec![]).await;
    writer.begin_step(store, 1, true).await;
    writer.call(store, "response", &[]).await;
    let mut done = finish(RunStatus::Succeeded);
    done.observers.push("report".to_owned());
    let finished = writer.finish(store, done).await;
    store.record_input(append("output"), &news).await.unwrap();
    drop(capturing);
    assert_eq!(run(h, "model", "next").await, finished.run);
    let seen = seen.lock().unwrap();
    let statements = seen.iter().filter(|s| s.contains(" sqlx::query ")).count();
    let reads = seen
        .iter()
        .filter(|s| s.contains("summary=\"SELECT") || s.contains("summary=\"WITH"))
        .count();
    eprintln!("plain turn: {reads} reads / {statements} statements");
    // Previously 45 reads and 93 statements, including BEGIN and COMMIT.
    assert!((1..=19).contains(&reads), "{reads} reads");
    assert!(
        (reads..=67).contains(&statements),
        "{statements} statements"
    );
}

/// A page needs one SELECT, plus at most one batch for its calls. Checking a
/// foreground run's head and event range adds exactly one narrow read.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn message_pages_only_fetch_tool_rows_when_needed() {
    use stonetread_core::{MessageQuery, Role};
    let Some(db) = database().await else { return };
    let h = &db.harness;
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "plain", &[]).await;
    writer.call(&*h.store, "parallel", &["a", "b"]).await;
    writer.call(&*h.store, "later", &["c"]).await;

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = trace_this_thread(Capture { seen: seen.clone() });
    let reads = || {
        let events = std::mem::take(&mut *seen.lock().unwrap());
        events
            .iter()
            .filter(|s| s.contains(" sqlx::query ") && s.contains("SELECT"))
            .count()
    };
    let page = MessageQuery::new("t-1").run("r-1");
    let plain = h.store.messages(&page.clone().limit(1)).await.unwrap();
    assert_eq!(plain.len(), 1);
    contract::build::none(&plain[0].tool_calls);
    assert_eq!(reads(), 1);
    let calls = h.store.messages(&page.after_seq(1)).await.unwrap();
    assert_eq!(calls[0].tool_calls.len(), 2);
    assert_eq!(calls[1].tool_calls.len(), 1);
    assert_eq!(reads(), 2);
    let users = MessageQuery::new("t-1").roles([Role::User]);
    contract::build::none(&h.store.messages(&users).await.unwrap());
    assert_eq!(reads(), 1);
    let bounds = h
        .store
        .run_event_range(&writer.run, &KIM.into())
        .await
        .unwrap();
    assert!(bounds.is_some());
    assert_eq!(reads(), 1);
    drop(capture);
}

/// F2 (performance review): `record_input` stores a request's messages in a fixed number of
/// statements, however many there are and however many the thread already has: the standard
/// client sends the whole history every time, and the thread row is held meanwhile. The
/// same input of 10 and of 200 messages (all but the last already stored) sends as many
/// statements, and a repeated input stores nothing again (K4).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn record_input_stores_a_history_in_a_fixed_number_of_statements() {
    let Some(db) = database().await else { return };
    let history = |thread: &str, n: usize| {
        let mut sent = input(thread, KIM);
        sent.messages = (1..=n)
            .map(|i| said(&format!("m-{i}"), &format!("{i}번째")))
            .collect();
        sent
    };
    let statements = async |sent| {
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = trace_this_thread(Count {
            target: "sqlx::query",
            seen: seen.clone(),
        });
        let outcome = db.harness.store.record_input(sent, &quiet).await.unwrap();
        drop(counting);
        (seen.load(std::sync::atomic::Ordering::SeqCst), outcome)
    };
    let mut counts = Vec::new();
    for (thread, n) in [("t-short", 10), ("t-long", 200)] {
        db.harness
            .store
            .record_input(history(thread, n - 1), &quiet)
            .await
            .unwrap();
        let (sent, outcome) = statements(history(thread, n)).await;
        assert_eq!(outcome.messages.len(), 1, "{thread}");
        assert_eq!(outcome.last_message_seq, u64::try_from(n).unwrap());
        counts.push(sent);
        let (_, again) = statements(history(thread, n)).await;
        assert!(again.messages.is_empty(), "{thread}");
    }
    eprintln!("record_input statements for 10 and 200 messages: {counts:?}");
    assert!(counts[0] > 0, "SQL query counting must be active");
    assert_eq!(counts[0], counts[1], "{counts:?}");
}

/// F9 (performance review): renewing the leases of a process sends the same few statements
/// whether it holds 2 runs or 16, and still renews exactly the runs it holds.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_renewal_sends_a_fixed_number_of_statements() {
    let Some(db) = database().await else { return };
    let mut held = Vec::new();
    for i in 0..16 {
        let writer = running(&db.harness, &format!("t-{i}"), "r-1", AGENT, Some(KIM)).await;
        held.push((writer.run.clone(), writer.fence.attempt));
    }
    let count = async |runs: &[(stonetread_core::RunRef, u32)]| {
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = trace_this_thread(Count {
            target: "sqlx::query",
            seen: seen.clone(),
        });
        let states = db
            .harness
            .store
            .renew_leases(POD_1, runs, LEASE)
            .await
            .unwrap();
        drop(counting);
        (seen.load(std::sync::atomic::Ordering::SeqCst), states)
    };
    let (few, states) = count(&held[..2]).await;
    assert!(
        states
            .iter()
            .all(|state| matches!(state, LeaseState::Renewed { .. }))
    );
    let mut with_a_stranger = held.clone();
    with_a_stranger.push((run_ref("t-0", "r-9"), 1));
    with_a_stranger.push((held[1].0.clone(), held[1].1 + 1));
    let (many, states) = count(&with_a_stranger).await;
    eprintln!("renew_leases statements for 2 and 18 runs: {few}, {many}");
    assert!(few > 0, "SQL query counting must be active");
    assert_eq!(few, many);
    assert!(
        states[..16]
            .iter()
            .all(|state| matches!(state, LeaseState::Renewed { .. }))
    );
    assert_eq!(states[16..], [LeaseState::Lost, LeaseState::Lost]);
}

/// F8 (performance review): stopping a thread costs what can be stopped, not the thread's
/// history: a thread with 20 finished runs and one running sends as many statements as one
/// with 2 finished runs and one running, and the running run is asked to stop in both.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn stopping_a_thread_costs_what_can_be_stopped() {
    let Some(db) = database().await else { return };
    let mut counts = Vec::new();
    for (thread, finished) in [("t-short", 2), ("t-long", 20)] {
        for i in 0..finished {
            let mut writer =
                running(&db.harness, thread, &format!("r-{i}"), AGENT, Some(KIM)).await;
            writer
                .finish(&*db.harness.store, finish(RunStatus::Succeeded))
                .await;
        }
        running(&db.harness, thread, "r-live", AGENT, Some(KIM)).await;
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = trace_this_thread(Count {
            target: "sqlx::query",
            seen: seen.clone(),
        });
        let stopped = db
            .harness
            .store
            .cancel(
                CancelTarget::Thread(thread.into()),
                CLIENT_TOOL_TIMEOUT,
                &quiet,
            )
            .await
            .unwrap();
        drop(counting);
        assert_eq!(stopped.requested, [run_ref(thread, "r-live")]);
        counts.push(seen.load(std::sync::atomic::Ordering::SeqCst));
    }
    eprintln!("cancel(Thread) statements with 2 and 20 finished runs: {counts:?}");
    assert!(counts[0] > 0, "SQL query counting must be active");
    assert_eq!(counts[0], counts[1], "{counts:?}");
}

/// D9: the pool `MysqlStore::connect` makes logs no statement text, slow statements included:
/// a write cycle held over a second writes a person's text into its script (as hex), and
/// nothing logged meanwhile holds that text, plain or in hex. The same flush on a pool with
/// sqlx's default logging shows the text in a `WARN` slow statement, so the capture would see
/// it.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_slow_statement_logs_no_payload_text() {
    let Some(db) = database().await else { return };
    let writer = running(&db.harness, "t-1", "r-1", AGENT, Some(KIM)).await;
    let secret = "비밀번호는 hunter2-7741";
    let hex = secret.bytes().fold(String::new(), |mut hex, byte| {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    let found = |seen: &[String]| {
        seen.iter()
            .any(|line| line.contains(secret) || line.to_lowercase().contains(&hex))
    };

    let quiet_store = MysqlStore::connect(&db.url)
        .await
        .unwrap()
        .with_clock(db.clock.clone());
    let seen = logged_while_slow(&db, &quiet_store, &writer, writer.fence, secret).await;
    assert!(!found(&seen), "{seen:#?}");

    // The control: sqlx's defaults log the slow script, text and all.
    let options: MySqlConnectOptions = db.url.parse().unwrap();
    let pool = MysqlStore::pool_options()
        .connect_with(options.timezone(Some("+00:00".to_owned())))
        .await
        .unwrap();
    let logging_store = MysqlStore::from_pool(pool)
        .await
        .unwrap()
        .with_clock(db.clock.clone());
    let seen = logged_while_slow(&db, &logging_store, &writer, writer.fence.next(), secret).await;
    assert!(
        seen.iter()
            .any(|line| line.starts_with("WARN sqlx::query") && line.to_lowercase().contains(&hex)),
        "{seen:#?}"
    );
}

#[test]
fn a_query_logged_first_on_another_thread_does_not_silence_this_counter() {
    fn query() {
        if tracing::enabled!(target: "sqlx::query", tracing::Level::DEBUG) {
            tracing::debug!(target: "sqlx::query", "test statement");
        }
    }

    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _counting = trace_this_thread(Count {
        target: "sqlx::query",
        seen: seen.clone(),
    });
    std::thread::spawn(query).join().unwrap();
    query();
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// Counts the log events whose target starts with `target`. sqlx reports each statement it
/// sends to the server, once, as a `sqlx::query` event; the store logs each transaction it
/// runs again.
struct Count {
    target: &'static str,
    seen: Arc<std::sync::atomic::AtomicUsize>,
}

impl tracing::Subscriber for Count {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target().starts_with(self.target) {
            self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// `flush_events` for three runs in three threads is one round trip to the server, its commit
/// included (storage.md "쓰기 주기"): one statement batch, and no ping before it, since the
/// store's pool does not test a connection before each use (M-2).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_write_cycle_is_one_round_trip() {
    let Some(db) = database().await else { return };
    let mut batches = Vec::new();
    for i in 0..3 {
        let writer = running(&db.harness, &format!("t-{i}"), "r-1", AGENT, Some(KIM)).await;
        batches.push(EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![draft("TEXT_MESSAGE_START"), draft("TEXT_MESSAGE_CONTENT")],
        });
    }
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting = trace_this_thread(Count {
        target: "sqlx::query",
        seen: sent.clone(),
    });
    let written = db.harness.store.flush_events(batches).await.unwrap();
    drop(counting);

    assert!(written.iter().all(Fenced::is_applied), "{written:?}");
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// An application may use a single-connection pool for reporting. Another worker
/// toggles the journal and the corresponding total in one write. Every reader
/// sees one revision even with strict grouping and another reader queued.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_has_one_snapshot_across_pools_and_concurrent_updates() {
    use stonetread_core::{Author, TaskStatus, UsageSource};
    let Some(db) = database().await else { return };
    let writer = db.store().await;
    writer.pool().execute(
        "INSERT INTO st_execution_scopes (id,scope_key) VALUES (71,'thread');
         INSERT INTO st_threads (id,thread_key) VALUES (71,'thread');
         INSERT INTO st_execution_scopes (id,scope_key,parent_scope_id) VALUES (72,' task',71);
         INSERT INTO st_agent_teams(root_key,scope_id,thread_key,revision,active,state) VALUES
          ('task',71,'thread',1,0,JSON_OBJECT('by',JSON_OBJECT('id','user:kim'),
           'jobs',JSON_OBJECT('task',JSON_OBJECT('view',JSON_OBJECT(
              'id','task','root_id','task','instance_id','task','requested_by','user:kim',
              'agent','agent','status','completed')))));
         INSERT INTO st_runs (id,scope_id,run_key,agent_key,status,requested_by,request,token_usage) VALUES
          (101,72,'task','agent','succeeded','user:kim',
           JSON_OBJECT('team',JSON_OBJECT('thread','thread','root','task','instance','task','task','task')),
           JSON_OBJECT('steps',1,'usage',JSON_OBJECT('input_tokens',2,'output_tokens',1,'cached_tokens',0,'reasoning_tokens',0)))"
    ).await.unwrap();
    let pool = MysqlStore::pool_options()
        .max_connections(1)
        .connect_with(MysqlStore::connect_options(&db.url).unwrap())
        .await
        .unwrap();
    pool.execute("SET SESSION sql_mode = CONCAT_WS(',', @@SESSION.sql_mode, 'ONLY_FULL_GROUP_BY')")
        .await
        .unwrap();
    let reader = MysqlStore::from_pool(pool).await.unwrap();
    let updates = async {
        for i in 0..ROUNDS {
            let waiting = i % 2 == 0;
            let mut tx = writer.pool().begin().await.unwrap();
            sqlx::query(
                "UPDATE st_agent_teams SET active=?, revision=revision+1, \
                 state=JSON_SET(state, '$.jobs.task.view.status', ?) WHERE scope_id=71",
            )
            .bind(waiting)
            .bind(if waiting { "waiting" } else { "completed" })
            .execute(&mut *tx)
            .await
            .unwrap();
            tokio::task::yield_now().await;
            sqlx::query("UPDATE st_runs SET status=?, token_usage=JSON_SET(token_usage,'$.usage.input_tokens',?) WHERE id=101")
                .bind(if waiting { "queued" } else { "succeeded" })
                .bind(if waiting { 1_u64 } else { 2_u64 })
                .execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        }
    };
    let sample = || async {
        for _ in 0..ROUNDS {
            let report = reader
                .thread_usage(&ThreadId::from("thread"), &Author::user("kim"))
                .await
                .unwrap();
            let [task] = report.tasks.as_slice() else {
                panic!("one task expected")
            };
            let waiting = task.status == TaskStatus::Waiting;
            assert_eq!(report.active, waiting);
            // The SQL fixture predates usage provenance. Updates only change
            // input_tokens and must not turn it into a provider report.
            let usage = task.usage;
            assert_eq!(usage.input_tokens, if waiting { 1 } else { 2 });
            assert_eq!(usage.output_tokens, 1);
            assert_eq!((usage.reasoning_tokens, usage.cached_tokens), (0, 0));
            assert_eq!(usage.source, UsageSource::Unknown);
            assert_eq!((usage.cache_read(), usage.cache_write()), (None, None));
            assert_eq!(report.usage, task.subtree_usage);
            assert_eq!(report.runs.len(), 1);
            let journal = reader
                .task_journal(&ThreadId::from("thread"), "task", &Author::user("kim"))
                .await
                .unwrap()
                .unwrap();
            // This is a later snapshot. Its own status and run must agree.
            assert_eq!(journal.unfinished, journal.status == TaskStatus::Waiting);
            assert_eq!(journal.run_ids, ["task"]);
        }
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(updates, sample(), sample());
    })
    .await
    .unwrap();
    let isolation: String = sqlx::query_scalar("SELECT @@SESSION.transaction_isolation")
        .fetch_one(reader.pool())
        .await
        .unwrap();
    assert_eq!(isolation, "READ-COMMITTED");
}

/// Pause at a connection boundary, without relying on which worker wins a race.
/// A sorted read must not choose a queued ID and return its later running row.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn sorted_run_filters_and_rows_come_from_one_snapshot() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let Some(db) = database().await else { return };
    let queued = contract::build::queued(&db.harness, "ordered", "one", AGENT, Some(KIM)).await;
    let key = queued.run_ref();
    let writer = db.store().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let target = key.clone();
    let pool = MysqlStore::pool_options()
        .max_connections(1)
        .before_acquire(move |_, _| {
            let nth = counter.fetch_add(1, Ordering::SeqCst);
            let writer = writer.clone();
            let target = target.clone();
            Box::pin(async move {
                if nth == 1 {
                    let result = writer.start_run(&target, start_by(POD_1)).await.unwrap();
                    assert!(matches!(result, StartOutcome::Started(_)));
                }
                Ok(true)
            })
        })
        .connect(&db.url)
        .await
        .unwrap();
    let reader = MysqlStore::from_pool(pool).await.unwrap();
    reads.store(0, Ordering::SeqCst);
    let query = stonetread_core::RunQuery::new("ordered")
        .statuses([RunStatus::Queued])
        .highest_input_first()
        .limit(1);
    let rows = reader.runs(&query).await.unwrap();
    // On an atomic implementation this second lookup triggers the competing start.
    let current = reader.run(&key).await.unwrap().unwrap();
    assert_eq!(current.status, RunStatus::Running);
    assert_eq!(rows, [queued]);
}
