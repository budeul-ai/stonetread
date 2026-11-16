//! Group 4.6 (and brief 5c): news written outside a run (output.md "run이 아닌 소식"). The plans
//! are the test translator's: a `CUSTOM` in the running run, or a wrapping run.

// The scenarios use the brief's short names (h the harness, t a thread, a, b, r runs), and the
// support code fails by panicking, like the tests it serves.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{Message, RunStatus, StoredEvent, ThreadId, ToolCallId};
use stonetread_engine::RunHandle;
use support::*;

async fn held(h: &Harness, pod: usize, t: &ThreadId, agent: &str) -> (RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(
        agent,
        vec![Act::Hold(hold.clone()), end(RunStatus::Succeeded)],
    );
    let handle = h.pods[pod].engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    (handle, hold)
}

async fn interrupted(
    h: &Harness,
    t: &ThreadId,
    agent: &str,
    id: &str,
    expires: Option<Duration>,
) -> RunHandle {
    let call_id = ToolCallId::from(id);
    let mut question = approval(&call_id, Some(&person("1")));
    question.expires_in = expires;
    h.body.script(
        agent,
        vec![
            call(id, "send", false),
            ends_on(RunStatus::Interrupted, vec![question]),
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

fn news(events: &[StoredEvent]) -> Vec<&StoredEvent> {
    events
        .iter()
        .filter(|event| event.event_type == "CUSTOM" && event.payload["name"] == "test.news")
        .collect()
}

fn wraps(events: &[StoredEvent]) -> Vec<&StoredEvent> {
    events
        .iter()
        .filter(|event| event.payload["wrap"] == true)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn append_returns_the_threads_last_message_seq() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .append(&t, vec![said("1", "one")])
        .await
        .unwrap();
    let second = h
        .a()
        .engine
        .append(&t, vec![said("1", "two"), said("2", "three")])
        .await
        .unwrap();
    let seqs: Vec<_> = h.messages(&t).await.into_iter().map(|m| m.seq).collect();
    assert_eq!((first, second), (seqs[0], seqs[2]));
    assert_eq!((first, second), (1, 3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_message_is_not_news() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let mut hidden = Message::user("context only the agent reads");
    hidden.visible = false;
    hidden.for_agent = Some("a".into());
    h.body.script("a", vec![Act::Prepare(vec![hidden])]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.messages(&t).await.len(), 1, "it is stored");
    let events = h.events(&t).await;
    assert_empty(&news(&events));
    assert_empty(&wraps(&events));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn news_in_one_thread_does_not_enter_another_threads_run() {
    let h = Harness::memory(1).await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let (_r, hold) = held(&h, 0, &t1, "a").await;
    let before = h.events(&t1).await;
    h.a()
        .engine
        .append(&t2, vec![said("1", "elsewhere")])
        .await
        .unwrap();
    assert_eq!(h.events(&t1).await, before);
    assert_eq!(wraps(&h.events(&t2).await).len(), 2);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c1_a_message_with_no_run_in_progress_goes_in_a_wrapping_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let m = said("1", "hello").id("m-1");
    h.a().engine.append(&t, vec![m]).await.unwrap();
    let events = h.events(&t).await;
    let types: Vec<_> = events
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert_eq!(types, ["RUN_STARTED", "RUN_FINISHED"]);
    assert!(
        events
            .iter()
            .all(|event| event.run_id.is_none() && event.payload["wrap"] == true)
    );
    assert_eq!(events[0].payload["news"][0]["messages"], json!(["m-1"]));
}

crate::both!(
    c2_a_message_while_a_run_is_in_progress_goes_inside_it,
    threads
);
async fn c2_a_message_while_a_run_is_in_progress_goes_inside_it(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let (r, hold) = held(&h, 0, &t, "a").await;
    let before = h.run(&r.run_ref()).await.write_seq;
    h.b()
        .engine
        .append(&t, vec![said("1", "meanwhile")])
        .await
        .unwrap();
    assert_eq!(h.run(&r.run_ref()).await.write_seq, before);
    let events = h.events(&t).await;
    let inside = news(&events);
    assert_eq!(inside.len(), 1);
    assert_eq!(inside[0].run_id.as_ref(), Some(&r.run_id));
    let seq = inside[0].seq;
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let record = h.run(&r.run_ref()).await;
    assert!((record.first_event_seq.unwrap()..=record.last_event_seq.unwrap()).contains(&seq));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c3_the_request_that_starts_a_run_writes_its_message_before_the_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("1", "go")))
        .await
        .unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t).await;
    assert_eq!(events[0].payload["wrap"], true);
    assert_eq!(events[0].event_type, "RUN_STARTED");
    assert_eq!(events[1].event_type, "RUN_FINISHED");
    assert_eq!(events[1].payload["wrap"], true);
    assert_eq!(events[2].event_type, "RUN_STARTED");
    assert_eq!(events[2].run_id.as_ref(), Some(&r.run_id));
}

crate::both!(
    c4_a_message_just_after_a_finish_goes_in_a_wrapping_run,
    threads
);
async fn c4_a_message_just_after_a_finish_goes_in_a_wrapping_run(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    h.b()
        .engine
        .append(&t, vec![said("1", "after")])
        .await
        .unwrap();
    let events = h.events(&t).await;
    let finished = events
        .iter()
        .position(|event| {
            event.event_type == "RUN_FINISHED" && event.run_id.as_ref() == Some(&r.run_id)
        })
        .unwrap();
    let wrapping = wraps(&events);
    assert_eq!(wrapping.len(), 2);
    assert!(wrapping[0].seq > events[finished].seq);
}

crate::both!(
    c5_a_message_just_before_a_start_goes_in_a_wrapping_run,
    threads
);
async fn c5_a_message_just_before_a_start_goes_in_a_wrapping_run(backend: Backend) {
    let Some(h) = Setup::new(2)
        .engine_settings(0, |settings| settings.max_concurrent_runs = 1)
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let (busy, hold) = held(&h, 0, &thread("t0"), "y").await;
    let queued = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    h.b()
        .engine
        .append(&t, vec![said("1", "before")])
        .await
        .unwrap();
    hold.release();
    h.wait_status(&busy.run_ref(), RunStatus::Succeeded).await;
    // The row says `succeeded` a moment before the engine frees its one place: sweep until the
    // queued run starts.
    support::wait_until("the queued run to start", || async {
        h.a().tick_sweep().await;
        h.run(&queued.run_ref()).await.status != RunStatus::Queued
    })
    .await;
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t).await;
    let types: Vec<_> = events
        .iter()
        .take(3)
        .map(|event| (event.event_type.as_str(), event.run_id.is_some()))
        .collect();
    assert_eq!(
        types,
        [
            ("RUN_STARTED", false),
            ("RUN_FINISHED", false),
            ("RUN_STARTED", true)
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c6_an_answer_with_no_run_in_progress_carries_the_interrupts_still_open() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "x", "cx", None).await;
    interrupted(&h, &t, "y", "cy", None).await;
    let hold = Hold::new();
    h.body.script("x", vec![Act::Hold(hold.clone())]);
    let before = h.events(&t).await.len();
    h.a()
        .engine
        .answer(&t, vec![approve(&"cx".into())], &person("1"))
        .await
        .unwrap();
    let events = h.events(&t).await;
    let answer = &events[before..];
    assert_eq!(answer[0].payload["wrap"], true);
    assert_eq!(answer[1].event_type, "RUN_FINISHED");
    assert_eq!(answer[1].payload["interrupts"], json!(["cy"]));
    // x's carrying run starts only after this transaction.
    hold.entered().await;
    assert_eq!(answer[2].event_type, "RUN_STARTED");
    assert!(answer[2].run_id.is_some());
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c6b_the_last_answer_with_no_run_in_progress_finishes_the_wrapping_run_with_success() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    interrupted(&h, &t, "x", "cx", None).await;
    let before = h.events(&t).await.len();
    h.a()
        .engine
        .answer(&t, vec![approve(&"cx".into())], &person("1"))
        .await
        .unwrap();
    let events = h.events(&t).await;
    assert_eq!(events[before + 1].event_type, "RUN_FINISHED");
    assert_eq!(events[before + 1].payload["interrupts"], json!([]));
}

crate::both!(
    c7_an_answer_while_another_agents_run_is_in_progress_goes_inside_it,
    threads
);
async fn c7_an_answer_while_another_agents_run_is_in_progress_goes_inside_it(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    interrupted(&h, &t, "x", "cx", None).await;
    let (y, hold) = held(&h, 0, &t, "y").await;
    h.b()
        .engine
        .answer(&t, vec![approve(&"cx".into())], &person("1"))
        .await
        .unwrap();
    let events = h.events(&t).await;
    let answered: Vec<_> = news(&events)
        .into_iter()
        .filter(|event| event.payload["kind"] == "answered")
        .collect();
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].run_id.as_ref(), Some(&y.run_id));
    hold.release();
}

crate::both!(
    c8_an_expiry_goes_inside_a_run_in_progress_or_in_a_wrapping_run,
    threads
);
async fn c8_an_expiry_goes_inside_a_run_in_progress_or_in_a_wrapping_run(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    // A run in progress: the closed question is a CUSTOM of it.
    let t = thread("t");
    interrupted(&h, &t, "x", "cx", Some(Duration::from_secs(5))).await;
    let (y, hold) = held(&h, 0, &t, "y").await;
    h.advance(Duration::from_secs(6));
    h.b().tick_sweep().await;
    let events = h.events(&t).await;
    let closed: Vec<_> = news(&events)
        .into_iter()
        .filter(|e| e.payload["kind"] == "closed")
        .collect();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].run_id.as_ref(), Some(&y.run_id));
    hold.release();

    // None in progress: a wrapping run.
    let u = thread("u");
    interrupted(&h, &u, "w", "dx", Some(Duration::from_secs(5))).await;
    h.advance(Duration::from_secs(6));
    h.b().tick_sweep().await;
    let events = h.events(&u).await;
    let wrapping: Vec<_> = wraps(&events)
        .into_iter()
        .filter(|event| event.payload["news"][0]["kind"] == "closed")
        .collect();
    assert_eq!(wrapping.len(), 1);
    assert!(wrapping[0].run_id.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c9_a_question_closed_by_a_stop_is_told_in_the_run_in_progress() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let x = interrupted(&h, &t, "x", "cx", None).await;
    let (y, hold) = held(&h, 0, &t, "y").await;
    h.a().engine.cancel(&x.run_ref()).await.unwrap();
    let events = h.events(&t).await;
    let closed: Vec<_> = news(&events)
        .into_iter()
        .filter(|e| e.payload["kind"] == "closed")
        .collect();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].payload["question"], "cx");
    assert_eq!(closed[0].run_id.as_ref(), Some(&y.run_id));
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c12_news_never_moves_a_fence() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let x = interrupted(&h, &t, "x", "cx", Some(Duration::from_secs(5))).await;
    interrupted(&h, &t, "z", "cz", None).await;
    let hold = Hold::new();
    h.body.script(
        "y",
        vec![
            Act::Hold(hold.clone()),
            text("still mine"),
            end(RunStatus::Succeeded),
        ],
    );
    let y = h.a().engine.run(ask(&t, "y")).await.unwrap();
    hold.entered().await;
    let fence = h.run(&y.run_ref()).await.fence();
    // c2: a message; c6: an answer; c8: an expiry; c9: a stop.
    h.b()
        .engine
        .append(&t, vec![said("1", "news")])
        .await
        .unwrap();
    h.b()
        .engine
        .answer(&t, vec![approve(&"cz".into())], &person("1"))
        .await
        .unwrap();
    h.advance(Duration::from_secs(6));
    h.b().tick_sweep().await;
    h.b().engine.cancel(&x.run_ref()).await.unwrap();
    assert_eq!(h.run(&y.run_ref()).await.fence(), fence);
    assert!(news(&h.events(&t).await).len() >= 3);
    hold.release();
    h.wait_status(&y.run_ref(), RunStatus::Succeeded).await;
    let write = h.a().store.calls_of("write_step");
    assert_eq!(
        write[0].runs[0].1,
        Some(fence),
        "written with the fence it had"
    );
    assert!(write[0].ok);
}

/// The log's invariants after a race (brief 4.6 c10, c11): no gap; no wrapping event inside a
/// run; every piece of news inside the run it names; every run's `write_seq` is the number of
/// its own fenced writes, on every engine (W5).
async fn assert_log_whole(h: &Harness, t: &ThreadId) {
    let events = h.events(t).await;
    assert_gapless(&events);
    let ranges = run_ranges(h, t).await;
    assert_no_wrapping_inside_runs(&events, &ranges);
    assert_news_inside(&events, &ranges);
    for run in h.runs(t).await {
        let reference = run.run_ref();
        let fenced = || {
            h.pods
                .iter()
                .map(|pod| pod.store.fences(&reference).len())
                .sum::<usize>()
        };
        // A finish is in the store a moment before its call is counted.
        support::wait_until(
            &format!("the writes of {} to be counted", run.run_id),
            || async { fenced() >= run.write_seq as usize },
        )
        .await;
        assert_eq!(run.write_seq as usize, fenced(), "W5 for {}", run.run_id);
    }
}

/// A runs `agent` `times` times, one after another: a request, two steps, a finish.
async fn runs_one_after_another(h: &Harness, t: &ThreadId, agent: &str, times: usize) {
    for n in 0..times {
        h.body.script(
            agent,
            vec![
                Act::BeginStep { merge: false },
                text(&format!("{n} one")),
                Act::BeginStep { merge: false },
                text(&format!("{n} two")),
                end(RunStatus::Succeeded),
            ],
        );
        let run = h.a().engine.run(ask(t, agent)).await.unwrap();
        h.a().tick_flush().await;
        run.wait().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c10_news_and_runs_race_without_breaking_the_log() {
    let Some(h) = Harness::on(Backend::Mysql, 2).await else {
        return;
    };
    let t = thread("t");
    let messages = async {
        for n in 0..200 {
            h.b()
                .engine
                .append(&t, vec![said("2", &format!("m{n}"))])
                .await
                .unwrap();
        }
    };
    tokio::join!(runs_one_after_another(&h, &t, "a", 50), messages);
    assert_eq!(h.runs(&t).await.len(), 50);
    assert_eq!(h.messages(&t).await.len(), 200 + 100);
    let events = h.events(&t).await;
    assert!(
        !news(&events).is_empty() && !wraps(&events).is_empty(),
        "the race reached both kinds of news"
    );
    assert_log_whole(&h, &t).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c11_answers_and_expiry_race_with_runs_without_breaking_the_log() {
    let Some(h) = Harness::on(Backend::Mysql, 2).await else {
        return;
    };
    let t = thread("t");
    // x ends on ten approvals of person 1: five are answered, five expire.
    let calls: Vec<ToolCallId> = (0..10).map(|n| ToolCallId::from(format!("c{n}"))).collect();
    let mut script: Vec<Act> = calls
        .iter()
        .map(|id| call(id.as_str(), "send", false))
        .collect();
    let questions = calls
        .iter()
        .enumerate()
        .map(|(n, id)| {
            let mut question = approval(id, Some(&person("1")));
            if n >= 5 {
                question.expires_in = Some(Duration::from_secs(5));
            }
            question
        })
        .collect();
    script.push(ends_on(RunStatus::Interrupted, questions));
    h.body.script("x", script);
    // The run that carries x on, once every question is closed.
    h.body.script("x", vec![end(RunStatus::Succeeded)]);
    let x = h
        .a()
        .engine
        .run(ask(&t, "x").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&x.run_ref(), RunStatus::Interrupted).await;
    h.wait_ended(&x.run_ref(), 1).await;
    let answers = async {
        for id in &calls[..5] {
            h.b()
                .engine
                .answer(&t, vec![approve(id)], &person("1"))
                .await
                .unwrap();
        }
        h.advance(Duration::from_secs(6));
        h.b().tick_sweep().await;
    };
    tokio::join!(runs_one_after_another(&h, &t, "y", 50), answers);
    // Whatever was left queued starts and ends.
    support::wait_until("every run to end", || async {
        h.a().tick_sweep().await;
        h.runs(&t)
            .await
            .iter()
            .all(|run| !matches!(run.status, RunStatus::Queued | RunStatus::Running))
    })
    .await;
    let closed = h.questions(&t).await;
    assert_eq!(closed.len(), 10);
    assert!(
        closed
            .iter()
            .all(|question| question.status != stonetread_core::QuestionStatus::Pending)
    );
    assert_log_whole(&h, &t).await;
}
