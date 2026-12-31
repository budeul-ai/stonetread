//! Group 4.3: `starts_after` (storage.md "다른 run 뒤에 시작하는 run").

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use stonetread_core::{ErrorCode, ExecutionScope, RunStatus, ToolCallId};
use stonetread_engine::RunHandle;
use support::*;

async fn held(h: &Harness, t: &ExecutionScope, agent: &str) -> (RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(
        agent,
        vec![Act::Hold(hold.clone()), end(RunStatus::Succeeded)],
    );
    let handle = h.a().engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    (handle, hold)
}

/// A script that holds, then ends interrupted on an approval of `call`, for person 1.
fn interrupts(hold: &Hold, call_id: &str) -> Vec<Act> {
    let id = ToolCallId::from(call_id);
    vec![
        Act::Hold(hold.clone()),
        call(call_id, "send", false),
        ends_on(
            RunStatus::Interrupted,
            vec![approval(&id, Some(&person("1")))],
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_waits_while_the_run_it_starts_after_is_queued() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (c, c_hold) = held(&h, &t, "c").await;
    let a_hold = Hold::new();
    h.body.script("a", vec![Act::Hold(a_hold.clone())]);
    let a = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    assert_eq!(
        (a.status, b.status),
        (Some(RunStatus::Queued), Some(RunStatus::Queued))
    );
    c_hold.release();
    h.wait_status(&c.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&a.run_ref(), RunStatus::Running).await;
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
    a_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_waits_while_the_run_it_starts_after_runs() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (a, hold) = held(&h, &t, "a").await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    assert_eq!(b.status, Some(RunStatus::Queued));
    h.a().tick_sweep().await;
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_waits_while_the_run_it_starts_after_has_an_open_approval() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", interrupts(&hold, "c1"));
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&a.run_ref(), RunStatus::Interrupted).await;
    h.wait_ended(&a.run_ref(), 1).await;
    // Not on the finish...
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
    // ...nor on a sweep.
    h.a().tick_sweep().await;
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_waits_for_a_client_tool_call_left_open() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            call("c1", "open", false),
            ends_on(RunStatus::Succeeded, vec![client_tool(&c1)]),
        ],
    );
    let a = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&a.run_ref(), RunStatus::Succeeded).await;
    h.wait_ended(&a.run_ref(), 1).await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    assert_eq!(b.status, Some(RunStatus::Queued));
    h.a().tick_sweep().await;
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
    let carried = h
        .a()
        .engine
        .submit_tool_results(
            &t,
            vec![stonetread_core::ClientToolResult::new(&c1, "done")],
        )
        .await
        .unwrap();
    assert_eq!(carried.len(), 1);
    let carrying = carried[0].run_ref();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    // The carrying run went first: its RUN_STARTED is before b's.
    let starts: Vec<_> = h
        .events(&t)
        .await
        .into_iter()
        .filter(|event| event.event_type == "RUN_STARTED" && event.run_id.is_some())
        .map(|event| event.run_id.unwrap())
        .collect();
    let first = starts
        .iter()
        .position(|run| run == &carrying.run_id)
        .unwrap();
    let second = starts.iter().position(|run| run == &b.run_id).unwrap();
    assert!(first < second);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wait_moves_to_the_run_that_carries_the_work_on() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", interrupts(&hold, "c1"));
    let carry_hold = Hold::new();
    h.body.script(
        "a",
        vec![Act::Hold(carry_hold.clone()), end(RunStatus::Succeeded)],
    );
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&a.run_ref(), RunStatus::Interrupted).await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    let a2 = h
        .a()
        .engine
        .answer(&t, vec![approve(&ToolCallId::from("c1"))], &person("1"))
        .await
        .unwrap();
    carry_hold.entered().await;
    assert_eq!(h.run(&a2.run_ref()).await.status, RunStatus::Running);
    let waiting = h.run(&b.run_ref()).await;
    assert_eq!(waiting.starts_after, Some(a2.run_id.clone()));
    assert_eq!(waiting.status, RunStatus::Queued);
    carry_hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wait_moves_to_the_run_that_merged_the_awaited_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let after = Hold::new();
    h.body.script(
        "a",
        vec![
            Act::Hold(hold.clone()),
            Act::BeginStep { merge: true },
            Act::Hold(after.clone()),
            end(RunStatus::Succeeded),
        ],
    );
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let q = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    assert_eq!(q.status, Some(RunStatus::Queued));
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(q.run_id.clone()))
        .await
        .unwrap();
    hold.release();
    after.entered().await;
    assert_eq!(h.run(&q.run_ref()).await.status, RunStatus::Merged);
    assert_eq!(
        h.run(&b.run_ref()).await.starts_after,
        Some(r.run_id.clone())
    );
    after.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_carrying_run_waits_for_nothing() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", interrupts(&hold, "c1"));
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&a.run_ref(), RunStatus::Interrupted).await;
    let (x, x_hold) = held(&h, &t, "x").await;
    let q = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("1"))
                .starts_after(x.run_id.clone()),
        )
        .await
        .unwrap();
    assert_eq!(
        h.run(&q.run_ref()).await.starts_after,
        Some(x.run_id.clone())
    );
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&ToolCallId::from("c1"))], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrying.run_id, q.run_id);
    let record = h.run(&q.run_ref()).await;
    assert_eq!(record.continues, Some(a.run_id.clone()));
    assert_eq!(record.starts_after, None);
    x_hold.release();
    h.wait_status(&q.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_runs_never_wait_for_each_other() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", interrupts(&hold, "c1"));
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let x = h
        .a()
        .engine
        .run(ask(&t, "x").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    let q = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("1"))
                .starts_after(x.run_id.clone()),
        )
        .await
        .unwrap();
    hold.release();
    h.wait_status(&a.run_ref(), RunStatus::Interrupted).await;
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&ToolCallId::from("c1"))], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrying.run_id, q.run_id);
    h.wait_status(&q.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&x.run_ref(), RunStatus::Succeeded).await;
    let record = h.run(&q.run_ref()).await;
    assert_eq!(record.starts_after, None);
    assert_eq!(
        h.run(&x.run_ref()).await.starts_after,
        Some(q.run_id.clone())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starts_after_naming_an_unknown_run_is_run_not_found() {
    let h = Harness::memory(1).await;
    let t: ExecutionScope = thread("t");
    let error = h
        .a()
        .engine
        .run(ask(&t, "a").starts_after("nope").message(said("1", "hi")))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::RunNotFound);
    assert_empty(&h.messages(&t).await);
    assert_empty(&h.runs(&t).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_absorbed_by_the_run_it_starts_after_waits_for_nothing() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_x, hold) = held(&h, &t, "x").await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "B").requested_by(person("u")))
        .await
        .unwrap();
    assert_eq!(b.status, Some(RunStatus::Queued));
    let again = h
        .a()
        .engine
        .run(
            ask(&t, "B")
                .requested_by(person("u"))
                .starts_after(b.run_id.clone()),
        )
        .await
        .unwrap();
    assert_eq!(again.run_id, b.run_id, "absorbed by b");
    assert_eq!(h.run(&b.run_ref()).await.starts_after, None);
    hold.release();
}
