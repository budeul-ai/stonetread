//! A task can be idle for longer than its running-time budget. Its absolute
//! deadline still bounds every turn, question and replay after a restart.
use super::*;
use stonetread::testing::Pause;
use stonetread::{
    ErrorCode,
    task::{TaskEvent, TaskInputStatus},
};

const ACTIVE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_hours(1);

fn options() -> TaskOptions {
    TaskOptions::new().task_timeout(2 * HOUR)
}

fn wait() -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"any","timeout_ms":7_200_000}),
    )
}

fn event() -> TaskEvent {
    TaskEvent::new("checks", "result", "ready").unwrap()
}

async fn validate(app: &App, rt: &Runtime) {
    for invalid in [
        Duration::ZERO,
        Duration::from_nanos(999_999),
        Duration::from_hours(367 * 24),
    ] {
        assert_eq!(
            rt.start_task(
                stonetread::TaskRequest::new(&app.thread, "mail", &app.user, "invalid", "Read")
                    .options(TaskOptions::new().task_timeout(invalid))
            )
            .await
            .err()
            .unwrap()
            .code(),
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(rt.tasks(&app.thread).await.unwrap(), []);
}

async fn elapsed(app: App) {
    let pause = Pause::new();
    app.script(
        "mail",
        [
            Reply::text("First").pause_after(0, pause.clone()),
            wait(),
            send("first"),
            Reply::text("Done"),
            send("too late"),
            wait(),
        ],
    );
    let build = |store| {
        app.builder(store)
            .worker(stonetread::WorkerSettings {
                max_concurrent_runs: 1,
                lease_duration: 4 * HOUR,
                ..crate::support::test_worker()
            })
            .limits(stonetread::ExecutionLimits {
                operation_timeout: Some(ACTIVE),
                ..stonetread::ExecutionLimits::default()
            })
    };
    let one = build(&app.store).build().await.unwrap();
    validate(&app, &one).await;
    let first = app.task(&one, "first", options()).await;
    pause.entered().await;
    let queued = app.task(&one, "queued", options()).await;
    app.clock.advance(HOUR / 2 + Duration::from_secs(60));
    assert_eq!(queued.snapshot().await.unwrap().status, TaskStatus::Queued);
    pause.release();
    completed(&first).await;
    support::wait_until("the queued task to park", || async {
        queued.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    one.test_control().kill().await;
    drop(one);
    app.clock.advance(HOUR / 2 + Duration::from_secs(60));
    let two = build(&app.peer).build().await.unwrap();
    let same = app.task(&two, "queued", options()).await;
    assert_eq!(same.id(), queued.id());
    assert!(
        two.start_task(
            stonetread::TaskRequest::new(&app.thread, "mail", &app.user, "queued", "Send mail")
                .options(TaskOptions::new().task_timeout(3 * HOUR))
        )
        .await
        .is_err()
    );
    assert_eq!(app.model.requests_for("mail").len(), 2);
    let receipt = same.deliver_event(&app.user, event()).await.unwrap();
    assert_eq!(receipt.status, TaskInputStatus::Scheduled);
    let q = app.question(&same).await;
    app.clock.advance(HOUR / 2 + Duration::from_secs(60));
    app.answer(&two, Answer::approve(&q.id)).await;
    completed(&same).await;
    assert_eq!(
        same.deliver_event(&app.user, event()).await.unwrap(),
        receipt
    );
    assert_eq!(app.sent().len(), 1);

    let overdue = app.task(&two, "approval", options()).await;
    let pending = app.question(&overdue).await;
    let waiting = app.task(&two, "external", options()).await;
    support::wait_until("a second message wait", || async {
        waiting.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    two.test_control().kill().await;
    drop(two);
    app.clock.advance(2 * HOUR + Duration::from_secs(1));
    let rt = build(&app.store).build().await.unwrap();
    let expired = app.task(&rt, "approval", options()).await;
    assert_eq!(expired.id(), overdue.id());
    assert!(
        rt.answer(&app.thread, [Answer::approve(pending.id)], &app.user)
            .await
            .is_err()
    );
    assert_eq!(expired.wait().await.unwrap().status, TaskStatus::Expired);
    let late = app.task(&rt, "external", options()).await;
    assert!(late.deliver_event(&app.user, event()).await.is_err());
    assert_eq!(late.wait().await.unwrap().status, TaskStatus::Expired);
    assert_eq!(app.sent().len(), 1);
    app.finish(rt).await;
}

async fn active_time(app: App) {
    let pause = Pause::new();
    app.script("mail", [wait().pause_after(0, pause.clone())]);
    let rt = app
        .builder(&app.store)
        .worker(stonetread::WorkerSettings {
            lease_duration: HOUR,
            ..crate::support::test_worker()
        })
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(ACTIVE),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    let task = app.task(&rt, "active", options()).await;
    pause.entered().await;
    // The persisted turn took more than the active budget. A new turn must
    // not get another budget just because it was woken by an event.
    app.clock.advance(ACTIVE + Duration::from_secs(1));
    pause.release();
    support::wait_until("a committed wait", || async {
        task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    task.deliver_event(&app.user, event()).await.unwrap();
    let done = task.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Failed);
    assert!(
        done.error
            .as_deref()
            .is_some_and(|e| e.contains("BUDGET_EXCEEDED")),
        "{done:?}"
    );
    assert_eq!(app.model.requests_for("mail").len(), 1);
    app.finish(rt).await;
}

async fn suite(store: Arc<dyn Store>, peer: Arc<dyn Store>, clock: ClockOffset) {
    Box::pin(elapsed(App::new(
        store.clone(),
        peer.clone(),
        clock.clone(),
    )))
    .await;
    Box::pin(active_time(App::new(store, peer, clock))).await;
}

#[tokio::test]
async fn memory() {
    let clock = ClockOffset::new();
    let store = Arc::new(MemoryStore::with_clock(clock.clone()));
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(suite(store.clone(), store, clock)),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql() {
    let Some(db) = TestDatabase::create("stduration_qa").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(suite(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            db.clock().clone(),
        )),
    )
    .await
    .unwrap();
}
