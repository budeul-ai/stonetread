//! Group R (brief 3.13): from the review of part 1. Part 1's rows, on logs written by hand.
//! (rv01..rv03 wait for the store's `conversation` read; rv24..rv27 are part 2.)
#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use stonetread_agui::{Frame, Input, InputLimit, last_event_id, read_request, sse};
use stonetread_core::{
    Answer, ErrorCode, EventDraft, EventTranslator, JsonObject, Message, NewQuestion, QuestionId,
    QuestionKind, ReadBackBase, RunEvent, RunStatus, RunsOn, Store, Subscribe, ThreadInput,
    ToolCallQuery, ToolCallStatus,
};
use support::probe::Probe;
use support::{
    Backend, Log, approval, call, calling, check, client, digest, events, fast_subscriptions,
    quiet, reasoning, subscriptions, text, to_end, types, until,
};

fn object(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

/// What a screen that watched the thread from its first event holds: the whole log.
async fn watched(log: &Log) -> Vec<Frame> {
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await
}

/// The events written after `seq`, as JSON.
async fn written_after(log: &Log, seq: u64) -> Vec<Value> {
    log.store
        .events(&log.thread, seq, None, 1_000)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.payload)
        .collect()
}

/// Run `run_id` of `agent` asks for an approval of `call_id` and ends interrupted.
async fn waits(log: &Log, run_id: &str, agent: &str, call_id: &str) {
    let mut run = log.start(run_id, agent).await;
    let message_id = format!("m-{call_id}");
    let (message, new) = calling(
        &message_id,
        "",
        call_id,
        "delete_file",
        "{}",
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call(call_id, "delete_file", &message_id, &["{}"]),
    )
    .await;
    log.finish(
        run,
        RunStatus::Interrupted,
        vec![approval(call_id, "delete_file")],
    )
    .await;
}

/// Run r1 calls the client tool c5 and ends; the call waits for the client.
async fn client_call(log: &Log) {
    log.person("u1", "pick a date", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let (message, new) = calling("m1", "", "c5", "pick_date", "{}", RunsOn::Client);
    log.step(
        &mut run,
        vec![message],
        vec![new],
        &call("c5", "pick_date", "m1", &["{}"]),
    )
    .await;
    let question = NewQuestion {
        question_id: "c5".into(),
        kind: QuestionKind::ClientTool,
        gates_call: false,
        ..approval("c5", "pick_date")
    };
    log.finish(run, RunStatus::Succeeded, vec![question]).await;
}

/// Run r1 of `planner` posts card q2; `finish` says whether r1 ends.
async fn card(log: &Log, finish: bool) -> Option<support::Running> {
    log.person("u1", "plan my week", "user:1").await;
    let mut run = log.start("r1", "planner").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    if finish {
        log.finish(run, RunStatus::Succeeded, vec![]).await;
        None
    } else {
        Some(run)
    }
}

fn naming(id: &str, question: &str) -> Message {
    let mut message = Message::user("Wed").id(id);
    message.question_id = Some(QuestionId::from(question));
    message
}

/// A catch-up's frames: up to its last, the first that carries a position.
async fn catch_up(subscription: &mut stonetread_agui::Subscription) -> Vec<Frame> {
    let mut frames = Vec::new();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), subscription.next())
            .await
            .expect("a catch-up within 5 s")
            .expect("not ended")
            .unwrap();
        let last = frame.seq.is_some();
        frames.push(frame);
        if last {
            return frames;
        }
    }
}

/// The status of the card `card-q2` a client holds after these events.
fn card_status(events: &[ag_ui::Event]) -> Value {
    let held = client(&[], events);
    let card = held.message(&"card-q2".into()).expect("the card");
    serde_json::to_value(card).unwrap()["content"]["status"].clone()
}

/// A hook that answers card q2 with a person's message.
fn answering(log: &Log) -> support::probe::Hook {
    let writer = log.clone();
    Box::new(move || {
        async move {
            writer.person_message(naming("u2", "q2"), "user:1").await;
        }
        .boxed()
    })
}

async fn rv01_a_card_answered_around_a_join_ends_answered(backend: Backend) {
    for (running, before) in [(false, true), (false, false), (true, true), (true, false)] {
        let log = backend.log().await;
        let _run = card(&log, !running).await;
        let probe = Probe::new(Arc::clone(&log.store));
        let probed: Arc<dyn Store> = probe.clone();
        if before {
            probe.before_conversation(answering(&log));
        } else {
            probe.after_conversation(answering(&log));
        }
        let (tailer, subscriptions) = subscriptions(&probed);
        let mut joiner = subscriptions
            .subscribe(&log.thread, Subscribe::join())
            .await
            .unwrap();
        let mut frames = catch_up(&mut joiner).await;
        if !before {
            tailer.wake(&log.thread);
            tailer.tick().await;
            frames.extend(until(&mut joiner, log.head().await).await);
        }
        let case = format!("running {running}, answered before the read {before}");
        assert_eq!(card_status(&events(&frames)), json!("answered"), "{case}");
        check(&[], &events(&frames), running);
        assert_eq!(tailer.check_failures(), 0, "{case}");
    }
}

/// r0 made `plan-0 {steps: 5, items: []}`; r1 sent a delta (a replace and a non-idempotent
/// `add /items/-`) and is still running.
async fn activity_patched(log: &Log) -> support::Running {
    log.person("u0", "plan", "user:1").await;
    let mut r0 = log.start("r0", "assistant").await;
    let plan0 = object(json!({ "steps": 5, "items": [] }));
    log.emit(
        &mut r0,
        &[RunEvent::Activity {
            message: "plan-0".into(),
            kind: "plan".into(),
            content: plan0.clone(),
        }],
    )
    .await;
    log.step(
        &mut r0,
        vec![Message::activity("plan", plan0.clone()).id("plan-0")],
        vec![],
        &[],
    )
    .await;
    log.finish_with(r0, RunStatus::Succeeded, vec![], |mut finish| {
        finish.activities = vec![("plan-0".into(), plan0.clone())];
        finish
    })
    .await;
    let mut r1 = log.start("r1", "assistant").await;
    log.emit(
        &mut r1,
        &[RunEvent::ActivityPatch {
            message: "plan-0".into(),
            kind: "plan".into(),
            patch: vec![
                json!({ "op": "replace", "path": "/steps", "value": 6 }),
                json!({ "op": "add", "path": "/items/-", "value": "x" }),
            ],
        }],
    )
    .await;
    r1
}

/// A hook that finishes r1, storing `plan-0` as its delta left it, and, with `then_r2`, starts r2.
fn finishing(log: &Log, r1: support::Running, then_r2: bool) -> support::probe::Hook {
    let writer = log.clone();
    Box::new(move || {
        async move {
            writer
                .finish_with(r1, RunStatus::Succeeded, vec![], |mut finish| {
                    finish.activities = vec![(
                        "plan-0".into(),
                        object(json!({ "steps": 6, "items": ["x"] })),
                    )];
                    finish
                })
                .await;
            if then_r2 {
                let mut r2 = writer.start("r2", "assistant").await;
                writer
                    .emit(
                        &mut r2,
                        &[RunEvent::TextStarted {
                            message: "m2".into(),
                        }],
                    )
                    .await;
            }
        }
        .boxed()
    })
}

async fn rv02_an_activity_replaced_by_a_finish_around_a_join_ends_as_stored(backend: Backend) {
    for (before, then_r2) in [(true, false), (false, false), (true, true)] {
        let log = backend.log().await;
        let r1 = activity_patched(&log).await;
        let probe = Probe::new(Arc::clone(&log.store));
        let probed: Arc<dyn Store> = probe.clone();
        if before {
            probe.before_conversation(finishing(&log, r1, then_r2));
        } else {
            probe.after_conversation(finishing(&log, r1, then_r2));
        }
        let (tailer, subscriptions) = subscriptions(&probed);
        let mut joiner = subscriptions
            .subscribe(&log.thread, Subscribe::join())
            .await
            .unwrap();
        let mut frames = catch_up(&mut joiner).await;
        if !before {
            tailer.wake(&log.thread);
            tailer.tick().await;
            frames.extend(until(&mut joiner, log.head().await).await);
        }
        let case = format!("finished before the read {before}, r2 started {then_r2}");
        let held = digest(client(&[], &events(&frames)).messages());
        let stored = digest(&log.conversation().await);
        assert_eq!(
            held["plan-0"], r#"activity:{"items":["x"],"steps":6}"#,
            "{case}"
        );
        assert_eq!(
            held.get("plan-0"),
            stored.get("plan-0"),
            "{case}: no delta applied twice"
        );
        assert_eq!(tailer.check_failures(), 0, "{case}");
    }
}

async fn rv03_a_snapshot_reads_state_and_messages_at_one_moment(backend: Backend) {
    for before in [true, false] {
        let log = backend.log().await;
        log.person("u1", "go", "user:1").await;
        let run = log.start("r1", "assistant").await;
        let probe = Probe::new(Arc::clone(&log.store));
        let writer = log.clone();
        let finishing: support::probe::Hook = Box::new(move || {
            async move {
                writer
                    .finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
                        finish.messages =
                            vec![Message::assistant("done").id("m1").author("assistant")];
                        finish.state = Some(json!({ "done": true }));
                        finish
                    })
                    .await;
            }
            .boxed()
        });
        if before {
            probe.before_conversation(finishing);
        } else {
            probe.after_conversation(finishing);
        }
        let snapshot = stonetread_agui::snapshot(probe.as_ref(), &log.thread)
            .await
            .unwrap();
        let has_message = snapshot.messages.iter().any(|message| message.id == "m1");
        let has_state = snapshot.state == Some(json!({ "done": true }));
        assert_eq!(has_message, before, "finished before the read: {before}");
        assert_eq!(has_state, has_message, "both or neither");
    }
}

#[tokio::test]
async fn rv04_a_slow_read_of_one_thread_stalls_no_other() {
    // No duration in the asserts: thread a's read is held, and every other thread must be
    // delivered while it is (brief section 3, "No timing-dependent asserts").
    let log = Log::new();
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut threads = Vec::new();
    for n in 0..50 {
        let thread = log.thread(&format!("t-{n}"));
        let run = thread.start(&format!("r{n}"), "assistant").await;
        let mut subscription = subscriptions
            .subscribe(&thread.thread, Subscribe::join())
            .await
            .unwrap();
        until(&mut subscription, thread.head().await).await;
        threads.push((thread, run, subscription));
    }
    for (thread, run, _) in &mut threads {
        thread
            .emit(
                run,
                &[RunEvent::TextStarted {
                    message: "m".into(),
                }],
            )
            .await;
    }
    let a = threads[0].0.thread.clone();
    probe.hold_events(a);
    let cycle = {
        let tailer = tailer.clone();
        tokio::spawn(async move { tailer.tick().await })
    };
    for (thread, _, subscription) in &mut threads[1..] {
        until(subscription, thread.head().await).await;
    }
    assert!(!cycle.is_finished(), "thread a's read is still held");
    let (thread_a, _, subscription_a) = &mut threads[0];
    assert_eq!(quiet(subscription_a).await.0, [], "nothing of a's yet");
    probe.release_events();
    cycle.await.unwrap();
    until(subscription_a, thread_a.head().await).await;
    assert_eq!(tailer.check_failures(), 0);

    // The background loop: cycles go on while a's read is held, and b is delivered meanwhile.
    let log = Log::new();
    let a = log.thread("t-a");
    let b = log.thread("t-b");
    let mut run_a = a.start("ra", "assistant").await;
    let mut run_b = b.start("rb", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = fast_subscriptions(&probed);
    let mut sub_a = subscriptions
        .subscribe(&a.thread, Subscribe::join())
        .await
        .unwrap();
    let mut sub_b = subscriptions
        .subscribe(&b.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut sub_a, a.head().await).await;
    until(&mut sub_b, b.head().await).await;
    probe.hold_events(a.thread.clone());
    a.emit(
        &mut run_a,
        &[RunEvent::TextStarted {
            message: "ma".into(),
        }],
    )
    .await;
    tailer.wake(&a.thread);
    b.emit(
        &mut run_b,
        &[RunEvent::TextStarted {
            message: "mb".into(),
        }],
    )
    .await;
    tailer.wake(&b.thread);
    until(&mut sub_b, b.head().await).await;
    assert_eq!(quiet(&mut sub_a).await.0, [], "a's read is still held");
    probe.release_events();
    until(&mut sub_a, a.head().await).await;
    tailer.close().await;
}

#[tokio::test(start_paused = true)]
async fn rv05_a_gap_above_the_pruned_point_is_waited_out_then_store_failed() {
    let log = Log::new();
    let mut run = log.start("r1", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let p = log.head().await;
    until(&mut subscription, p).await;

    // It reappears within GAP_WAIT: delivered in order, nothing skipped.
    log.emit(&mut run, &text("m1", &["ab", "cd"])).await;
    probe.hide_event(Some((log.thread.clone(), p + 1)));
    tailer.tick().await;
    let (frames, ended) = quiet(&mut subscription).await;
    assert_eq!(frames, [], "nothing past the hole");
    assert!(
        !ended,
        "a hole that is not pruning does not end the subscription"
    );
    probe.hide_event(None);
    tailer.tick().await;
    let frames = until(&mut subscription, log.head().await).await;
    let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq.unwrap()).collect();
    assert_eq!(seqs, (p + 1..=log.head().await).collect::<Vec<_>>());

    // It does not: STORE_FAILED after GAP_WAIT, one error log, the tailer not past the hole.
    let q = log.head().await;
    log.emit(&mut run, &text("m2", &["ef"])).await;
    probe.hide_event(Some((log.thread.clone(), q + 1)));
    let captured = support::capture_errors();
    tailer.tick().await;
    tokio::time::advance(Duration::from_secs(3)).await;
    tailer.tick().await;
    let error = subscription.next().await.unwrap().unwrap_err();
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    assert!(subscription.next().await.is_none());
    assert_eq!(captured.errors().len(), 1, "{:?}", captured.errors());
    let mut later = subscriptions
        .subscribe(&log.thread, Subscribe::after(q))
        .await
        .unwrap();
    // The catch-up reopens the run at q; then the tailer, waiting at q, fails it.
    let mut error = None;
    while let Some(item) = later.next().await {
        match item {
            Ok(frame) => assert!(
                frame.seq.is_none_or(|seq| seq <= q),
                "nothing past q: {frame:?}"
            ),
            Err(failure) => error = Some(failure),
        }
    }
    assert_eq!(error.unwrap().code(), ErrorCode::StoreFailed);
    assert_eq!(tailer.check_failures(), 0);
}

async fn rv06_a_tool_message_with_another_messages_id_is_refused(backend: Backend) {
    let log = backend.log().await;
    client_call(&log).await;
    // Another screen sends a tool message for c5 under the id of user:1's message u1.
    let request = stonetread_agui::decode(
        json!({
            "threadId": "t-1", "runId": "x",
            "messages": [{ "id": "u1", "role": "tool", "toolCallId": "c5", "content": "{\"date\":\"Sun\"}" }],
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let read = read_request(log.store.as_ref(), &log.thread, &request)
        .await
        .unwrap();
    let before = log.head().await;
    let mut input = ThreadInput::new("t-1");
    input.by = Some("user:2".into());
    input.tool_results = read.tool_results;
    input.client_tools = Some(read.client_tools);
    let plan = |_: &stonetread_core::ThreadMoment| Vec::new();
    let error = log.store.record_input(input, &plan).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument, "store ruling M-6");
    assert_eq!(log.head().await, before, "nothing stored");
    let query = ToolCallQuery {
        ids: Some(vec!["c5".into()]),
        ..ToolCallQuery::new(&log.thread)
    };
    let c5 = log.store.tool_calls(&query).await.unwrap().remove(0);
    assert_eq!(c5.status, ToolCallStatus::AwaitingClient);
}

async fn rv07_a_watch_reads_no_conversation(backend: Backend) {
    let log = backend.log().await;
    let mut threads = Vec::new();
    for n in 0..20 {
        let thread = log.thread(&format!("w-{n}"));
        thread.person("u1", "hi", "user:1").await;
        threads.push(thread);
    }
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut watch = subscriptions
        .watch(threads.iter().map(|thread| thread.thread.clone()).collect())
        .await
        .unwrap();
    for thread in &threads {
        thread.person("u2", "again", "user:1").await;
    }
    tailer.tick().await;
    assert!(watch.next().await.is_some());
    assert_eq!(probe.calls("messages"), 0, "a watch needs no conversation");
    assert_eq!(probe.calls("conversation"), 0);
    assert_eq!(probe.calls("questions"), 0);
}

async fn rv08_join_with_an_open_message_already_stored_shows_it_once(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m7".into(),
            },
            RunEvent::TextDelta {
                message: "m7".into(),
                delta: "abc".into(),
            },
        ],
    )
    .await;
    // A stop stores the cut message as it went out before it writes its END.
    let mut cut = Message::assistant("abc").id("m7");
    cut.incomplete = true;
    log.step(&mut run, vec![cut], vec![], &[]).await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let mut frames = until(&mut joiner, log.head().await).await;
    log.emit(
        &mut run,
        &[RunEvent::TextFinished {
            message: "m7".into(),
            incomplete: true,
        }],
    )
    .await;
    tailer.tick().await;
    frames.extend(until(&mut joiner, log.head().await).await);
    assert_eq!(
        digest(client(&[], &events(&frames)).messages())["m7"],
        "assistant:abc|"
    );
    assert_eq!(tailer.check_failures(), 0);
}

async fn rv09_the_check_is_seeded_when_it_starts(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "delete /tmp/x", "user:1").await;
    let mut x = log.start("r1", "assistant").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    // A screen opens the thread while r1 runs.
    let mut watcher = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut watcher, log.head().await).await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "delete_file", "m1", &["{}"]),
    )
    .await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    tailer.tick().await;
    // The approval comes (a wrapping run); r2 carries the step on with the result of r1's call.
    let outcome = log.answer(vec![Answer::approve("c1")], "user:1").await;
    let mut run = log
        .start_queued(outcome.continued[0].run_id.as_str(), "assistant")
        .await;
    log.result(&mut run, "c1", "res-1", "deleted").await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    tailer.wake(&log.thread);
    tailer.tick().await;
    until(&mut watcher, log.head().await).await;
    assert_eq!(
        tailer.check_failures(),
        0,
        "the production check refused a right log"
    );
}

/// Review J2's log: an earlier run left the state {n: 0} and the activity plan-0; r1 wrote step
/// 1; a person spoke mid-run; step 2's reasoning and answer ended on the wire, its call is half
/// way through, the step is not written.
async fn closed_but_not_stored(log: &Log) -> support::Running {
    log.person("u0", "plan", "user:1").await;
    let mut r0 = log.start("r0", "assistant").await;
    let plan0 = object(json!({ "steps": 5 }));
    log.emit(
        &mut r0,
        &[
            RunEvent::Activity {
                message: "plan-0".into(),
                kind: "plan".into(),
                content: plan0.clone(),
            },
            RunEvent::State {
                state: json!({ "n": 0 }),
                previous: None,
            },
        ],
    )
    .await;
    log.step(
        &mut r0,
        vec![Message::activity("plan", plan0.clone()).id("plan-0")],
        vec![],
        &[],
    )
    .await;
    log.finish_with(r0, RunStatus::Succeeded, vec![], |mut finish| {
        finish.state = Some(json!({ "n": 0 }));
        finish.activities = vec![("plan-0".into(), plan0.clone())];
        finish
    })
    .await;
    log.person("u1", "find x", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let mut step1 = reasoning("th1", &["think"]);
    step1.extend(text("m6", &["Searching."]));
    step1.extend(call("c6", "search", "m6", &[r#"{"q":"x"}"#]));
    log.emit(&mut run, &step1).await;
    let (m6, c6) = calling(
        "m6",
        "Searching.",
        "c6",
        "search",
        r#"{"q":"x"}"#,
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![Message::reasoning("think").id("th1"), m6],
        vec![c6],
        &[],
    )
    .await;
    log.result(&mut run, "c6", "res-6", "3 results").await;
    log.emit(
        &mut run,
        &[RunEvent::State {
            state: json!({ "n": 1 }),
            previous: Some(json!({ "n": 0 })),
        }],
    )
    .await;
    log.person("u9", "and tomorrow?", "user:2").await;
    let mut step2 = vec![
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: object(json!({ "steps": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 2 })],
        },
        RunEvent::State {
            state: json!({ "n": 2 }),
            previous: Some(json!({ "n": 1 })),
        },
        RunEvent::ActivityPatch {
            message: "plan-0".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/steps", "value": 6 })],
        },
    ];
    step2.extend(reasoning("th2", &["now search again"]));
    step2.extend(text("m7", &["Let me look again."]));
    step2.extend([
        RunEvent::ToolCallStarted {
            call: "c7".into(),
            name: "search".into(),
            parent: Some("m7".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c7".into(),
            delta: r#"{"q":"#.into(),
        },
    ]);
    log.emit(&mut run, &step2).await;
    run
}

async fn rv10_a_watcher_ends_with_what_the_store_holds(backend: Backend) {
    let log = backend.log().await;
    let mut run = closed_but_not_stored(&log).await;
    log.emit(
        &mut run,
        &[
            RunEvent::ToolCallArgs {
                call: "c7".into(),
                delta: r#""y"}"#.into(),
            },
            RunEvent::ToolCallFinished { call: "c7".into() },
        ],
    )
    .await;
    let (m7, c7) = calling(
        "m7",
        "Let me look again.",
        "c7",
        "search",
        r#"{"q":"y"}"#,
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![
            Message::activity("plan", object(json!({ "steps": 2 }))).id("plan-1"),
            Message::reasoning("now search again").id("th2"),
            m7,
        ],
        vec![c7],
        &[],
    )
    .await;
    log.result(&mut run, "c7", "res-7", "1 result").await;
    log.finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
        finish.state = Some(json!({ "n": 2 }));
        finish.activities = vec![("plan-0".into(), object(json!({ "steps": 6 })))];
        finish
    })
    .await;
    let seen = client(&[], &events(&watched(&log).await));
    let stored = log.conversation().await;
    assert_eq!(digest(seen.messages()), digest(&stored));
    // `metadata.stonetread` and `name` too; a message streamed live has no `messageSeq` yet.
    let marks = |message: &ag_ui::Message| {
        let mut json = serde_json::to_value(message).unwrap();
        let mut marks = json["metadata"]["stonetread"].take();
        if let Some(marks) = marks.as_object_mut() {
            marks.remove("messageSeq");
        }
        (marks, json["name"].take())
    };
    for message in &stored {
        let held = seen.message(message.id()).unwrap();
        assert_eq!(marks(held), marks(message), "{}", message.id().as_str());
    }
}

async fn rv11_watchers_and_joiners_across_a_takeover_by_hand(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut watcher = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    log.emit(&mut run, &reasoning("th1", &["hmm"])).await;
    log.step(
        &mut run,
        vec![Message::reasoning("hmm").id("th1")],
        vec![],
        &[],
    )
    .await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m7".into(),
            },
            RunEvent::TextDelta {
                message: "m7".into(),
                delta: "hello ".into(),
            },
        ],
    )
    .await;
    let n = log.head().await;
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m7".into(),
            delta: "wor".into(),
        }],
    )
    .await;
    let mut early_joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let mut early = until(&mut early_joiner, log.head().await).await;
    // The pod dies; another takes the run over, reads back what went out, closes m7, goes on.
    log.clock.advance(Duration::from_secs(3700));
    let record = log
        .store
        .take_over(&run.run, "pod-b", Duration::from_secs(3600))
        .await
        .unwrap()
        .unwrap();
    let mut taker = support::Running {
        run: run.run.clone(),
        fence: record.fence(),
        author: run.author.clone(),
    };
    let stored = log
        .store
        .events(&log.thread, record.first_event_seq.unwrap() - 1, None, 1000)
        .await
        .unwrap();
    let back = stonetread_agui::Translator::new().read_back(&stored, &ReadBackBase::default());
    assert!(back.contains(&RunEvent::TextStarted {
        message: "m7".into()
    }));
    assert!(
        !back.iter().any(
            |event| matches!(event, RunEvent::TextFinished { message, .. } if message == "m7")
        ),
        "m7 is open"
    );
    let mut cut = Message::assistant("hello wor").id("m7");
    cut.incomplete = true;
    log.step(
        &mut taker,
        vec![cut],
        vec![],
        &[RunEvent::TextFinished {
            message: "m7".into(),
            incomplete: true,
        }],
    )
    .await;
    log.emit(&mut taker, &text("m8", &["Hello ", "world."]))
        .await;
    log.step(
        &mut taker,
        vec![Message::assistant("Hello world.").id("m8")],
        vec![],
        &[],
    )
    .await;
    log.finish(taker, RunStatus::Succeeded, vec![]).await;
    tailer.wake(&log.thread);
    tailer.tick().await;
    let head = log.head().await;
    let seen_frames = until(&mut watcher, head).await;
    early.extend(until(&mut early_joiner, head).await);
    let mut resumed = subscriptions
        .subscribe(&log.thread, Subscribe::after(n))
        .await
        .unwrap();
    let after_frames = until(&mut resumed, head).await;
    let mut late = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let late_frames = until(&mut late, head).await;

    check(&[], &events(&seen_frames), false);
    check(&[], &events(&early), false);
    check(&[], &events(&late_frames), false);
    let store = digest(&log.conversation().await);
    let seen = client(&[], &events(&seen_frames));
    assert_eq!(
        serde_json::to_value(seen.message(&"m7".into()).unwrap()).unwrap()["metadata"]["stonetread"],
        json!({ "author": "assistant", "incomplete": true })
    );
    assert_eq!(digest(seen.messages()), store, "watcher");
    assert_eq!(
        digest(client(&[], &events(&early)).messages()),
        store,
        "early joiner"
    );
    assert_eq!(
        digest(client(&[], &events(&late_frames)).messages()),
        store,
        "late joiner"
    );
    let mut resumed_all: Vec<ag_ui::Event> = seen_frames
        .iter()
        .filter(|frame| frame.seq.is_some_and(|seq| seq <= n))
        .map(|frame| frame.event.clone())
        .collect();
    resumed_all.extend(events(&after_frames));
    assert_eq!(
        digest(client(&[], &resumed_all).messages()),
        store,
        "after(n)"
    );
    assert_eq!(tailer.check_failures(), 0);
}

async fn rv12_after_n_at_a_boundary_reads_no_conversation(backend: Backend) {
    let log = backend.log().await;
    for m in 0..200 {
        log.person(&format!("u{m}"), "hi", "user:1").await;
    }
    let boundary = log.head().await;
    // A run that answers an earlier run's call (it needs the seed), and one that does not.
    let mut x = log.start("r1", "assistant").await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "delete_file", "m1", &["{}"]),
    )
    .await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    let outcome = log.answer(vec![Answer::approve("c1")], "user:1").await;
    let mut continuing = log
        .start_queued(outcome.continued[0].run_id.as_str(), "assistant")
        .await;
    log.result(&mut continuing, "c1", "res-1", "deleted").await;
    log.emit(
        &mut continuing,
        &[RunEvent::TextStarted {
            message: "m2".into(),
        }],
    )
    .await;
    let needs_seed = log.head().await;
    log.emit(
        &mut continuing,
        &[RunEvent::TextFinished {
            message: "m2".into(),
            incomplete: false,
        }],
    )
    .await;
    log.finish(continuing, RunStatus::Succeeded, vec![]).await;
    let mut plain = log.start("r3", "assistant").await;
    log.emit(
        &mut plain,
        &[RunEvent::TextStarted {
            message: "m3".into(),
        }],
    )
    .await;
    let no_seed = log.head().await;

    for (n, messages) in [(boundary, 0), (needs_seed, 1), (no_seed, 0)] {
        let probe = Probe::new(Arc::clone(&log.store));
        let probed: Arc<dyn Store> = probe.clone();
        let (_tailer, subscriptions) = subscriptions(&probed);
        let _subscription = subscriptions
            .subscribe(&log.thread, Subscribe::after(n))
            .await
            .unwrap();
        assert_eq!(probe.calls("messages"), messages, "after({n})");
        assert_eq!(probe.calls("conversation"), 0, "after({n})");
        assert_eq!(probe.calls("questions"), 0, "after({n})");
    }
}

fn runs() -> axum::Router {
    axum::Router::new().route(
        "/runs",
        axum::routing::post(|Input(input): Input| async move {
            format!("{} messages", input.messages.len())
        }),
    )
}

async fn post(app: axum::Router, body: String) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::time::timeout(
        Duration::from_secs(20),
        reqwest::Client::new()
            .post(format!("http://{address}/runs"))
            .body(body)
            .send(),
    )
    .await
    .unwrap()
    .unwrap()
}

/// A request with `messages` user messages of 4 KB each.
fn long_request(messages: usize) -> String {
    let messages: Vec<Value> = (0..messages)
        .map(|n| json!({ "id": format!("u{n}"), "role": "user", "content": "x".repeat(4000) }))
        .collect();
    json!({ "threadId": "t-1", "runId": "r", "messages": messages }).to_string()
}

#[tokio::test]
async fn rv13_input_takes_a_long_threads_request() {
    // 600 messages of 4 KB (2.4 MB): over axum's 2 MB default, under Input's 16 MiB.
    let response = post(runs(), long_request(600)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text().await.unwrap(), "600 messages");
    // Above 16 MiB: 413 (asked of the extractor itself: over HTTP the server answers before the
    // client has finished sending, and the client sees the connection close).
    let huge = long_request(4300);
    assert!(huge.len() > 16 * 1024 * 1024);
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/runs")
        .body(axum::body::Body::from(huge.clone()))
        .unwrap();
    let refused = <Input as axum::extract::FromRequest<()>>::from_request(request, &())
        .await
        .unwrap_err();
    assert_eq!(refused.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // The same with a 64 MiB limit on the route: accepted.
    let wide = runs().layer(axum::Extension(InputLimit::mib(64)));
    assert_eq!(post(wide, huge).await.status(), StatusCode::OK);
}

async fn rv14_a_message_that_answered_nothing_has_no_question_id(backend: Backend) {
    // With no run: the wrapping run's input.
    let log = backend.log().await;
    card(&log, true).await;
    log.expire("q2").await;
    let before = log.head().await;
    log.person_message(naming("u3", "q2"), "user:1").await;
    let written = written_after(&log, before).await;
    let marks = &written[0]["input"]["messages"][0]["metadata"]["stonetread"];
    assert!(marks.get("questionId").is_none(), "{marks}");
    // With a run: the CUSTOM.
    let mut run = log.start("r2", "planner").await;
    let before = log.head().await;
    log.person_message(naming("u4", "q2"), "user:1").await;
    let written = written_after(&log, before).await;
    assert_eq!(written[0]["name"], "stonetread.message");
    assert!(
        written[0]["value"]["metadata"]["stonetread"]
            .get("questionId")
            .is_none(),
        "{}",
        written[0]
    );
    log.emit(&mut run, &text("m2", &["ok"])).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    // Then a join, and the snapshot.
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    let ag_ui::Event::MessagesSnapshot(snapshot) = &frames[1].event else {
        panic!()
    };
    for message in &snapshot.messages {
        let json = serde_json::to_value(message).unwrap();
        assert!(
            json["metadata"]["stonetread"].get("questionId").is_none(),
            "{json}"
        );
    }
    // A message that did answer keeps it everywhere.
    let other = log.thread("t-2");
    card(&other, true).await;
    let before = other.head().await;
    other.person_message(naming("u2", "q2"), "user:1").await;
    let written = written_after(&other, before).await;
    assert_eq!(
        written[0]["input"]["messages"][0]["metadata"]["stonetread"]["questionId"],
        "q2"
    );
    let snapshot = serde_json::to_value(
        stonetread_agui::snapshot(other.store.as_ref(), &other.thread)
            .await
            .unwrap(),
    )
    .unwrap();
    let u2 = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "u2")
        .unwrap();
    assert_eq!(u2["metadata"]["stonetread"]["questionId"], "q2");
}

async fn rv15_an_empty_watch_stays_open_and_a_repeated_id_is_watched_once(backend: Backend) {
    let log = backend.log().await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut empty = subscriptions.watch(Vec::new()).await.unwrap();
    let next = tokio::time::timeout(Duration::from_millis(200), empty.next()).await;
    assert!(next.is_err(), "a watch of no threads stays open: {next:?}");
    log.person("u1", "hi", "user:1").await;
    let mut twice = subscriptions
        .watch(vec![log.thread.clone(), log.thread.clone()])
        .await
        .unwrap();
    for n in 0..3 {
        log.person(&format!("u{}", n + 2), "again", "user:1").await;
        tailer.wake(&log.thread);
        tailer.tick().await;
        let update = tokio::time::timeout(Duration::from_secs(5), twice.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(update.last_event_seq, log.head().await);
        let again = tokio::time::timeout(Duration::from_millis(50), twice.next()).await;
        assert!(again.is_err(), "one update per rise: {again:?}");
    }
    subscriptions.close();
    for watch in [&mut empty, &mut twice] {
        let error = watch.next().await.unwrap().unwrap_err();
        assert_eq!(error.code(), ErrorCode::ShutDown);
        assert!(watch.next().await.is_none());
    }
}

async fn rv16_read_request_reads_waiting_client_calls_once(backend: Backend) {
    let log = backend.log().await;
    // 150 earlier server calls and 150 earlier client calls, all answered.
    let mut run = log.start("r0", "assistant").await;
    let mut message = Message::assistant("").id("m0");
    let mut calls = Vec::new();
    for n in 0..300 {
        let runs_on = if n % 2 == 0 {
            RunsOn::Server
        } else {
            RunsOn::Client
        };
        let (one, new) = calling("m0", "", &format!("old-{n}"), "f", "{}", runs_on);
        message.tool_calls.extend(one.tool_calls);
        calls.push(new);
    }
    log.step(&mut run, vec![message], calls, &[]).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    client_call(&log).await;
    let mut tool_messages: Vec<Value> = (0..300)
        .map(|n| json!({ "id": format!("tm-old-{n}"), "role": "tool", "toolCallId": format!("old-{n}"), "content": "done" }))
        .collect();
    tool_messages.push(json!({ "id": "tm-1", "role": "tool", "toolCallId": "c5", "content": "{\"date\":\"Mon\"}" }));
    let request = stonetread_agui::decode(
        json!({ "threadId": "t-1", "runId": "x", "messages": tool_messages })
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    let probe = Probe::new(Arc::clone(&log.store));
    let read = read_request(probe.as_ref(), &log.thread, &request)
        .await
        .unwrap();
    assert_eq!(probe.calls("tool_calls"), 1);
    assert_eq!(read.tool_results.len(), 1);
    assert_eq!(read.tool_results[0].tool_call_id, "c5");
}

async fn rv17_resume_with_two_agents_approvals_answers_only_one(backend: Backend) {
    let log = backend.log().await;
    waits(&log, "r1", "x", "c1").await;
    waits(&log, "r2", "y", "c2").await;
    let request = stonetread_agui::decode(
        json!({
            "threadId": "t-1", "runId": "x", "messages": [],
            "resume": [
                { "interruptId": "c1", "status": "resolved", "payload": { "approved": true } },
                { "interruptId": "c2", "status": "cancelled" },
            ],
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let read = read_request(log.store.as_ref(), &log.thread, &request)
        .await
        .unwrap();
    assert_eq!(read.answers, [Answer::approve("c1")]);
    // Stored, y's approval stays open: the wrapping run's RUN_FINISHED carries it.
    let before = log.head().await;
    log.answer(read.answers, "user:1").await;
    let written = written_after(&log, before).await;
    let finished = written.last().unwrap();
    assert_eq!(finished["type"], "RUN_FINISHED");
    assert_eq!(finished["outcome"]["interrupts"][0]["id"], "c2");
}

async fn rv18_an_until_idle_stream_never_ends_empty(backend: Backend) {
    for open in [true, false] {
        let log = backend.log().await;
        log.person("u1", "go", "user:1").await;
        if open {
            waits(&log, "r1", "x", "c1").await;
        }
        let head = log.head().await;
        let (_tailer, subscriptions) = fast_subscriptions(&log.store);
        // A request whose resume entries were all skipped stores nothing; its stream starts at H.
        let mut subscription = subscriptions
            .subscribe(&log.thread, Subscribe::after(head).until_idle())
            .await
            .unwrap();
        let frames = to_end(&mut subscription).await;
        assert_eq!(
            types(&frames),
            ["RUN_STARTED", "RUN_FINISHED"],
            "open: {open}"
        );
        assert_eq!(
            support::json(&frames[0].event)["runId"],
            format!("catch-up t-1 {head}")
        );
        let outcome = &support::json(&frames[1].event)["outcome"];
        if open {
            assert_eq!(outcome["interrupts"][0]["id"], "c1");
        } else {
            assert_eq!(outcome, &json!({ "type": "success" }));
        }
        assert_eq!(
            frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            [None, Some(head)]
        );
        assert_eq!(log.head().await, head, "nothing stored");
        check(&[], &events(&frames), false);
    }
}

async fn rv19_a_deleted_thread_ends_its_subscriptions(backend: Backend) {
    let log = backend.log().await;
    let other = log.thread("t-2");
    log.person("u1", "hi", "user:1").await;
    other.person("u1", "hi", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await;
    let mut watch = subscriptions
        .watch(vec![log.thread.clone(), other.thread.clone()])
        .await
        .unwrap();
    log.delete().await;
    tailer.wake(&log.thread);
    tailer.tick().await;
    let (_, ended) = quiet(&mut subscription).await;
    assert!(ended, "the subscription of a deleted thread ends");
    let error = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    // The watch drops the deleted thread and goes on for the other.
    while tokio::time::timeout(Duration::from_millis(50), watch.next())
        .await
        .is_ok()
    {}
    other.person("u2", "still here", "user:1").await;
    tailer.wake(&other.thread);
    tailer.tick().await;
    let update = tokio::time::timeout(Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(update.thread_id, other.thread);
}

#[tokio::test]
async fn rv20_close_joins_the_tailers_task() {
    let log = Log::new();
    let mut run = log.start("r1", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = fast_subscriptions(&probed);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await;
    probe.slow_thread(Some((log.thread.clone(), Duration::from_secs(30))));
    log.emit(
        &mut run,
        &[RunEvent::TextStarted {
            message: "m1".into(),
        }],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let closing = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), tailer.close())
        .await
        .expect("close returns");
    assert!(
        closing.elapsed() < Duration::from_secs(1),
        "the read in flight was dropped"
    );
    let calls = |probe: &Probe| {
        probe.calls("events") + probe.calls("thread_heads") + probe.calls("thread_activity")
    };
    let after_close = calls(&probe);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        calls(&probe),
        after_close,
        "no store call after close returns"
    );
    assert!(
        subscription.next().await.is_none(),
        "the subscription sees the tailer closed"
    );
}

#[tokio::test]
async fn rv21_until_idle_subscribers_share_one_idle_probe() {
    let log = Log::new();
    log.person("u1", "hi", "user:1").await;
    let run = log.start("r1", "assistant").await;
    // An observer held for an hour keeps the thread from being idle.
    log.finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
        finish.observers = vec!["obs".into()];
        finish.observer_hold = Duration::from_secs(3600);
        finish
    })
    .await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut waiting = Vec::new();
    for _ in 0..3 {
        let mut subscription = subscriptions
            .subscribe(&log.thread, Subscribe::join().until_idle())
            .await
            .unwrap();
        until(&mut subscription, log.head().await).await;
        // Polled once more, so that it waits for the idle probe.
        assert!(
            tokio::time::timeout(Duration::from_millis(20), subscription.next())
                .await
                .is_err()
        );
        waiting.push(subscription);
    }
    probe.reset();
    for _ in 0..10 {
        tailer.tick().await;
        for subscription in &mut waiting {
            assert!(
                tokio::time::timeout(Duration::from_millis(5), subscription.next())
                    .await
                    .is_err()
            );
        }
    }
    assert_eq!(
        probe.calls("thread_activity"),
        10,
        "one idle read a cycle for three subscribers"
    );
}

async fn rv22_a_catch_up_checks_that_it_has_every_event(backend: Backend) {
    // Short once: built after the re-read.
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(&mut run, &text("m1", &["a", "b"])).await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    probe.hide_event_for(log.thread.clone(), log.head().await - 1, 1);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(types(&frames)[0], "RUN_STARTED");
    assert_eq!(tailer.check_failures(), 0);

    // Short twice: the start fails.
    probe.hide_event_for(log.thread.clone(), log.head().await - 1, 2);
    let error = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::StoreFailed);

    // An event that does not decode: a refusal, counted, the catch-up still sent.
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[RunEvent::TextStarted {
            message: "m1".into(),
        }],
    )
    .await;
    log.emit_drafts(
        &mut run,
        vec![EventDraft {
            event_type: "NOPE".into(),
            payload: json!({ "type": "NOPE" }),
        }],
    )
    .await;
    let bad = log.head().await;
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m1".into(),
            delta: "abc".into(),
        }],
    )
    .await;
    let captured = support::capture_errors();
    let (tailer, subscriptions) = support::subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(
        types(&frames)[0],
        "RUN_STARTED",
        "the catch-up is still sent"
    );
    assert_eq!(tailer.check_failures(), 1);
    let named = format!("event {bad} does not decode");
    assert!(
        captured.errors().iter().any(|line| line.contains(&named)),
        "{:?}",
        captured.errors()
    );
}

/// Reads an SSE body until a block carries `id: seq`; returns the `(id, data)` pairs.
async fn read_until(
    body: &mut (impl futures::Stream<Item = reqwest::Result<axum::body::Bytes>> + Unpin),
    seq: u64,
) -> Vec<(Option<u64>, String)> {
    let mut text = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let lines = sse_lines(&text);
            if text.ends_with("\n\n") && lines.iter().any(|(id, _)| *id == Some(seq)) {
                return lines;
            }
            let chunk = body.next().await.unwrap().unwrap();
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no id {seq} within 5 s; got {text}"))
}

/// The `(id, data)` pairs of an SSE body.
fn sse_lines(body: &str) -> Vec<(Option<u64>, String)> {
    body.split("\n\n")
        .filter(|block| !block.is_empty() && !block.starts_with(':'))
        .map(|block| {
            let mut id = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("id: ") {
                    id = value.parse().ok();
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data.push_str(value);
                }
            }
            (id, data)
        })
        .collect()
}

async fn rv23_a_reconnect_with_last_event_id_over_http(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "greet", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m1".into(),
            },
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "Hel".into(),
            },
        ],
    )
    .await;
    let (tailer, subscriptions) = fast_subscriptions(&log.store);
    let thread = log.thread.clone();
    let app = axum::Router::new().route(
        "/events",
        axum::routing::get(move |headers: HeaderMap| {
            let subscriptions = subscriptions.clone();
            let thread = thread.clone();
            async move {
                let at = last_event_id(&headers).map_or_else(Subscribe::join, Subscribe::after);
                sse(subscriptions.subscribe(&thread, at).await.unwrap())
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client_http = reqwest::Client::new();
    let mut held: Vec<ag_ui::Event> = Vec::new();
    let mut stored_seqs: Vec<u64> = Vec::new();
    let take = |lines: &[(Option<u64>, String)], held: &mut Vec<ag_ui::Event>| {
        held.extend(
            lines
                .iter()
                .map(|(_, data)| serde_json::from_str::<ag_ui::Event>(data).unwrap()),
        );
        lines.iter().filter_map(|(id, _)| *id).max().unwrap()
    };

    // A response cut right after a join catch-up: its last frame carries H.
    let position = log.head().await;
    let mut body = client_http.get(&url).send().await.unwrap().bytes_stream();
    let lines = read_until(&mut body, position).await;
    let last = take(&lines, &mut held);
    drop(body);
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m1".into(),
            delta: "lo ".into(),
        }],
    )
    .await;

    // The reconnect starts at H + 1 (after the catch-up that reopens the run at H).
    let response = client_http
        .get(&url)
        .header("last-event-id", last.to_string())
        .send()
        .await
        .unwrap();
    let mut body = response.bytes_stream();
    let lines = read_until(&mut body, log.head().await).await;
    let first_stored = lines.iter().filter_map(|(id, _)| *id).find(|id| *id > last);
    assert_eq!(first_stored, Some(last + 1));
    stored_seqs.extend(
        lines
            .iter()
            .filter_map(|(id, _)| *id)
            .filter(|id| *id > last),
    );
    let last = take(&lines, &mut held);
    drop(body);
    log.emit(
        &mut run,
        &[
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "world".into(),
            },
            RunEvent::TextFinished {
                message: "m1".into(),
                incomplete: false,
            },
        ],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;

    // A response cut mid-run, then a reconnect from its last stored id.
    let response = client_http
        .get(&url)
        .header("last-event-id", last.to_string())
        .send()
        .await
        .unwrap();
    let mut body = response.bytes_stream();
    let lines = read_until(&mut body, log.head().await).await;
    stored_seqs.extend(
        lines
            .iter()
            .filter_map(|(id, _)| *id)
            .filter(|id| *id > last),
    );
    take(&lines, &mut held);
    assert_eq!(
        stored_seqs,
        (position + 1..=log.head().await).collect::<Vec<_>>(),
        "no gap, no repeat"
    );
    let screen = client(&[], &held);
    assert_eq!(screen.text_of("m1"), Some("Hello world"));
    assert_eq!(screen.messages().len(), 2, "u1 and m1, once each");
    tailer.close().await;
}

on_both_stores!(
    rv01_a_card_answered_around_a_join_ends_answered,
    rv02_an_activity_replaced_by_a_finish_around_a_join_ends_as_stored,
    rv03_a_snapshot_reads_state_and_messages_at_one_moment,
    rv06_a_tool_message_with_another_messages_id_is_refused,
    rv07_a_watch_reads_no_conversation,
    rv08_join_with_an_open_message_already_stored_shows_it_once,
    rv09_the_check_is_seeded_when_it_starts,
    rv10_a_watcher_ends_with_what_the_store_holds,
    rv11_watchers_and_joiners_across_a_takeover_by_hand,
    rv12_after_n_at_a_boundary_reads_no_conversation,
    rv14_a_message_that_answered_nothing_has_no_question_id,
    rv15_an_empty_watch_stays_open_and_a_repeated_id_is_watched_once,
    rv16_read_request_reads_waiting_client_calls_once,
    rv17_resume_with_two_agents_approvals_answers_only_one,
    rv18_an_until_idle_stream_never_ends_empty,
    rv19_a_deleted_thread_ends_its_subscriptions,
    rv22_a_catch_up_checks_that_it_has_every_event,
    rv23_a_reconnect_with_last_event_id_over_http,
);
