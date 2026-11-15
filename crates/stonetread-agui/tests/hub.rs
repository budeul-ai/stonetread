//! What the output layer promises, checked against a hub over the in-memory store.

use std::sync::Arc;
use std::time::Duration;

use ag_ui::server::EventVerifier;
use futures::StreamExt;
use serde_json::{Value, json};
use stonetread_core::event::{Outcome, RunEvent};
use stonetread_core::id::{RunId, ThreadId};
use stonetread_core::message::Message;
use stonetread_core::model::Usage;
use stonetread_core::store::{NewRun, NewThread, RunFinish, RunStatus, Store};
use stonetread_core::streaming::{Pace, StreamingConfig};
use stonetread_store::MemoryStore;
use stonetread_agui::{Cursor, Hub, HubConfig, RunEmitter, RunOutput, Sequenced, Subscription};

const THREAD: &str = "thread-1";

async fn store_with_thread() -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::new());
    store
        .ensure_thread(NewThread { id: THREAD.into(), scope: "project:p1".into(), title: None })
        .await
        .unwrap();
    store
}

fn hub_over(store: &Arc<MemoryStore>, streaming: StreamingConfig) -> Hub {
    Hub::new(store.clone(), HubConfig { streaming, ..HubConfig::default() })
}

async fn immediate_hub() -> (Arc<MemoryStore>, Hub) {
    let store = store_with_thread().await;
    let hub = hub_over(&store, StreamingConfig::IMMEDIATE);
    (store, hub)
}

/// Records a run in the store, as the runtime does before a run publishes anything.
async fn record_run(store: &MemoryStore, run: &str) {
    store
        .create_run(NewRun {
            id: run.into(),
            thread: THREAD.into(),
            agent: format!("instance:{run}").as_str().into(),
            parent: None,
            initiator: None,
            model: "m".into(),
            agent_snapshot: json!({}),
            worker: "w".into(),
        })
        .await
        .unwrap();
}

async fn open(hub: &Hub, run: &str) -> RunEmitter {
    let output = RunOutput { author: Some("instance:aa".into()), ..RunOutput::default() };
    hub.open_run(&THREAD.into(), &run.into(), output).await.unwrap()
}

fn say(emitter: &RunEmitter, message: &str, pieces: &[&str]) {
    emitter.emit(RunEvent::TextStarted { message: message.into() });
    for piece in pieces {
        emitter.emit(RunEvent::TextDelta { message: message.into(), delta: (*piece).into() });
    }
    emitter.emit(RunEvent::TextFinished { message: message.into() });
}

async fn finish(emitter: &RunEmitter) {
    emitter.emit(RunEvent::RunFinished { outcome: Outcome::Success, usage: Usage::default() });
    emitter.drained().await;
}

/// What is waiting in a subscription right now, without blocking for more.
async fn drain(subscription: &mut Subscription) -> Vec<Arc<Sequenced>> {
    let mut events = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(20), subscription.next()).await {
        events.push(event);
    }
    events
}

fn types(events: &[Arc<Sequenced>]) -> Vec<&'static str> {
    events.iter().map(|event| event.event.event_type().as_str()).collect()
}

fn seqs(events: &[Arc<Sequenced>]) -> Vec<u64> {
    events.iter().map(|event| event.seq).collect()
}

/// The text of every content event, joined.
fn text(events: &[Arc<Sequenced>]) -> String {
    events
        .iter()
        .filter(|event| event.event.event_type().as_str() == "TEXT_MESSAGE_CONTENT")
        .map(|event| serde_json::to_value(&event.event).unwrap()["delta"].as_str().unwrap().to_owned())
        .collect()
}

fn verify_as_one_run(events: &[Arc<Sequenced>]) {
    let mut verifier = EventVerifier::new();
    for event in events {
        verifier.observe(&event.event).unwrap_or_else(|error| panic!("seq {}: {error}", event.seq));
    }
}

#[tokio::test]
async fn every_client_sees_the_same_events_in_the_same_order() {
    let (_store, hub) = immediate_hub().await;
    let thread = ThreadId::from(THREAD);
    let mut first = hub.subscribe(&thread, Cursor::Live).await.unwrap();
    let mut second = hub.subscribe(&thread, Cursor::Live).await.unwrap();
    assert_eq!(hub.watchers(&thread), 2);

    let emitter = open(&hub, "run-1").await;
    say(&emitter, "m-1", &["안녕", "하세요"]);
    finish(&emitter).await;

    let (first, second) = (drain(&mut first).await, drain(&mut second).await);
    assert_eq!(first, second);
    assert_eq!(
        types(&first),
        ["RUN_STARTED", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END", "RUN_FINISHED"]
    );
    assert_eq!(seqs(&first), [1, 2, 3, 4, 5, 6]);
    assert!(first.iter().all(|event| event.run == Some(RunId::from("run-1"))));
    verify_as_one_run(&first);

    // Every event carries the time it was published; the first says who is writing.
    let start = serde_json::to_value(&first[1].event).unwrap();
    assert_eq!(start["metadata"]["author"], "instance:aa");
    assert!(start["timestamp"].as_i64().unwrap() > 1_700_000_000_000);
}

#[tokio::test]
async fn a_client_that_joins_mid_run_gets_the_run_from_its_start() {
    let (store, hub) = immediate_hub().await;
    let thread = ThreadId::from(THREAD);

    // A finished run: its message is settled, in the store.
    let done = store
        .create_run(NewRun {
            id: "run-1".into(),
            thread: thread.clone(),
            agent: "instance:aa".into(),
            parent: None,
            initiator: None,
            model: "m".into(),
            agent_snapshot: json!({}),
            worker: "w".into(),
        })
        .await
        .unwrap();
    hub.append_message(&thread, Message::user("u-1", "첫 질문").by("user:u1")).await.unwrap();
    let emitter = open(&hub, "run-1").await;
    say(&emitter, "a-1", &["첫 답"]);
    store.append_messages(&thread, Some(&done.id), vec![Message::assistant("a-1", "첫 답", vec![])]).await.unwrap();
    store
        .finish_run(
            &done.id,
            RunFinish {
                status: RunStatus::Succeeded,
                error: None,
                usage: Usage::default(),
                steps: 1,
                state: None,
                digest: None,
                interrupts: vec![],
            },
        )
        .await
        .unwrap();
    finish(&emitter).await;

    // A second run is half way: it has stored one message and is writing another.
    store
        .create_run(NewRun {
            id: "run-2".into(),
            thread: thread.clone(),
            agent: "instance:aa".into(),
            parent: None,
            initiator: None,
            model: "m".into(),
            agent_snapshot: json!({}),
            worker: "w".into(),
        })
        .await
        .unwrap();
    let emitter = open(&hub, "run-2").await;
    say(&emitter, "a-2", &["생각한 것"]);
    store
        .append_messages(&thread, Some(&"run-2".into()), vec![Message::assistant("a-2", "생각한 것", vec![])])
        .await
        .unwrap();
    emitter.emit(RunEvent::TextStarted { message: "a-3".into() });
    emitter.emit(RunEvent::TextDelta { message: "a-3".into(), delta: "지금 쓰는 ".into() });
    emitter.drained().await;

    // The page opens now.
    let snapshot = hub.snapshot(&thread).await.unwrap();
    assert_eq!(snapshot.running, [RunId::from("run-2")]);
    let settled: Vec<&str> = snapshot.messages.iter().map(|stored| stored.message.id.as_str()).collect();
    assert_eq!(settled, ["u-1", "a-1"], "the run under way is left out of the snapshot");
    let mut late = hub.subscribe(&thread, Cursor::Snapshot(snapshot.seq)).await.unwrap();

    emitter.emit(RunEvent::TextDelta { message: "a-3".into(), delta: "답".into() });
    emitter.emit(RunEvent::TextFinished { message: "a-3".into() });
    finish(&emitter).await;

    // It is given the second run whole, and nothing of the first.
    let events = drain(&mut late).await;
    assert!(events.iter().all(|event| event.run == Some(RunId::from("run-2"))));
    assert_eq!(
        types(&events),
        [
            "RUN_STARTED", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END",
            "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END",
            "RUN_FINISHED",
        ]
    );
    assert_eq!(text(&events), "생각한 것지금 쓰는 답");
    verify_as_one_run(&events);

    // After the run, a new snapshot holds everything and a subscription from it is quiet.
    let snapshot = hub.snapshot(&thread).await.unwrap();
    assert!(snapshot.running.is_empty());
    assert_eq!(snapshot.messages.len(), 3);
    let mut quiet = hub.subscribe(&thread, Cursor::Snapshot(snapshot.seq)).await.unwrap();
    assert!(drain(&mut quiet).await.is_empty());
}

#[tokio::test]
async fn a_client_that_reconnects_continues_where_it_stopped() {
    let (_store, hub) = immediate_hub().await;
    let thread = ThreadId::from(THREAD);
    let mut watching = hub.subscribe(&thread, Cursor::Live).await.unwrap();
    let emitter = open(&hub, "run-1").await;
    say(&emitter, "m-1", &["하나 ", "둘 "]);
    emitter.drained().await;

    // The connection drops after four events.
    let seen = drain(&mut watching).await;
    let last_applied = seen[3].seq;
    drop(watching);

    emitter.emit(RunEvent::TextStarted { message: "m-2".into() });
    emitter.emit(RunEvent::TextDelta { message: "m-2".into(), delta: "셋".into() });
    emitter.drained().await;

    let mut back = hub.subscribe(&thread, Cursor::After(last_applied)).await.unwrap();
    emitter.emit(RunEvent::TextFinished { message: "m-2".into() });
    finish(&emitter).await;

    let rest = drain(&mut back).await;
    assert_eq!(seqs(&rest), [5, 6, 7, 8, 9], "nothing lost and nothing twice");
    let whole: Vec<Arc<Sequenced>> = seen[..4].iter().cloned().chain(rest).collect();
    assert_eq!(text(&whole), "하나 둘 셋");
    verify_as_one_run(&whole);

    // A cursor at the end gets only what comes next.
    let mut caught_up = hub.subscribe(&thread, Cursor::After(9)).await.unwrap();
    assert!(drain(&mut caught_up).await.is_empty());
}

#[tokio::test]
async fn what_was_streamed_is_stored_and_replayed_by_a_new_hub() {
    let store = store_with_thread().await;
    let thread = ThreadId::from(THREAD);
    record_run(&store, "run-1").await;
    record_run(&store, "run-2").await;
    {
        let hub = hub_over(&store, StreamingConfig::IMMEDIATE);
        let emitter = open(&hub, "run-1").await;
        say(&emitter, "m-1", &["조각 ", "셋이 ", "한 줄로"]);
        emitter.emit(RunEvent::ToolCallStarted { call: "c-1".into(), name: "search".into(), parent: None, title: None });
        emitter.emit(RunEvent::ToolCallArgs { call: "c-1".into(), delta: "{\"q\":".into() });
        emitter.emit(RunEvent::ToolCallArgs { call: "c-1".into(), delta: "\"가격\"}".into() });
        emitter.emit(RunEvent::ToolCallFinished { call: "c-1".into() });
        finish(&emitter).await;
        hub.flush().await.unwrap();
    }

    // Pieces that followed one another are one row, covering the seqs they had.
    let rows = store.events(&thread, 0, 100).await.unwrap();
    let shape: Vec<(&str, u64, u64)> = rows.iter().map(|row| (row.event_type.as_str(), row.first_seq, row.seq)).collect();
    assert_eq!(
        shape,
        [
            ("RUN_STARTED", 1, 1),
            ("TEXT_MESSAGE_START", 2, 2),
            ("TEXT_MESSAGE_CONTENT", 3, 5),
            ("TEXT_MESSAGE_END", 6, 6),
            ("TOOL_CALL_START", 7, 7),
            ("TOOL_CALL_ARGS", 8, 9),
            ("TOOL_CALL_END", 10, 10),
            ("RUN_FINISHED", 11, 11),
        ]
    );
    assert_eq!(rows[2].payload["delta"], "조각 셋이 한 줄로");
    assert_eq!(rows[5].payload["delta"], "{\"q\":\"가격\"}");
    assert_eq!(store.thread(&thread).await.unwrap().unwrap().event_seq, 11);

    // The process restarts. A new hub has nothing in memory and continues the numbering.
    let hub = hub_over(&store, StreamingConfig::IMMEDIATE);
    let mut from_start = hub.subscribe(&thread, Cursor::After(0)).await.unwrap();
    let replayed = drain(&mut from_start).await;
    assert_eq!(seqs(&replayed), [1, 2, 5, 6, 7, 9, 10, 11]);
    assert_eq!(text(&replayed), "조각 셋이 한 줄로");
    verify_as_one_run(&replayed);

    // A client that had applied up to the end of the text continues after it.
    let mut after_text = hub.subscribe(&thread, Cursor::After(6)).await.unwrap();
    assert_eq!(seqs(&drain(&mut after_text).await), [7, 9, 10, 11]);

    // One that stopped in the middle of the merged text cannot be continued exactly.
    let error = hub.subscribe(&thread, Cursor::After(4)).await.unwrap_err();
    assert!(error.to_string().contains("take a new snapshot"), "{error}");

    // A snapshot taken mid-run is honoured from the store as well.
    let mut mid_run = hub.subscribe(&thread, Cursor::Snapshot(4)).await.unwrap();
    assert_eq!(seqs(&drain(&mut mid_run).await), [1, 2, 5, 6, 7, 9, 10, 11]);

    let emitter = open(&hub, "run-2").await;
    finish(&emitter).await;
    let mut live = hub.subscribe(&thread, Cursor::After(11)).await.unwrap();
    assert_eq!(seqs(&drain(&mut live).await), [12, 13]);
}

#[tokio::test(start_paused = true)]
async fn text_is_let_out_at_the_pace_of_the_run() {
    let store = store_with_thread().await;
    let hub = hub_over(&store, StreamingConfig::IMMEDIATE);
    let thread = ThreadId::from(THREAD);
    let mut watching = hub.subscribe(&thread, Cursor::Live).await.unwrap();

    // This run's agent asks for 30 characters a second.
    let pace = Pace::Steady { chars_per_second: 30.0, max_lag: Duration::from_secs(60) };
    let output = RunOutput { streaming: Some(StreamingConfig { text: pace, reasoning: Pace::Immediate }), ..RunOutput::default() };
    let emitter = hub.open_run(&thread, &"run-1".into(), output).await.unwrap();
    // The model sends 60 characters at once.
    let answer = "가나다라마바사아자차".repeat(6);
    say(&emitter, "m-1", &[&answer]);
    emitter.emit(RunEvent::ToolCallStarted { call: "c-1".into(), name: "search".into(), parent: None, title: None });

    // After one second about half is out, and the tool call has not jumped the queue.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let first_second = drain(&mut watching).await;
    let shown = text(&first_second).chars().count();
    assert!((25..=35).contains(&shown), "{shown} characters after one second");
    assert!(!types(&first_second).contains(&"TOOL_CALL_START"));
    assert!(types(&first_second).iter().filter(|kind| **kind == "TEXT_MESSAGE_CONTENT").count() >= 10);

    // After another second and a bit, the rest is out, in order.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let rest = drain(&mut watching).await;
    assert_eq!(format!("{}{}", text(&first_second), text(&rest)), answer);
    assert_eq!(types(&rest)[types(&rest).len() - 2..], ["TEXT_MESSAGE_END", "TOOL_CALL_START"]);

    // Stopping a run lets out what was already written, at once.
    say(&emitter, "m-2", &[&answer]);
    emitter.hurry();
    emitter.emit(RunEvent::RunFinished { outcome: Outcome::Cancelled, usage: Usage::default() });
    emitter.drained().await;
    let stopped = drain(&mut watching).await;
    assert_eq!(text(&stopped), answer);
    assert_eq!(*types(&stopped).last().unwrap(), "RUN_FINISHED");
}

#[tokio::test]
async fn a_message_from_outside_a_run_reaches_everyone_once() {
    let (_store, hub) = immediate_hub().await;
    let thread = ThreadId::from(THREAD);
    let mut watching = hub.subscribe(&thread, Cursor::Live).await.unwrap();

    let message = Message::user("u-1", "@Researcher 조사해줘").by("user:u2");
    let stored = hub.append_message(&thread, message.clone()).await.unwrap();
    assert_eq!(stored.seq, 1);
    let events = drain(&mut watching).await;
    assert_eq!(types(&events), ["TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END"]);
    assert!(events.iter().all(|event| event.run.is_none()));
    let start: Value = serde_json::to_value(&events[0].event).unwrap();
    assert_eq!((start["role"].as_str(), start["metadata"]["author"].as_str()), (Some("user"), Some("user:u2")));

    // Sent again (a retry), it is not added and not announced again.
    assert_eq!(hub.append_message(&thread, message).await.unwrap().seq, 1);
    assert!(drain(&mut watching).await.is_empty());

    // What only an agent reads is stored and announced to no one.
    let hidden = Message::context("ctx-1", "instance:aa".into(), "다른 대화에서 한 일");
    assert_eq!(hub.append_message(&thread, hidden).await.unwrap().seq, 2);
    assert!(drain(&mut watching).await.is_empty());

    // A snapshot taken now holds the message, and a subscription from it does not repeat it.
    let snapshot = hub.snapshot(&thread).await.unwrap();
    assert_eq!(snapshot.agui_messages().len(), 1, "the hidden message is not for clients");
    let mut after = hub.subscribe(&thread, Cursor::Snapshot(snapshot.seq)).await.unwrap();
    assert!(drain(&mut after).await.is_empty());
}

#[tokio::test]
async fn the_run_endpoint_stream_holds_one_run_and_ends_with_it() {
    let (_store, hub) = immediate_hub().await;
    let thread = ThreadId::from(THREAD);
    let subscription = hub.subscribe(&thread, Cursor::Live).await.unwrap();
    let stream = subscription.into_run_stream("run-2".into());

    // Two agents answer in the same thread at the same time.
    let (first, second) = (open(&hub, "run-1").await, open(&hub, "run-2").await);
    say(&first, "m-1", &["첫째"]);
    say(&second, "m-2", &["둘째"]);
    finish(&first).await;
    finish(&second).await;
    hub.append_message(&thread, Message::user("u-9", "나중 메시지")).await.unwrap();

    let events: Vec<Arc<Sequenced>> = tokio::time::timeout(Duration::from_secs(1), stream.collect()).await.unwrap();
    assert!(events.iter().all(|event| event.run == Some(RunId::from("run-2"))));
    assert_eq!(text(&events), "둘째");
    assert_eq!(*types(&events).last().unwrap(), "RUN_FINISHED");
    verify_as_one_run(&events);
}

#[tokio::test]
async fn a_thread_that_does_not_exist_cannot_be_watched() {
    let (_store, hub) = immediate_hub().await;
    let missing = ThreadId::from("nowhere");
    assert!(hub.subscribe(&missing, Cursor::Live).await.is_err());
    assert!(hub.snapshot(&missing).await.is_err());
    assert_eq!(hub.watchers(&missing), 0);
}
