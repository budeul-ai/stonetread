//! Private mailbox delivery and observation through the public SDK.
use super::{
    Arc, ClockOffset, Duration, Pause, Reply, ScriptedProvider, Shared, TaskHandle, TaskStatus,
    TestDatabase, author, host, model_input, spawn, start, support, wait, waiting,
};
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::{
    ErrorCode, ExecutionScope, RunStatus, StoredMessage,
    agui::Subscribe,
    task::{TaskEvent, TaskInputKey, TaskInputStatus},
};

fn event(reference: &str) -> TaskEvent {
    TaskEvent::new("checks", "e1", reference).unwrap()
}

fn key() -> TaskInputKey {
    TaskInputKey::event("checks", "e1")
}

async fn assert_inaccessible(task: &TaskHandle, by: &Author) {
    assert!(task.input_receipt(by, key()).await.is_err());
    assert!(task.input_observation(by, key()).await.is_err());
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
    let one = host(first.clone(), &clock, &model, policy.clone()).await;
    let two = host(second, &clock, &model, policy).await;
    let thread = ThreadId::generate();
    let by = author();
    let a = start(&one, &thread).await;
    pause.entered().await;
    let b = two.task_handle(&thread, a.id()).await.unwrap();
    assert_eq!(b.input_receipt(&by, key()).await.unwrap(), None);
    assert_eq!(b.input_observation(&by, key()).await.unwrap(), None);
    assert_inaccessible(&b, &Author::user("pat")).await;
    let (x, y) = tokio::join!(
        a.deliver_event(&by, event("report_1")),
        b.deliver_event(&by, event("report_1"))
    );
    let queued = x.unwrap();
    assert_eq!(queued, y.unwrap());
    let pending = b.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(pending.receipt, queued);
    assert_eq!(
        serde_json::to_value(&queued).unwrap(),
        serde_json::json!({
            "status":"queued", "seq":1, "run_id":null,
        })
    );
    assert_eq!(pending.run_status, None);
    assert!(!pending.has_output);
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
    let observed = b.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(observed.receipt, saved);
    assert_eq!(observed.run_status, Some(RunStatus::Succeeded));
    assert!(observed.has_output);
    let json = serde_json::to_string(&observed).unwrap();
    assert!(!json.contains("report_1") && !json.contains("Reviewed"));
    assert_eq!(
        b.deliver_event(&by, event("report_1")).await.unwrap(),
        saved
    );
    assert!(b.deliver_event(&by, event("conflict")).await.is_err());
    let usage = a.usage(&by).await.unwrap();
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
    assert_inaccessible(&a, &Author::user("pat")).await;
    check_private_reads(&first, &one, &two, &b).await;
    one.shutdown().await;
    two.shutdown().await;
    model.assert_done();
}

async fn check_private_reads(store: &Shared, one: &Runtime, two: &Runtime, task: &TaskHandle) {
    let thread = task.thread_id();
    let by = author();
    assert_eq!(
        one.stored_messages(thread).await.unwrap(),
        Vec::<StoredMessage>::new()
    );
    let mut public = agui::subscribe(two, thread, Subscribe::beginning().until_idle())
        .await
        .unwrap();
    while let Some(frame) = public.next().await {
        let frame = frame.unwrap();
        let text = frame.text();
        assert!(!text.contains("report_1") && !text.contains("Check the date."));
    }
    one.archive_thread(thread).await.unwrap();
    assert_inaccessible(task, &by).await;
    // A deletion marker hides the receipt even while all private rows still exist.
    store
        .delete_thread(&ExecutionScope::from(thread), &|_| vec![])
        .await
        .unwrap();
    assert_eq!(
        task.input_observation(&by, key()).await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    one.delete_thread(thread).await.unwrap();
    assert_inaccessible(task, &by).await;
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
    let observed = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(observed.receipt, scheduled);
    assert_eq!(observed.run_status, Some(RunStatus::Succeeded));
    assert!(observed.has_output);
    let usage = task.usage(&by).await.unwrap();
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
            // Nonempty text accompanying a tool call is still an intermediate step.
            Reply::text("Waiting again.").and_call(
                "wait_agent",
                serde_json::json!({"tasks":[],"mode":"any","timeout_ms":90_000}),
            ),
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
    // The first reservation only asked the scheduler to wait. The later answer
    // does not supply output for this earlier turn, even with the same event ID.
    let earlier = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(earlier.receipt, saved);
    assert!(!earlier.has_output);
    let later = task
        .input_observation(&by, TaskInputKey::event("other", "e1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(later.receipt, next);
    assert!(later.has_output);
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
        .worker(stonetread::WorkerSettings {
            max_concurrent_runs: 1,
            ..stonetread::WorkerSettings::default()
        })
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
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &by,
            "independent",
            "Check status",
        ))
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

async fn cancellation_never_promotes_a_receipt_to_output(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            wait("any"),
            Reply::text("Unfinished").pause_after(0, pause.clone()),
        ],
    );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let task = start(&rt, &ThreadId::generate()).await;
    waiting(&task).await;
    let by = author();
    let scheduled = task.deliver_event(&by, event("report")).await.unwrap();
    pause.entered().await;
    let observed = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(observed.receipt, scheduled);
    assert_eq!(observed.run_status, Some(RunStatus::Running));
    assert!(!observed.has_output);
    task.steer(&by, "note", "Still waiting").await.unwrap();
    task.cancel().await.unwrap();
    pause.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Cancelled);
    let unused = task
        .input_observation(&by, TaskInputKey::steer("note"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unused.receipt.status, TaskInputStatus::ClosedUnused);
    assert_eq!(unused.run_status, None);
    assert!(!unused.has_output);
    support::wait_until("the cancelled turn to close", || async {
        task.input_observation(&by, key())
            .await
            .unwrap()
            .unwrap()
            .run_status
            == Some(RunStatus::Cancelled)
    })
    .await;
    let closed = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(closed.receipt, scheduled);
    assert!(!closed.has_output);
    rt.shutdown().await;
    model.assert_done();
}

async fn receipt_survives_run_cleanup_but_not_conversation_deletion(
    store: Shared,
    clock: ClockOffset,
) {
    let model = ScriptedProvider::new().script("lead", [wait("any"), Reply::text("Done.")]);
    let rt = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let by = author();
    let thread = ThreadId::generate();
    let task = start(&rt, &thread).await;
    waiting(&task).await;
    task.steer(&by, "note", "Private change").await.unwrap();
    let done = task.wait().await.unwrap();
    let key = || TaskInputKey::steer("note");
    let before = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(before.run_status, Some(RunStatus::Succeeded));
    assert!(before.has_output);
    let instance = RunId::from(done.instance_id);
    let cutoff = store.now().await.unwrap() + time::Duration::SECOND;
    while rt.purge_standalone(&instance, cutoff, 1).await.unwrap() {}
    let after = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(after.receipt, before.receipt);
    assert_eq!(after.run_status, None);
    assert!(!after.has_output);
    rt.delete_thread(&thread).await.unwrap();
    let error = task.input_observation(&by, key()).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    rt.shutdown().await;
    model.assert_done();
}

async fn an_approval_continuation_does_not_supply_an_earlier_answer(
    store: Shared,
    clock: ClockOffset,
) {
    let model = ScriptedProvider::new().script(
        "lead",
        [
            wait("any"),
            Reply::call("lookup", serde_json::json!({})),
            Reply::text("A later answer."),
        ],
    );
    let lookup = Tool::builder("lookup")
        .description("Read a report.")
        .function(|_, _| async { Ok::<_, ToolError>("Found.") })
        .approval();
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .delegated_approvals(true)
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .tool(lookup)
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let by = author();
    let task = start(&rt, &thread).await;
    waiting(&task).await;
    let receipt = task.deliver_event(&by, event("original")).await.unwrap();
    let question = task
        .wait_for_questions(&by)
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    assert_eq!(receipt.run_id.as_ref(), Some(&question.run_id));
    let interrupted = task.input_observation(&by, key()).await.unwrap().unwrap();
    assert_eq!(interrupted.run_status, Some(RunStatus::Interrupted));
    assert!(!interrupted.has_output);
    rt.answer(&thread, [Answer::approve(&question.id)], &by)
        .await
        .unwrap();
    assert_eq!(
        task.wait().await.unwrap().result.as_deref(),
        Some("A later answer.")
    );
    assert_eq!(
        task.input_observation(&by, key()).await.unwrap().unwrap(),
        interrupted
    );
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    an_approval_continuation_does_not_supply_an_earlier_answer,
    cancellation_never_promotes_a_receipt_to_output,
    receipt_survives_run_cleanup_but_not_conversation_deletion,
    waiting_for_an_event_releases_the_only_slot,
    an_event_honors_an_all_wait,
    reserved_input_survives_takeover,
    reservation_uses_the_first_eligible_turn,
);
