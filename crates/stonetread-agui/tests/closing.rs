//! Exercises how subscriptions report that they closed for a
//! reason says so (`stonetread.closing`, D3/S14), `SHUT_DOWN` after `close`, a watch's deleted
//! thread, `"state": null` (N2), and the snapshot's camelCase JSON (N6).
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_agui::Frame;
use stonetread_core::{
    Author, ErrorCode, ExecutionScope, RememberOffer, RunEvent, RunStatus, RunsOn, Subscribe,
};
use support::scenarios::request_delete;
use support::{
    Backend, Log, approval, call, calling, check, client, digest, events, json as as_json,
    subscriptions, to_end, types, until,
};

/// x's run stored a call and ended waiting for its approval: the thread is idle with x's
/// interrupt open.
async fn x_waits_for_an_approval(log: &Log) {
    log.person("u1", "delete /tmp/x", "user:1").await;
    let x = log.start("r1", "x").await;
    request_delete(log, x, "m1", approval("c1", "delete_file")).await;
}

/// A run that has sent some text and is still running.
async fn streaming(log: &Log) {
    log.person("u1", "go", "user:1").await;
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
}

/// The value of a `CUSTOM stonetread.closing`.
fn closing_value(frame: &Frame) -> Value {
    let event = as_json(&frame.known_event());
    assert_eq!(event["type"], "CUSTOM", "{event}");
    assert_eq!(event["name"], "stonetread.closing", "{event}");
    event["value"].clone()
}

/// rv28: inside a run, `close()` gives the `CUSTOM` alone with the position, then the end; no
/// `RUN_FINISHED`.
async fn rv28_close_inside_a_run_says_closing_and_ends_without_run_finished(backend: Backend) {
    let log = backend.log().await;
    streaming(&log).await;
    let head = log.head().await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    // A stored frame is already buffered when shutdown starts. Reconnect must still
    // start at the last frame this subscriber actually received.
    let last_seen = head - 1;
    let before = until(&mut subscription, last_seen).await;
    subscriptions.close();
    let rest = to_end(&mut subscription).await;
    assert_eq!(types(&rest), ["CUSTOM"]);
    assert_eq!(rest[0].seq, Some(last_seen));
    assert_eq!(
        closing_value(&rest[0]),
        json!({ "reason": "shutdown", "lastEventSeq": last_seen })
    );
    let mut all = events(&before);
    all.extend(events(&rest));
    check(&[], &all, true);
    assert_eq!(tailer.check_failures(), 0);
}

/// rv29: between runs, `close()` gives a closing run that restates the open interrupts, or
/// `success` without them.
async fn rv29_close_between_runs_sends_a_closing_run_with_the_open_interrupts(backend: Backend) {
    for waiting in [true, false] {
        let log = backend.log().await;
        if waiting {
            x_waits_for_an_approval(&log).await;
        } else {
            log.person("u1", "just a note", "user:1").await;
        }
        let head = log.head().await;
        let (_tailer, subscriptions) = subscriptions(&log.store);
        let mut subscription = subscriptions
            .subscribe(&log.thread, Subscribe::join())
            .await
            .unwrap();
        until(&mut subscription, head).await;
        subscriptions.close();
        let rest = to_end(&mut subscription).await;
        assert_eq!(types(&rest), ["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]);
        let started = as_json(&rest[0].known_event());
        assert_eq!(started["runId"], format!("catch-up {} {head}", log.thread));
        assert_eq!(
            closing_value(&rest[1]),
            json!({ "reason": "shutdown", "lastEventSeq": head })
        );
        let finished = as_json(&rest[2].known_event());
        if waiting {
            assert_eq!(finished["outcome"]["type"], "interrupt", "{finished}");
            assert_eq!(finished["outcome"]["interrupts"][0]["id"], "c1");
        } else {
            assert_eq!(finished["outcome"]["type"], "success", "{finished}");
        }
        assert_eq!(
            rest.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            [None, None, Some(head)]
        );
        check(&[], &events(&rest), false);
    }
}

/// rv30: a deleted thread's subscribers, one inside a run and one between runs, each end with
/// the closing of its shape, reason `thread_deleted`; `subscribe` again is `THREAD_DELETED`.
async fn rv30_a_deleted_thread_says_closing_thread_deleted(backend: Backend) {
    let log = backend.log().await;
    let idle = log.thread("t-2");
    streaming(&log).await;
    idle.person("u1", "hi", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut inside = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let mut between = subscriptions
        .subscribe(&idle.thread, Subscribe::join())
        .await
        .unwrap();
    let inside_before = until(&mut inside, log.head().await).await;
    until(&mut between, idle.head().await).await;
    log.delete().await;
    idle.delete().await;
    for thread in [&log.thread, &idle.thread] {
        tailer.wake(thread);
    }
    tailer.tick().await;
    let inside_rest = to_end(&mut inside).await;
    let between_rest = to_end(&mut between).await;
    // What the deletion's stop wrote comes first; then the closing of where it stands.
    let open = events(&inside_before)
        .iter()
        .chain(events(&inside_rest).iter())
        .filter(|event| !matches!(event, ag_ui::Event::Custom(_)))
        .fold(false, |open, event| match event {
            ag_ui::Event::RunStarted(_) => true,
            ag_ui::Event::RunFinished(_) | ag_ui::Event::RunError(_) => false,
            _ => open,
        });
    let last = inside_rest.last().unwrap();
    assert_eq!(closing_value(last)["reason"], "thread_deleted");
    assert!(
        open,
        "the run is still open on the wire: {:?}",
        types(&inside_rest)
    );
    assert_eq!(
        types(&between_rest),
        ["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]
    );
    assert_eq!(closing_value(&between_rest[1])["reason"], "thread_deleted");
    assert_eq!(
        as_json(&between_rest[2].known_event())["outcome"]["type"],
        "success"
    );
    for thread in [&log.thread, &idle.thread] {
        let error = subscriptions
            .subscribe(thread, Subscribe::join())
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    }
}

/// rv31: after `close`, `subscribe` and `watch` are `SHUT_DOWN`; an open watch yields it once,
/// then ends.
async fn rv31_subscribe_and_watch_after_close_are_shut_down(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "hi", "user:1").await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut watch = subscriptions.watch(vec![log.thread.clone()]).await.unwrap();
    subscriptions.close();
    let error = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    let error = subscriptions
        .watch(vec![log.thread.clone()])
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    let error = watch.next().await.unwrap().unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    assert!(watch.next().await.is_none());
}

/// rv32: a watch of two threads; one is deleted: one `ThreadUpdated{deleted: true}` for it,
/// then nothing; the other goes on.
async fn rv32_a_watch_reports_a_deleted_thread_once(backend: Backend) {
    let log = backend.log().await;
    let other = log.thread("t-2");
    log.person("u1", "hi", "user:1").await;
    other.person("u1", "hi", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut watch = subscriptions
        .watch(vec![log.thread.clone(), other.thread.clone()])
        .await
        .unwrap();
    log.delete().await;
    tailer.wake(&log.thread);
    tailer.tick().await;
    let update = tokio::time::timeout(Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(Some(&update.thread_id), log.thread.conversation_id());
    assert!(update.deleted, "{update:?}");
    // A new process starts watching after the deletion and never receives a change to
    // that head. It still reports the tombstone immediately.
    let (_fresh_tailer, fresh) = support::subscriptions(&log.store);
    let mut late = fresh.watch(vec![log.thread.clone()]).await.unwrap();
    let reported = futures::FutureExt::now_or_never(late.next())
        .expect("an already deleted thread must not wait for another change")
        .unwrap()
        .unwrap();
    assert_eq!(reported, update);
    assert!(futures::FutureExt::now_or_never(late.next()).is_none());
    log.delete().await;
    tailer.wake(&log.thread);
    tailer.tick().await;
    let nothing = tokio::time::timeout(Duration::from_millis(100), watch.next()).await;
    assert!(
        nothing.is_err(),
        "the deleted thread is dropped: {nothing:?}"
    );
    other.person("u2", "still here", "user:1").await;
    tailer.wake(&other.thread);
    tailer.tick().await;
    let update = tokio::time::timeout(Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(Some(&update.thread_id), other.thread.conversation_id());
    assert!(!update.deleted);
}

/// rv33: the closing frames as SSE: the last carries the position as its `id:`, so a browser's
/// `EventSource` reconnects from there.
async fn rv33_the_closing_frame_has_the_position_as_its_sse_id(backend: Backend) {
    // Inside a run: one frame, `id: pos`, the `CUSTOM`.
    let log = backend.log().await;
    streaming(&log).await;
    let head = log.head().await;
    let (_tailer, pod) = subscriptions(&log.store);
    let mut subscription = pod
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    until(&mut subscription, head).await;
    pod.close();
    let rest = to_end(&mut subscription).await;
    let text = stonetread_agui::frame(&rest[0]);
    let (id, data) = text.split_once('\n').unwrap();
    assert_eq!(id, format!("id: {head}"));
    let data: Value = serde_json::from_str(data.trim().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(data["name"], "stonetread.closing");
    // Between runs: no `id:` until the closing run's last frame.
    let log = backend.log().await;
    x_waits_for_an_approval(&log).await;
    let head = log.head().await;
    let (_tailer, pod) = subscriptions(&log.store);
    let mut subscription = pod.subscribe(&log.thread, Subscribe::join()).await.unwrap();
    until(&mut subscription, head).await;
    pod.close();
    let rest = to_end(&mut subscription).await;
    let texts: Vec<String> = rest.iter().map(stonetread_agui::frame).collect();
    assert!(!texts[0].starts_with("id:") && !texts[1].starts_with("id:"));
    assert!(
        texts[2].starts_with(&format!("id: {head}\n")),
        "{}",
        texts[2]
    );
}

/// rv34: `next()` raced against a timer, many times, while `close()` lands: the closing comes
/// once, in order (cancel safety).
#[tokio::test]
async fn rv34_a_dropped_pending_next_during_close_loses_no_closing() {
    for round in 0..40u64 {
        let log = Log::new();
        if round % 2 == 0 {
            streaming(&log).await;
        } else {
            x_waits_for_an_approval(&log).await;
        }
        let (_tailer, subscriptions) = subscriptions(&log.store);
        let mut subscription = subscriptions
            .subscribe(&log.thread, Subscribe::beginning())
            .await
            .unwrap();
        let mut got = Vec::new();
        let mut ended = false;
        for step in 0u64..400 {
            if step == round % 7 + 2 {
                subscriptions.close();
            }
            let timer = tokio::time::sleep(Duration::from_micros((step * 37 + round) % 3000));
            // `None`: the timer won and the pending `next()` was dropped.
            let polled = tokio::select! {
                next = subscription.next() => Some(next),
                () = timer => None,
            };
            match polled {
                Some(Some(frame)) => got.push(frame.unwrap()),
                Some(None) => {
                    ended = true;
                    break;
                }
                None => {}
            }
        }
        assert!(ended, "round {round}: {:?}", types(&got));
        let closings = got
            .iter()
            .filter(|frame| as_json(&frame.known_event())["name"] == "stonetread.closing")
            .count();
        assert_eq!(closings, 1, "round {round}: {:?}", types(&got));
        check(&[], &events(&got), true);
    }
}

/// rv35 (N2): `"state": null` is read as no state, with a `debug` line; `forwardedProps: null`
/// still works.
#[tokio::test]
async fn rv35_state_null_is_no_state() {
    let body = json!({
        "threadId": "t-1", "runId": "r", "state": null, "forwardedProps": null,
        "messages": [{ "id": "u1", "role": "user", "content": "hi" }], "tools": [], "context": [],
    });
    let captured = support::capture_at(tracing::Level::DEBUG);
    let input = stonetread_agui::decode(body.to_string().as_bytes()).unwrap();
    assert_eq!(input.messages.len(), 1);
    assert!(
        captured
            .errors()
            .iter()
            .any(|line| line.contains("state: null")),
        "{:?}",
        captured.errors()
    );
    // A state that is not null is read as it is (and ignored later).
    let mut body = body;
    body["state"] = json!({ "n": 1 });
    stonetread_agui::decode(body.to_string().as_bytes()).unwrap();
    let error = stonetread_agui::decode(b"{\"state\": null").unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

/// Every key of a JSON value, at any depth, with where it is.
fn keys(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                out.push(format!("{at}.{key}"));
                keys(inner, &format!("{at}.{key}"), out);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                keys(inner, &format!("{at}[{index}]"), out);
            }
        }
        _ => {}
    }
}

/// rv36 (N6): the snapshot's JSON is camelCase throughout; no `null`.
async fn rv36_the_snapshot_json_is_camel_case(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "send it", "user:1").await;
    let mut r0 = log.start("r0", "planner").await;
    log.post_card(&mut r0, "q0", "Which day?", &["Mon", "Tue"])
        .await;
    log.finish(r0, RunStatus::Succeeded, vec![]).await;
    let mut x = log.start("r1", "x").await;
    let (message, new) = calling("m1", "", "c1", "mail__send", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "mail__send", "m1", &["{}"]),
    )
    .await;
    let mut question = approval("c1", "mail__send");
    question.body.toolset = Some("mail".into());
    question.body.account = Some("work".into());
    question.body.account_owner = Some(Author::new("user:2").name("Jiyoung"));
    question.body.remember = Some(
        RememberOffer::new("mail.send")
            .any_requester()
            .expires_in(Duration::from_hours(1)),
    );
    question.expires_in = Some(Duration::from_hours(1));
    log.finish_with(x, RunStatus::Interrupted, vec![question], |mut finish| {
        finish.state = Some(json!({ "step": 2 }));
        finish
    })
    .await;
    let snapshot =
        stonetread_agui::snapshot(log.store.as_ref(), &ExecutionScope::from(support::THREAD))
            .await
            .unwrap();
    let json = serde_json::to_value(&snapshot).unwrap();
    let top: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(top, ["messages", "pendingQuestions", "state", "threadId"]);
    assert_eq!(json["state"], json!({ "step": 2 }));
    let pending = &json["pendingQuestions"];
    let approval = pending
        .as_array()
        .unwrap()
        .iter()
        .find(|question| question["id"] == "c1")
        .unwrap();
    assert_eq!(approval["kind"], "approval");
    assert_eq!(approval["gatesCall"], true);
    assert_eq!(approval["runId"], "r1");
    assert_eq!(
        approval["requestedBy"],
        json!({ "id": "user:1", "name": "민수" })
    );
    assert_eq!(approval["toolCallId"], "c1");
    assert_eq!(
        approval["accountOwner"],
        json!({ "id": "user:2", "name": "Jiyoung" })
    );
    assert_eq!(approval["remember"]["anyRequester"], true);
    assert_eq!(approval["remember"]["upto"], "thread");
    assert_eq!(approval["remember"]["expiresIn"], 3_600_000);
    assert!(approval["expiresAt"].as_str().unwrap().ends_with('Z'));
    assert!(
        pending.as_array().unwrap().iter().any(|q| q["id"] == "q0"),
        "the card's question"
    );
    let mut all = Vec::new();
    keys(&json, "", &mut all);
    let snake: Vec<&String> = all
        .iter()
        .filter(|key| {
            key.rsplit('.')
                .next()
                .is_some_and(|last| last.contains('_'))
        })
        .collect();
    assert!(snake.is_empty(), "snake_case keys: {snake:?}");
    assert!(!json.to_string().contains("null"), "{json}");
}

/// rv37: `after(n)` already has the content at n. Even on shutdown before the first poll,
/// the standard client requires the closing to start with a `RUN_STARTED`.
async fn rv37_close_before_the_first_poll_sends_the_closing_run(backend: Backend) {
    let log = backend.log().await;
    streaming(&log).await;
    let start = log.head().await - 1;
    let (_tailer, pod) = subscriptions(&log.store);
    let mut subscription = pod
        .subscribe(&log.thread, Subscribe::after(start))
        .await
        .unwrap();
    pod.close();
    let frames = to_end(&mut subscription).await;
    assert_eq!(types(&frames), ["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]);
    assert_eq!(
        as_json(&frames[0].known_event())["runId"],
        format!("catch-up {} {start}", log.thread)
    );
    assert_eq!(
        closing_value(&frames[1]),
        json!({ "reason": "shutdown", "lastEventSeq": start })
    );
    assert_eq!(frames[2].seq, Some(start));
    check(&[], &events(&frames), false);
}

/// rv38: a joining client has no history. The shutdown cursor must cover exactly what
/// it got, including the text still streaming when the snapshot was taken.
async fn rv38_shutdown_finishes_a_join_before_advertising_its_cursor(backend: Backend) {
    let log = backend.log().await;
    streaming(&log).await;
    let head = log.head().await;
    for already_sent in [0, 1, 4] {
        let (_tailer, pod) = subscriptions(&log.store);
        let mut subscription = pod.subscribe(&log.thread, Subscribe::join()).await.unwrap();
        let mut frames = Vec::new();
        for _ in 0..already_sent {
            frames.push(subscription.next().await.unwrap().unwrap());
        }
        pod.close();
        frames.extend(to_end(&mut subscription).await);
        let snapshot = client(&[], &events(&frames));
        assert_eq!(
            digest(snapshot.messages()),
            [
                ("u1".into(), "user:go".into()),
                ("m1".into(), "assistant:Hel|".into())
            ]
            .into(),
            "shutdown after {already_sent} frames"
        );
        let last = frames.last().unwrap();
        assert_eq!(
            closing_value(last),
            json!({ "reason": "shutdown", "lastEventSeq": head })
        );
        assert_eq!(last.seq, Some(head));
        check(&[], &events(&frames), true);
    }
}

/// rv39: a pruned cursor turns into a join. Reconnect to another process with its
/// closing cursor and apply the next message to the snapshot.
async fn rv39_shutdown_during_a_pruned_reconnect_keeps_the_history(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "before", "user:1").await;
    let head = log.head().await;
    assert_eq!(log.prune().await, head);
    let (_tailer, pod) = subscriptions(&log.store);
    let mut stream = pod
        .subscribe(&log.thread, Subscribe::after(0))
        .await
        .unwrap();
    let mut frames = vec![stream.next().await.unwrap().unwrap()];
    log.person("u2", "after", "user:1").await;
    pod.close();
    frames.extend(to_end(&mut stream).await);
    let first = client(&[], &events(&frames));
    let cursor = frames.last().unwrap().seq.unwrap();
    assert_eq!(cursor, head);
    let (_tailer, other) = subscriptions(&log.second);
    let mut resumed = other
        .subscribe(&log.thread, Subscribe::after(cursor))
        .await
        .unwrap();
    let rest = until(&mut resumed, log.head().await).await;
    assert_eq!(rest[0].seq, Some(cursor + 1));
    let reconnected = client(first.messages(), &events(&rest));
    assert_eq!(
        digest(reconnected.messages()),
        digest(&log.conversation().await)
    );
    check(&[], &events(&frames), false);
}

on_both_stores!(
    rv28_close_inside_a_run_says_closing_and_ends_without_run_finished,
    rv29_close_between_runs_sends_a_closing_run_with_the_open_interrupts,
    rv30_a_deleted_thread_says_closing_thread_deleted,
    rv31_subscribe_and_watch_after_close_are_shut_down,
    rv32_a_watch_reports_a_deleted_thread_once,
    rv33_the_closing_frame_has_the_position_as_its_sse_id,
    rv36_the_snapshot_json_is_camel_case,
    rv37_close_before_the_first_poll_sends_the_closing_run,
    rv38_shutdown_finishes_a_join_before_advertising_its_cursor,
    rv39_shutdown_during_a_pruned_reconnect_keeps_the_history,
);
