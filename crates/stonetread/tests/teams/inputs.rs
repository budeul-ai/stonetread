//! Private mailbox delivery and observation through the public SDK.
use super::{
    Arc, ClockOffset, Duration, Pause, Reply, ScriptedProvider, Shared, TaskHandle, TaskStatus,
    TestDatabase, author, host, model_input, spawn, start, support, wait, waiting,
};
use stonetread::prelude::*;

fn event(reference: &str) -> TaskEvent {
    TaskEvent::new("checks", "e1", reference).unwrap()
}

fn key() -> TaskInputKey {
    TaskInputKey::event("checks", "e1")
}

async fn assert_inaccessible(task: &TaskHandle, by: &Author) {
    assert!(task.input_receipt(by, key()).await.is_err());
    assert!(task.deliver_event(by, event("report_1")).await.is_err());
}

async fn concurrent_delivery(first: Shared, second: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::text("Draft").pause_after(0, pause.clone()),
            Reply::text("Reviewed"),
        ],
    );
    let policy = Collaboration::new().max_messages(2);
    let one = host(first, &clock, &model, policy.clone()).await;
    let two = host(second, &clock, &model, policy).await;
    let thread = ThreadId::generate();
    let by = author();
    let a = start(&one, &thread).await;
    pause.entered().await;
    let b = two.task_handle(&thread, a.id()).await.unwrap();
    assert_eq!(b.input_receipt(&by, key()).await.unwrap(), None);
    assert_inaccessible(&b, &Author::user("pat")).await;
    let (x, y) = tokio::join!(
        a.deliver_event(&by, event("report_1")),
        b.deliver_event(&by, event("report_1"))
    );
    let queued = x.unwrap();
    assert_eq!(queued, y.unwrap());
    assert_eq!(
        (queued.status, queued.seq, queued.run_id),
        (TaskInputStatus::Queued, Some(1), None)
    );
    assert!(b.deliver_event(&by, event("changed")).await.is_err());
    // Steering and events share a sequence and a budget, but never an ID space.
    b.steer(&by, "e1", "Check the date.").await.unwrap();
    assert!(
        a.deliver_event(&by, TaskEvent::new("other", "e1", "r").unwrap())
            .await
            .is_err()
    );
    let steering = a
        .input_receipt(&by, TaskInputKey::steer("e1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (steering.status, steering.seq),
        (TaskInputStatus::Queued, Some(2))
    );
    pause.release();
    assert_eq!(b.wait().await.unwrap().status, TaskStatus::Completed);
    let saved = a.input_receipt(&by, key()).await.unwrap().unwrap();
    assert_eq!(
        (saved.status, saved.seq),
        (TaskInputStatus::Scheduled, Some(1))
    );
    assert_eq!(
        b.deliver_event(&by, event("report_1")).await.unwrap(),
        saved
    );
    assert!(b.deliver_event(&by, event("conflict")).await.is_err());
    let usage = one.task_usage(&thread, a.id(), &by).await.unwrap();
    assert_eq!(usage.run_ids.len(), 2);
    assert_eq!(saved.run_id.as_ref(), usage.run_ids.get(1));
    let control = b
        .input_receipt(&by, TaskInputKey::steer("e1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (control.status, control.run_id),
        (TaskInputStatus::Scheduled, saved.run_id)
    );
    a.steer(&by, "e1", "Check the date.").await.unwrap();
    assert!(a.steer(&by, "e1", "Different").await.is_err());
    let input = model_input(&model, "lead", 1);
    assert_eq!(input.matches("report_1").count(), 1);
    assert_eq!(input.matches("Check the date.").count(), 1);
    assert!(input.contains("\"kind\":\"event\""), "{input}");
    assert_eq!(
        one.stored_messages(&thread).await.unwrap(),
        Vec::<StoredMessage>::new()
    );
    let mut public = two
        .subscribe(&thread, Subscribe::beginning().until_idle())
        .await
        .unwrap();
    while let Some(frame) = public.next().await {
        let frame = frame.unwrap();
        let text = frame.text();
        assert!(!text.contains("report_1") && !text.contains("Check the date."));
    }
    assert_inaccessible(&a, &Author::user("pat")).await;
    one.archive_thread(&thread).await.unwrap();
    assert_inaccessible(&b, &by).await;
    one.delete_thread(&thread).await.unwrap();
    assert_inaccessible(&b, &by).await;
    one.shutdown().await;
    two.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn task_input_receipts() {
    let clock = ClockOffset::new();
    let store = Arc::new(MemoryStore::with_clock(clock.clone()));
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(concurrent_delivery(store.clone(), store, clock)),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn task_input_receipts_mysql() {
    let clock = ClockOffset::new();
    let Some(db) = TestDatabase::create_with_clock("st_inputs", clock.clone()).await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(concurrent_delivery(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            clock,
        )),
    )
    .await
    .unwrap();
}

async fn an_event_honors_an_all_wait(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all"), Reply::text("Ready")])
        .script(
            "mail",
            [
                Reply::text("Partial").pause_after(0, pause.clone()),
                Reply::text("Complete"),
            ],
        );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    pause.entered().await;
    waiting(&root).await;
    let child = rt
        .task_handle(&thread, &format!("{}.1", root.id()))
        .await
        .unwrap();
    let by = author();
    let queued = root.deliver_event(&by, event("only_parent")).await.unwrap();
    assert_eq!(queued.status, TaskInputStatus::Queued);
    assert_eq!(root.snapshot().await.unwrap().status, TaskStatus::Waiting);
    assert_eq!(child.input_receipt(&by, key()).await.unwrap(), None);
    let second = child.deliver_event(&by, event("only_child")).await.unwrap();
    assert_eq!(second.seq, Some(2));
    child.steer(&by, "note", "Check today").await.unwrap();
    assert!(root.steer(&by, "note", "Check today").await.is_err());
    assert_eq!(
        root.input_receipt(&by, TaskInputKey::steer("note"))
            .await
            .unwrap(),
        None
    );
    pause.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let first = model_input(&model, "lead", 2);
    let second = model_input(&model, "mail", 1);
    assert!(
        first.contains("Complete")
            && first.contains("only_parent")
            && !first.contains("only_child")
    );
    assert!(second.contains("only_child") && !second.contains("only_parent"));
    assert_ne!(
        root.input_receipt(&by, key())
            .await
            .unwrap()
            .unwrap()
            .run_id,
        child
            .input_receipt(&by, key())
            .await
            .unwrap()
            .unwrap()
            .run_id,
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn reserved_input_survives_takeover(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            wait("any"),
            Reply::text("Interrupted").pause_after(0, paused.clone()),
            Reply::text("Recovered"),
        ],
    );
    let first = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let by = author();
    let task = start(&first, &thread).await;
    waiting(&task).await;
    let scheduled = task.deliver_event(&by, event("stable_ref")).await.unwrap();
    assert_eq!(scheduled.status, TaskInputStatus::Scheduled);
    paused.entered().await;
    let id = task.id().to_owned();
    first.test_control().kill().await;
    paused.release();
    drop(task);
    drop(first);
    clock.advance(Duration::from_secs(17));
    let other = host(store, &clock, &model, Collaboration::new()).await;
    other.test_control().tick_sweep().await;
    let task = other.task_handle(&thread, &id).await.unwrap();
    assert_eq!(
        task.deliver_event(&by, event("stable_ref")).await.unwrap(),
        scheduled
    );
    let done = task.wait().await.unwrap();
    assert_eq!(done.result.as_deref(), Some("Recovered"));
    let usage = other.task_usage(&thread, &id, &by).await.unwrap();
    assert_eq!(usage.run_ids.len(), 2);
    assert_eq!(usage.run_ids.get(1), scheduled.run_id.as_ref());
    for i in [1, 2] {
        assert_eq!(
            model_input(&model, "lead", i).matches("stable_ref").count(),
            1
        );
    }
    other.shutdown().await;
    model.assert_done();
}

async fn reservation_uses_the_first_eligible_turn(store: Shared, clock: ClockOffset) {
    let first = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            wait("any").pause_after(0, first.clone()),
            wait("any"),
            Reply::text("Done."),
        ],
    );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let task = start(&rt, &ThreadId::generate()).await;
    first.entered().await;
    let by = author();
    let first_event = event("one");
    let queued = task.deliver_event(&by, first_event.clone()).await.unwrap();
    assert_eq!(queued.status, TaskInputStatus::Queued);
    first.release();
    support::wait_until("second message wait", || async {
        model.requests_for("lead").len() == 2
            && task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let saved = task.deliver_event(&by, first_event.clone()).await.unwrap();
    assert_eq!(saved.status, TaskInputStatus::Scheduled);
    let next = task
        .deliver_event(&by, TaskEvent::new("other", "e1", "two").unwrap())
        .await
        .unwrap();
    assert_eq!(next.status, TaskInputStatus::Scheduled);
    assert_ne!(saved.run_id, next.run_id);
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(task.deliver_event(&by, first_event).await.unwrap(), saved);
    assert!(
        task.deliver_event(&by, TaskEvent::new("other", "e2", "three").unwrap())
            .await
            .is_err()
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn waiting_for_an_event_releases_the_only_slot(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new().script(
        "lead",
        [
            wait("any"),
            Reply::text("Independent"),
            Reply::text("Handled"),
        ],
    );
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .max_concurrent_runs(1)
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let by = author();
    let original = start(&rt, &thread).await;
    waiting(&original).await;
    let other = rt
        .start_task(&thread, "lead", &by, "independent", "Check status")
        .await
        .unwrap();
    assert_eq!(
        other.wait().await.unwrap().result.as_deref(),
        Some("Independent")
    );
    assert_eq!(
        original.snapshot().await.unwrap().status,
        TaskStatus::Waiting
    );
    assert!(
        model
            .requests_for("lead")
            .iter()
            .all(|request| !request.tool_names().contains(&"deliver_event"))
    );
    original
        .deliver_event(&by, event("evidence"))
        .await
        .unwrap();
    assert_eq!(
        original.wait().await.unwrap().result.as_deref(),
        Some("Handled")
    );
    assert_eq!(other.input_receipt(&by, key()).await.unwrap(), None);
    assert_eq!(
        model_input(&model, "lead", 2).matches("evidence").count(),
        1
    );
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    waiting_for_an_event_releases_the_only_slot,
    an_event_honors_an_all_wait,
    reserved_input_survives_takeover,
    reservation_uses_the_first_eligible_turn,
);
