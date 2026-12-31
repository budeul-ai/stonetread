//! Group 4.7: stop, and what it closes (runtime.md "중지").

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use serde_json::json;
use stonetread_core::{
    AllowedBy, ExecutionScope, Outcome, QuestionId, QuestionStatus, RunStatus, ToolCallId,
    ToolCallStart, ToolCallStatus,
};
use stonetread_engine::RunHandle;
use support::*;

async fn held(h: &Harness, t: &ExecutionScope, agent: &str) -> (RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(agent, vec![Act::Hold(hold.clone())]);
    let handle = h.a().engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    (handle, hold)
}

/// `agent` for person 1 ends interrupted on an approval of call `id`.
async fn interrupted(h: &Harness, t: &ExecutionScope, agent: &str, id: &str) -> RunHandle {
    let call_id = ToolCallId::from(id);
    h.body.script(
        agent,
        vec![
            call(id, "send", false),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&call_id, Some(&person("1")))],
            ),
        ],
    );
    let handle = h
        .a()
        .engine
        .run(ask(t, agent).requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&handle.run_ref(), RunStatus::Interrupted)
        .await;
    h.wait_ended(&handle.run_ref(), 1).await;
    handle
}

/// `agent` ends succeeded with a client tool call `id` open.
async fn with_client_call(h: &Harness, t: &ExecutionScope, agent: &str, id: &str) -> RunHandle {
    let call_id = ToolCallId::from(id);
    h.body.script(
        agent,
        vec![
            call(id, "open", false),
            ends_on(RunStatus::Succeeded, vec![client_tool(&call_id)]),
        ],
    );
    let handle = h.a().engine.run(ask(t, agent)).await.unwrap();
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    h.wait_ended(&handle.run_ref(), 1).await;
    handle
}

crate::both!(
    a_stop_requested_elsewhere_is_seen_within_one_write_cycle,
    threads
);
async fn a_stop_requested_elsewhere_is_seen_within_one_write_cycle(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let (r, _hold) = held(&h, &t, "a").await;
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    assert!(
        h.body.log.ended(&r.run_id).is_empty(),
        "not seen before A looks"
    );
    h.a().tick_lease().await;
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    let finished = payloads(&h.events(&t).await, "RUN_FINISHED");
    assert_eq!(
        finished.last().unwrap()["outcome"],
        json!({ "type": "cancelled" })
    );
    assert!(
        h.body
            .log
            .entries()
            .iter()
            .any(|e| e.act == "hold" && e.outcome == "cancelled")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_requested_on_the_owner_is_seen_at_once() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (r, _hold) = held(&h, &t, "a").await;
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_eq!(
        h.a().store.count("cancel_requests"),
        0,
        "no tick was needed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_queued_run_cancels_it_without_starting() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, &t, "a").await;
    let b = h.a().engine.run(ask(&t, "b")).await.unwrap();
    h.a().engine.cancel(&b.run_ref()).await.unwrap();
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Cancelled);
    assert!(
        h.events(&t)
            .await
            .iter()
            .all(|event| !(event.event_type == "RUN_STARTED"
                && event.run_id.as_ref() == Some(&b.run_id)))
    );
    assert_eq!(b.wait().await.unwrap().outcome, Outcome::Cancelled);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_closes_open_questions_and_cancels_waiting_and_approved_calls() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "a", "a1").await;
    with_client_call(&h, &t, "k", "k1").await;
    interrupted(&h, &t, "d", "d1").await;
    let (c, _hold) = held(&h, &t, "c").await;
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&"d1".into())], &person("1"))
        .await
        .unwrap();
    assert_eq!(
        h.call(&t, &"d1".into()).await.status,
        ToolCallStatus::Approved
    );
    h.a().engine.cancel_thread(&t).await.unwrap();
    for question in ["a1", "k1"] {
        let record = h.question(&t, &QuestionId::from(question)).await;
        assert_eq!(record.status, QuestionStatus::Cancelled, "{question}");
    }
    for id in ["a1", "k1", "d1"] {
        assert_eq!(
            h.call(&t, &id.into()).await.status,
            ToolCallStatus::Cancelled,
            "{id}"
        );
    }
    assert_eq!(
        h.run(&carrying.run_ref()).await.status,
        RunStatus::Cancelled
    );
    let news: Vec<_> = h
        .events(&t)
        .await
        .into_iter()
        .filter(|event| event.payload["kind"] == "closed")
        .map(|event| (event.run_id, event.payload["question"].clone()))
        .collect();
    assert_eq!(news.len(), 2);
    assert!(news.iter().all(|(run, _)| run.as_ref() == Some(&c.run_id)));
    h.wait_status(&c.run_ref(), RunStatus::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_call_does_not_start_after_a_stop() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = interrupted(&h, &t, "a", "c1").await;
    // The carrier runs and is busy (a model response, say) when the stop comes.
    let busy = Hold::new();
    h.body.script(
        "a",
        vec![
            Act::Work(busy.clone()),
            start_approved("c1"),
            end(RunStatus::Succeeded),
        ],
    );
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    busy.entered().await;
    h.a().engine.cancel(&a.run_ref()).await.unwrap();
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Cancelled
    );
    busy.release();
    h.wait_ended(&carrying.run_ref(), 1).await;
    let tried = h
        .body
        .log
        .entries()
        .into_iter()
        .find(|entry| entry.act == "do")
        .unwrap();
    assert_eq!(tried.outcome, "[WrongStatus(Cancelled)]");
}

/// The carrier's first act: start the approved call `id`.
fn start_approved(id: &str) -> Act {
    let id = ToolCallId::from(id);
    act(move |ctx| {
        let id = id.clone();
        async move {
            let started = ctx
                .port
                .start_tool_calls(vec![ToolCallStart {
                    tool_call_id: id,
                    allowed_by: AllowedBy::Approval,
                    grant_id: None,
                    account: None,
                    account_owner: None,
                    target: None,
                    retry: false,
                }])
                .await?;
            Ok(format!("{started:?}"))
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_cancels_an_earlier_runs_call_that_its_question_names() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let mut unknown = stonetread_core::RunFinish::new(RunStatus::Succeeded);
    unknown.tool_call_updates = vec![stonetread_core::ToolCallUpdate {
        tool_call_id: c1.clone(),
        expect: vec![ToolCallStatus::Running],
        status: ToolCallStatus::Unknown,
        account: None,
        account_owner: None,
        target: None,
        error: None,
        result: None,
        allowed_by: None,
    }];
    h.body
        .script("a", vec![call("c1", "work", true), Act::End(unknown)]);
    let r1 = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&r1.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Unknown);
    let retry = stonetread_core::NewQuestion {
        question_id: QuestionId::retry_of(&c1),
        kind: stonetread_core::QuestionKind::Retry,
        blocking: true,
        gates_call: true,
        tool_call_id: Some(c1.clone()),
        body: stonetread_core::QuestionBody {
            message: "Run it again?".into(),
            requested_by: Some(person("1")),
            ..stonetread_core::QuestionBody::default()
        },
        expires_in: None,
    };
    h.body
        .script("a", vec![ends_on(RunStatus::Interrupted, vec![retry])]);
    let r2 = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&r2.run_ref(), RunStatus::Interrupted).await;
    h.a().engine.cancel(&r2.run_ref()).await.unwrap();
    let question = h.question(&t, &QuestionId::retry_of(&c1)).await;
    assert_eq!(question.status, QuestionStatus::Cancelled);
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_carrier_cancels_the_asking_runs_approved_call_and_its_other_questions() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (c1, c2) = (ToolCallId::from("c1"), ToolCallId::from("c2"));
    h.body.script(
        "a",
        vec![
            call("c2", "look", true),
            Act::Post(posted(&c2, Some(&person("1")))),
            call("c1", "send", false),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&c1, Some(&person("1")))],
            ),
        ],
    );
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&a.run_ref(), RunStatus::Interrupted).await;
    let (x, x_hold) = held(&h, &t, "x").await;
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrier.status, Some(RunStatus::Queued));
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Cancelled);
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
    let posted_question = h.question(&t, &QuestionId::posted(&c2, 1)).await;
    assert_eq!(posted_question.status, QuestionStatus::Cancelled);
    x_hold.release();
    h.wait_status(&x.run_ref(), RunStatus::Succeeded).await;
    let runs = h.runs(&t).await.len();
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), runs, "no new carrier");
}

crate::both!(stopping_the_asking_run_stops_its_running_carrier, threads);
async fn stopping_the_asking_run_stops_its_running_carrier(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    // Asked on another engine: the owner sees it at its next look.
    let t = thread("t");
    let a = interrupted(&h, &t, "a", "c1").await;
    h.body.script("a", vec![Act::Hold(Hold::new())]);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![approve(&"c1".into())], &person("1"))
        .await
        .unwrap();
    h.wait_status(&carrier.run_ref(), RunStatus::Running).await;
    h.b().engine.cancel(&a.run_ref()).await.unwrap();
    h.a().tick_lease().await;
    h.wait_status(&carrier.run_ref(), RunStatus::Cancelled)
        .await;

    // Asked on the owner: it is in `requested`, and fires without a tick.
    let u = thread("u");
    let a = interrupted(&h, &u, "a", "d1").await;
    h.body.script("a", vec![Act::Hold(Hold::new())]);
    let carrier = h
        .a()
        .engine
        .answer(&u, vec![approve(&"d1".into())], &person("1"))
        .await
        .unwrap();
    h.wait_status(&carrier.run_ref(), RunStatus::Running).await;
    h.a().store.forget();
    h.a().engine.cancel(&a.run_ref()).await.unwrap();
    h.wait_status(&carrier.run_ref(), RunStatus::Cancelled)
        .await;
    assert_eq!(h.a().store.count("cancel_requests"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_an_interrupted_run_closes_its_questions_and_keeps_its_status() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = interrupted(&h, &t, "a", "c1").await;
    h.a().engine.cancel(&a.run_ref()).await.unwrap();
    assert_eq!(
        h.question(&t, &"c1".into()).await.status,
        QuestionStatus::Cancelled
    );
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(h.run(&a.run_ref()).await.status, RunStatus::Interrupted);
    assert_eq!(h.runs(&t).await.len(), 1, "no carrying run");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_succeeded_run_with_an_open_client_call_closes_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let a = with_client_call(&h, &t, "a", "c1").await;
    h.a().engine.cancel(&a.run_ref()).await.unwrap();
    assert_eq!(
        h.question(&t, &"c1".into()).await.status,
        QuestionStatus::Cancelled
    );
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(h.run(&a.run_ref()).await.status, RunStatus::Succeeded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_closes_questions_that_do_not_wait() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let c1 = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            call("c1", "work", true),
            Act::Post(posted(&c1, None)),
            Act::Hold(hold.clone()),
        ],
    );
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    let question = h.question(&t, &QuestionId::posted(&c1, 1)).await;
    assert_eq!(question.status, QuestionStatus::Cancelled);
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_thread_stops_the_running_run_and_every_queued_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (a, _hold) = held(&h, &t, "a").await;
    let b = h.a().engine.run(ask(&t, "b")).await.unwrap();
    let c = h.a().engine.run(ask(&t, "c")).await.unwrap();
    h.a().engine.cancel_thread(&t).await.unwrap();
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Cancelled);
    assert_eq!(h.run(&c.run_ref()).await.status, RunStatus::Cancelled);
    h.a().tick_lease().await;
    h.wait_status(&a.run_ref(), RunStatus::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_merged_run_stops_the_run_that_merged_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (first, after) = (Hold::new(), Hold::new());
    h.body.script(
        "a",
        vec![
            Act::Hold(first.clone()),
            Act::BeginStep { merge: true },
            Act::Hold(after.clone()),
        ],
    );
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    first.entered().await;
    let q = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    first.release();
    after.entered().await;
    assert_eq!(h.run(&q.run_ref()).await.status, RunStatus::Merged);
    h.a().engine.cancel(&q.run_ref()).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_eq!(h.run(&q.run_ref()).await.status, RunStatus::Merged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_queued_run_is_not_told_to_observers() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let (_a, hold) = held(&h, &t, "a").await;
    let b = h.a().engine.run(ask(&t, "b")).await.unwrap();
    h.a().engine.cancel(&b.run_ref()).await.unwrap();
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
    h.advance(std::time::Duration::from_mins(1));
    h.a().tick_sweep().await;
    assert_eq!(h.observer.count(), 0);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_an_unknown_run_is_run_not_found() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![said("1", "hello")])
        .await
        .unwrap();
    let error = h
        .a()
        .engine
        .cancel(&run_ref(&t, &"nope".into()))
        .await
        .unwrap_err();
    assert_eq!(error.code(), stonetread_core::ErrorCode::RunNotFound);
}
