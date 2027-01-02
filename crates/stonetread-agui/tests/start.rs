//! Group B: the catch-up of each start, on logs written by hand through the store
//! (the engine's part played by `support::Log`).
#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use serde_json::json;
use stonetread_agui::{EventTailer, Frame, Subscription, Subscriptions};
use stonetread_core::{
    Answer, ErrorCode, Message, QuestionId, RunEvent, RunStatus, RunsOn, Store, Subscribe,
};
use support::probe::Probe;
use support::scenarios::{closed_but_not_stored, request_delete, start_client_call};
use support::{
    Backend, Log, approval, call, calling, check, client, digest, events, json as as_json, object,
    quiet, subscriptions, text, to_end, types, until, watched,
};

struct Pod {
    tailer: EventTailer,
    subscriptions: Subscriptions,
}

fn pod(store: &Arc<dyn Store>) -> Pod {
    let (tailer, subscriptions) = subscriptions(store);
    Pod {
        tailer,
        subscriptions,
    }
}

impl Pod {
    async fn subscribe(&self, log: &Log, at: Subscribe) -> Subscription {
        self.subscriptions.subscribe(&log.thread, at).await.unwrap()
    }
}

/// The snapshot a catch-up carries.
fn snapshot_of(frames: &[Frame]) -> Vec<ag_ui::Message> {
    frames
        .iter()
        .find_map(|frame| match &frame.known_event() {
            ag_ui::Event::MessagesSnapshot(snapshot) => Some(snapshot.messages.clone()),
            _ => None,
        })
        .expect("a MESSAGES_SNAPSHOT")
}

/// A person's message, then run r1 of `assistant` with a whole answer, stored.
async fn one_finished_run(log: &Log) {
    log.person("u1", "hi", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(&mut run, &text("m1", &["Hello", " there"])).await;
    log.step(
        &mut run,
        vec![Message::assistant("Hello there").id("m1")],
        vec![],
        &[],
    )
    .await;
    log.finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
        finish.state = Some(json!({ "a": 1 }));
        finish
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_idle_watch_cannot_hide_a_run_without_events() {
    use stonetread_core::{Author, RunFinish, RunStartWrite, StartOutcome};

    let log = Log::new();
    let key = log.request("silent", "assistant", None).await.run_ref();
    let (tailer, subscriptions) = subscriptions(&log.store);
    let _idle = subscriptions.watch(vec![log.thread.clone()]).await.unwrap();
    let start = RunStartWrite {
        lease_owner: "worker".into(),
        lease_duration: Duration::from_secs(60),
        run_started: vec![],
    };
    let StartOutcome::Started(run) = log.store.start_run(&key, start).await.unwrap() else {
        panic!("the silent run should start");
    };
    let mut stream = subscriptions
        .subscribe_run_text(&key, &Author::user("1"), None)
        .await
        .unwrap();
    let finish = RunFinish::new(RunStatus::Succeeded);
    assert!(
        log.store
            .finish_run(&key, run.fence(), finish, &|_| vec![])
            .await
            .unwrap()
            .is_applied()
    );
    // The first tick since admission sees exactly the original idle head.
    tailer.tick().await;
    let result = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .unwrap();
    assert_eq!(
        result.unwrap().unwrap(),
        stonetread_agui::RunTextEvent::Finished {
            status: RunStatus::Succeeded
        }
    );
}

async fn run_text_seeds_the_watch_from_one_requester_range(backend: Backend) {
    use stonetread_agui::RunTextEvent;
    use stonetread_core::{Author, RunRef};

    let log = backend.log().await;
    one_finished_run(&log).await;
    let probe = Probe::new(log.second.clone());
    let reader: Arc<dyn Store> = probe.clone();
    let (_, subscriptions) = subscriptions(&reader);
    let by = Author::user("1");
    let first = RunRef::new(&log.thread, "r1");
    let mut stream = subscriptions
        .subscribe_run_text(&first, &by, None)
        .await
        .unwrap();
    assert_eq!(probe.calls("run_event_range"), 1);
    assert_eq!(probe.calls("thread_heads"), 0);
    assert_eq!(probe.calls("run"), 0);
    let start = stream.next().await.unwrap().unwrap();
    assert!(matches!(start, RunTextEvent::Start { .. }));
    assert_eq!(probe.calls("thread_heads"), 1, "post-page deletion check");

    // The manual tailer has not polled again. A new subscription must still
    // use the second run's committed position, never the first watch's head.
    let mut second = log.start("r2", "assistant").await;
    let key = second.run.clone();
    log.emit(&mut second, &text("m2", &["fresh"])).await;
    probe.reset();
    let mut joined = subscriptions
        .subscribe_run_text(&key, &by, None)
        .await
        .unwrap();
    assert_eq!(probe.calls("run_event_range"), 1);
    assert_eq!(probe.calls("thread_heads"), 0);
    // A write just after registration is visible at the first page's deletion
    // check. Continue to that position without a tailer tick or second run read.
    log.emit(&mut second, &text("m3", &["newer"])).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        for expected in ["fresh", "newer"] {
            assert!(matches!(joined.next().await.unwrap().unwrap(), RunTextEvent::Start { .. }));
            assert!(matches!(joined.next().await.unwrap().unwrap(), RunTextEvent::Delta { delta, .. } if delta == expected));
            assert!(matches!(joined.next().await.unwrap().unwrap(), RunTextEvent::End { .. }));
        }
    }).await.unwrap();
    assert_eq!(probe.calls("run_event_range"), 1);
    assert_eq!(probe.calls("thread_heads"), 2);
    log.finish(second, RunStatus::Succeeded, vec![]).await;
    log.delete().await;
    assert_eq!(
        subscriptions
            .subscribe_run_text(&first, &by, start.cursor())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted,
    );
}

async fn run_text_stops_when_deleted_during_page_read(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let probe = Probe::new(log.second.clone());
    let reader: Arc<dyn Store> = probe.clone();
    let (_, subscriptions) = subscriptions(&reader);
    let mut stream = subscriptions
        .subscribe_run_text(
            &stonetread_core::RunRef::new(&log.thread, "r1"),
            &stonetread_core::Author::user("1"),
            None,
        )
        .await
        .unwrap();
    probe.hold_events(log.thread.clone());
    let reading = tokio::spawn(async move { stream.next().await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while probe.calls("events") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    log.delete().await;
    probe.release_events();
    assert_eq!(
        reading.await.unwrap().unwrap().unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    assert_eq!(probe.calls("thread_heads"), 1);
}

async fn b1_join_while_idle_is_four_events_from_the_store(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
    let catch_up = format!("catch-up t-1 {head}");
    assert_eq!(as_json(&frames[0].known_event())["runId"], catch_up);
    assert_eq!(
        as_json(&frames[2].known_event())["snapshot"],
        json!({ "a": 1 })
    );
    assert_eq!(
        as_json(&frames[3].known_event())["outcome"],
        json!({ "type": "success" })
    );
    assert_eq!(
        frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
        [None, None, None, Some(head)]
    );
    assert_eq!(
        digest(&snapshot_of(&frames)),
        digest(client(&[], &events(&watched(&log).await)).messages())
    );
    check(&[], &events(&frames), false);
    assert_eq!(quiet(&mut subscription).await.0, []);
    assert_eq!(pod.tailer.check_failures(), 0);
}

/// x waits for an approval of c1 (run r1 interrupted); y's run r2 fails afterwards.
async fn approval_open_then_a_failed_run(log: &Log) {
    log.person("u1", "delete /tmp/x", "user:1").await;
    let mut x = log.start("r1", "x").await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.emit(&mut x, &call("c1", "delete_file", "m1", &["{}"]))
        .await;
    log.step(&mut x, vec![message], vec![new], &[]).await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    let mut y = log.start("r2", "y").await;
    log.emit(
        &mut y,
        &[
            RunEvent::TextStarted {
                message: "m9".into(),
            },
            RunEvent::TextDelta {
                message: "m9".into(),
                delta: "Do".into(),
            },
        ],
    )
    .await;
    log.finish(y, RunStatus::Failed, vec![]).await;
}

async fn b2_join_while_idle_after_a_failed_run_carries_the_open_interrupts(backend: Backend) {
    let log = backend.log().await;
    approval_open_then_a_failed_run(&log).await;
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
    let outcome = &as_json(&frames[3].known_event())["outcome"];
    assert_eq!(outcome["type"], "interrupt");
    assert_eq!(outcome["interrupts"][0]["id"], "c1");
    assert_eq!(outcome["interrupts"][0]["reason"], "approval");
    check(&[], &events(&frames), false);
    assert_eq!(pod.tailer.check_failures(), 0);
}

async fn b3_join_while_idle_works_when_every_event_is_pruned(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let head = log.head().await;
    assert_eq!(log.prune().await, head);
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
    let ids: Vec<String> = snapshot_of(&frames)
        .iter()
        .map(|message| message.id().as_str().to_owned())
        .collect();
    assert_eq!(ids, ["u1", "m1"]);
    check(&[], &events(&frames), false);
}

async fn b4_join_on_a_thread_without_state_sends_an_empty_state(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "hi", "user:1").await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(
        as_json(&frames[2].known_event()),
        json!({ "type": "STATE_SNAPSHOT", "snapshot": {} })
    );
}

/// One case of b5: what is open at the head, the catch-up's types after the snapshots, and the
/// events that close it.
struct Open {
    name: &'static str,
    at_head: Vec<RunEvent>,
    restated: Vec<&'static str>,
    rest: Vec<RunEvent>,
}

async fn b5_join_while_running_restates_what_is_open(backend: Backend) {
    let cases = vec![
        Open {
            name: "reasoning",
            at_head: vec![
                RunEvent::ReasoningStarted {
                    message: "th1".into(),
                },
                RunEvent::ReasoningDelta {
                    message: "th1".into(),
                    delta: "hm".into(),
                },
            ],
            restated: vec![
                "REASONING_START",
                "REASONING_MESSAGE_START",
                "REASONING_MESSAGE_CONTENT",
            ],
            rest: vec![
                RunEvent::ReasoningDelta {
                    message: "th1".into(),
                    delta: "m".into(),
                },
                RunEvent::ReasoningFinished {
                    message: "th1".into(),
                    incomplete: false,
                },
            ],
        },
        Open {
            name: "text",
            at_head: vec![
                RunEvent::TextStarted {
                    message: "m1".into(),
                },
                RunEvent::TextDelta {
                    message: "m1".into(),
                    delta: "abc".into(),
                },
                RunEvent::TextDelta {
                    message: "m1".into(),
                    delta: "def".into(),
                },
            ],
            restated: vec!["TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT"],
            rest: vec![
                RunEvent::TextDelta {
                    message: "m1".into(),
                    delta: "ghi".into(),
                },
                RunEvent::TextFinished {
                    message: "m1".into(),
                    incomplete: false,
                },
            ],
        },
        Open {
            name: "tool call",
            at_head: {
                let mut open = text("m1", &["Looking."]);
                open.extend([
                    RunEvent::ToolCallStarted {
                        call: "c1".into(),
                        name: "search".into(),
                        parent: Some("m1".into()),
                    },
                    RunEvent::ToolCallArgs {
                        call: "c1".into(),
                        delta: r#"{"q":"#.into(),
                    },
                ]);
                open
            },
            restated: vec!["TOOL_CALL_START", "TOOL_CALL_ARGS"],
            rest: vec![
                RunEvent::ToolCallArgs {
                    call: "c1".into(),
                    delta: r#""x"}"#.into(),
                },
                RunEvent::ToolCallFinished { call: "c1".into() },
            ],
        },
        Open {
            name: "step",
            at_head: vec![RunEvent::StepStarted {
                name: "compaction".into(),
            }],
            restated: vec!["STEP_STARTED"],
            rest: vec![RunEvent::StepFinished {
                name: "compaction".into(),
            }],
        },
    ];
    for case in cases {
        let log = backend.log().await;
        log.person("u1", "go", "user:1").await;
        let mut run = log.start("r1", "assistant").await;
        log.emit(&mut run, &case.at_head).await;
        let pod = pod(&log.store);
        let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
        let mut frames = until(&mut joiner, log.head().await).await;
        let mut expected = vec!["RUN_STARTED", "MESSAGES_SNAPSHOT", "STATE_SNAPSHOT"];
        expected.extend(&case.restated);
        assert_eq!(types(&frames), expected, "{}", case.name);

        log.emit(&mut run, &case.rest).await;
        log.finish(run, RunStatus::Succeeded, vec![]).await;
        pod.tailer.tick().await;
        frames.extend(until(&mut joiner, log.head().await).await);
        check(&[], &events(&frames), false);
        let watcher = watched(&log).await;
        assert_eq!(
            digest(client(&[], &events(&frames)).messages()),
            digest(client(&[], &events(&watcher)).messages()),
            "{}",
            case.name
        );
        assert_eq!(pod.tailer.check_failures(), 0, "{}", case.name);
    }
}

/// The event limit alone would fit this run in a single read. A short byte-limited
/// page must not end the replay or duplicate the prefix when the subscriber joins.
#[tokio::test]
async fn join_reads_past_a_short_page_and_restates_the_open_text_once() {
    let log = Log::new();
    let mut run = log.start("r1", "assistant").await;
    let prefix = "x".repeat(1_100_000);
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m1".into(),
            },
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: prefix.clone(),
            },
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "end".into(),
            },
        ],
    )
    .await;
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let pod = pod(&store);
    let mut stream = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut stream, log.head().await).await;
    assert!(probe.calls("events") > 1);
    let text: String = frames
        .iter()
        .filter_map(|frame| match &frame.known_event() {
            ag_ui::Event::TextMessageContent(part) => Some(part.delta.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text.len(), prefix.len() + 3);
    assert!(text.starts_with(&prefix) && text.ends_with("end"));
    assert_eq!(pod.tailer.check_failures(), 0);
}

#[tokio::test]
async fn joining_preserves_input_between_assistant_steps() {
    let log = Log::new();
    log.person("u1", "first", "user:1").await;
    let mut run = log.start("r", "assistant").await;
    log.emit(&mut run, &text("a1", &["one"])).await;
    log.step(
        &mut run,
        vec![Message::assistant("one").id("a1")],
        vec![],
        &[],
    )
    .await;
    log.person("u2", "second", "user:1").await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "a2".into(),
            },
            RunEvent::TextDelta {
                message: "a2".into(),
                delta: "two".into(),
            },
        ],
    )
    .await;
    let pod = pod(&log.store);
    let mut sub = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut sub, log.head().await).await;
    let snapshot = snapshot_of(&frames);
    let ids: Vec<_> = snapshot.iter().map(|m| m.id().as_str()).collect();
    assert_eq!(ids, ["u1", "a1", "u2", "a2"]);
}

async fn b6_join_while_running_gives_the_finished_but_unstored_step(backend: Backend) {
    let log = backend.log().await;
    let mut run = closed_but_not_stored(&log).await;
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let mut frames = until(&mut joiner, log.head().await).await;
    let shown = digest(&snapshot_of(&frames));
    assert_eq!(shown["th2"], "reasoning:now search again");
    assert_eq!(
        shown["m7"], "assistant:Let me look again.|c7()",
        "the open call's arguments are restated"
    );
    assert_eq!(shown["plan-1"], r#"activity:{"steps":2}"#);
    assert_eq!(shown["plan-0"], r#"activity:{"steps":6}"#);
    let state = frames
        .iter()
        .find_map(|frame| match &frame.known_event() {
            ag_ui::Event::StateSnapshot(state) => Some(state.snapshot.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(state, json!({ "n": 2 }));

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
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    pod.tailer.tick().await;
    frames.extend(until(&mut joiner, log.head().await).await);
    check(&[], &events(&frames), false);
    let held = client(&[], &events(&frames));
    let watcher = client(&[], &events(&watched(&log).await));
    assert_eq!(digest(held.messages()), digest(watcher.messages()));
    assert_eq!(held.state(), watcher.state());
    assert_eq!(pod.tailer.check_failures(), 0);
}

async fn b7_join_reads_the_conversation_at_one_moment(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let before = log.clone();
    let after = log.clone();
    probe.before_conversation(Box::new(move || {
        async move {
            before.person("u-before", "first", "user:1").await;
        }
        .boxed()
    }));
    probe.after_conversation(Box::new(move || {
        async move {
            after.person("u-after", "second", "user:2").await;
        }
        .boxed()
    }));
    let pod = pod(&probed);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    // The position is the head the conversation read showed: before the second message.
    let position = log.head().await - 2;
    let mut frames = until(&mut joiner, position).await;
    let shown = digest(&snapshot_of(&frames));
    assert!(shown.contains_key("u-before"));
    assert!(!shown.contains_key("u-after"));
    pod.tailer.wake(&log.thread);
    pod.tailer.tick().await;
    frames.extend(until(&mut joiner, log.head().await).await);
    let held = digest(client(&[], &events(&frames)).messages());
    assert_eq!(held["u-before"], "user:first");
    assert_eq!(held["u-after"], "user:second");
    check(&[], &events(&frames), false);
    // Nothing doubled: only the message after the read comes live.
    let live_starts = frames
        .iter()
        .filter(|frame| frame.seq.is_some_and(|seq| seq > position))
        .filter(|frame| matches!(frame.known_event(), ag_ui::Event::RunStarted(_)))
        .count();
    assert_eq!(live_starts, 1);
}

async fn b8_join_keeps_a_message_written_just_before_its_read(backend: Backend) {
    let log = backend.log().await;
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
                delta: "abc".into(),
            },
        ],
    )
    .await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let writer = log.clone();
    probe.before_conversation(Box::new(move || {
        async move {
            writer.person("u9", "and tomorrow?", "user:2").await;
        }
        .boxed()
    }));
    let pod = pod(&probed);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut joiner, log.head().await).await;
    // It is in the snapshot once; its CUSTOM, before the position, is not sent.
    let snapshot = snapshot_of(&frames);
    assert_eq!(
        snapshot
            .iter()
            .filter(|message| message.id().as_str() == "u9")
            .count(),
        1
    );
    assert!(
        !frames
            .iter()
            .any(|frame| matches!(frame.known_event(), ag_ui::Event::Custom(_)))
    );
    check(&[], &events(&frames), true);
}

async fn b9_join_while_running_with_an_open_approval_starts_with_a_catch_up_run(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "delete /tmp/x", "user:1").await;
    let x = log.start("r1", "x").await;
    request_delete(&log, x, "m1", approval("c1", "delete_file")).await;
    let mut y = log.start("r2", "y").await;
    log.emit(
        &mut y,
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
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut joiner, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "RUN_FINISHED",
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT"
        ]
    );
    let catch_up = as_json(&frames[0].known_event());
    assert_eq!(catch_up["runId"], format!("catch-up t-1 {head}"));
    let finished = as_json(&frames[1].known_event());
    assert_eq!(finished["runId"], catch_up["runId"]);
    assert_eq!(finished["outcome"]["interrupts"][0]["id"], "c1");
    assert_eq!(as_json(&frames[2].known_event())["runId"], "r2");
    check(&[], &events(&frames), true);
    assert_eq!(pod.tailer.check_failures(), 0);
}

async fn b10_a_continuing_run_is_replayed_with_the_seed(backend: Backend) {
    let log = backend.log().await;
    let (_, mut run) = continued_after_an_answer(&log).await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m2".into(),
            },
            RunEvent::TextDelta {
                message: "m2".into(),
                delta: "Deleted".into(),
            },
        ],
    )
    .await;
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(
        types(&frames)[..3],
        ["RUN_STARTED", "MESSAGES_SNAPSHOT", "STATE_SNAPSHOT"]
    );
    assert_eq!(pod.tailer.check_failures(), 0, "replayed without UnknownId");
    check(&[], &events(&frames), true);
}

/// Run r1 posts a card (a question that does not wait) and finishes.
async fn card_posted(log: &Log) {
    log.person("u1", "plan my week", "user:1").await;
    let mut run = log.start("r1", "planner").await;
    log.emit(&mut run, &text("m1", &["Sure."])).await;
    log.step(
        &mut run,
        vec![Message::assistant("Sure.").id("m1")],
        vec![],
        &[],
    )
    .await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
}

async fn b11_an_open_card_rides_in_the_snapshot(backend: Backend) {
    let log = backend.log().await;
    card_posted(&log).await;
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let mut frames = until(&mut joiner, log.head().await).await;
    let card = snapshot_of(&frames)
        .into_iter()
        .find(|message| message.id().as_str() == "card-q2")
        .unwrap();
    let card = serde_json::to_value(&card).unwrap();
    assert_eq!(card["activityType"], "stonetread.question");
    assert_eq!(card["content"]["status"], "pending");
    assert_eq!(card["content"]["choices"], json!(["Mon", "Tue"]));

    let mut answer = Message::user("Tue").id("u2");
    answer.question_id = Some(QuestionId::from("q2"));
    log.person_message(answer, "user:1").await;
    pod.tailer.tick().await;
    frames.extend(until(&mut joiner, log.head().await).await);
    check(&[], &events(&frames), false);
    let held = client(&[], &events(&frames));
    let card = held.message(&"card-q2".into()).unwrap();
    let card = serde_json::to_value(card).unwrap();
    assert_eq!(card["content"]["status"], "answered", "replaced by id");
    assert_eq!(card["content"]["answeredBy"]["id"], "user:1");
    assert_eq!(
        digest(held.messages()),
        digest(client(&[], &events(&watched(&log).await)).messages())
    );
}

async fn b12_custom_news_as_the_last_event_is_not_restated(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "hi", "user:1").await;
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
    log.person("u9", "and tomorrow?", "user:2").await;
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT"
        ]
    );
    assert_eq!(digest(&snapshot_of(&frames))["u9"], "user:and tomorrow?");
}

/// r1 is interrupted on an approval of c1; the answer comes; r2 carries the step on and starts
/// with the result of r1's call.
async fn continued_after_an_answer(log: &Log) -> (u64, support::Running) {
    log.person("u1", "delete /tmp/x", "user:1").await;
    let x = log.start("r1", "assistant").await;
    request_delete(log, x, "m1", approval("c1", "delete_file")).await;
    let outcome = log.answer(vec![Answer::approve("c1")], "user:1").await;
    let n = log.head().await;
    let continuing = outcome.continued[0].run_id.clone();
    let mut run = log.start_queued(continuing.as_str(), "assistant").await;
    log.result(&mut run, "c1", "res-1", "deleted").await;
    (n, run)
}

async fn b13_after_n_between_runs_has_no_catch_up(backend: Backend) {
    let log = backend.log().await;
    let (n, run) = continued_after_an_answer(&log).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let history = {
        // What the client held at n: the conversation as stored before the continuing run.
        let mut held = log.conversation().await;
        held.retain(|message| message.id().as_str() != "res-1");
        held
    };
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames[0].seq, Some(n + 1));
    assert_eq!(types(&frames)[0], "RUN_STARTED");
    check(&history, &events(&frames), false);
}

async fn b14_after_n_at_a_runs_last_event_has_no_catch_up(backend: Backend) {
    let log = backend.log().await;
    approval_open_then_a_failed_run(&log).await;
    let n = log.head().await;
    assert_eq!(
        log.log().await.last().unwrap().1.event_type().as_str(),
        "RUN_ERROR"
    );
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
    assert!(
        quiet(&mut subscription).await.0.is_empty(),
        "nothing until the next event"
    );
    log.person("u2", "again", "user:1").await;
    pod.tailer.tick().await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames[0].seq, Some(n + 1));
    assert_eq!(types(&frames), ["RUN_STARTED", "RUN_FINISHED"]);
}

/// J5's run: open at n are a step, a reasoning block and message (first n), then a tool call
/// half way through its arguments (second n).
async fn j5_run(log: &Log) -> (u64, u64) {
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[
            RunEvent::StepStarted {
                name: "compaction".into(),
            },
            RunEvent::ReasoningStarted {
                message: "th1".into(),
            },
            RunEvent::ReasoningDelta {
                message: "th1".into(),
                delta: "hm".into(),
            },
        ],
    )
    .await;
    let first = log.head().await;
    let mut rest = vec![
        RunEvent::ReasoningDelta {
            message: "th1".into(),
            delta: "m".into(),
        },
        RunEvent::ReasoningFinished {
            message: "th1".into(),
            incomplete: false,
        },
        RunEvent::StepFinished {
            name: "compaction".into(),
        },
    ];
    rest.extend(text("m1", &["Looking."]));
    rest.extend([
        RunEvent::ToolCallStarted {
            call: "c1".into(),
            name: "search".into(),
            parent: Some("m1".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c1".into(),
            delta: r#"{"q":"#.into(),
        },
    ]);
    log.emit(&mut run, &rest).await;
    let second = log.head().await;
    log.emit(
        &mut run,
        &[
            RunEvent::ToolCallArgs {
                call: "c1".into(),
                delta: r#""x"}"#.into(),
            },
            RunEvent::ToolCallFinished { call: "c1".into() },
        ],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    (first, second)
}

async fn b15_after_n_mid_run_reopens_without_content(backend: Backend) {
    let log = backend.log().await;
    let (first, second) = j5_run(&log).await;
    let watcher = watched(&log).await;
    let reference = digest(client(&[], &events(&watcher)).messages());
    for (n, reopened) in [
        (
            first,
            vec![
                "RUN_STARTED",
                "STEP_STARTED",
                "REASONING_START",
                "REASONING_MESSAGE_START",
            ],
        ),
        (second, vec!["RUN_STARTED", "TOOL_CALL_START"]),
    ] {
        let pod = pod(&log.store);
        let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
        let frames = until(&mut subscription, log.head().await).await;
        let catch_up = frames
            .iter()
            .position(|frame| frame.seq == Some(n))
            .unwrap();
        assert_eq!(types(&frames[..=catch_up]), reopened, "n = {n}");
        // The client held the stream up to n; the new connection gives it the rest.
        let before: Vec<ag_ui::Event> = events(&watcher)
            .into_iter()
            .zip(&watcher)
            .filter(|(_, frame)| frame.seq.is_some_and(|seq| seq <= n))
            .map(|(event, _)| event)
            .collect();
        let all: Vec<ag_ui::Event> = before.iter().cloned().chain(events(&frames)).collect();
        assert_eq!(digest(client(&[], &all).messages()), reference, "n = {n}");
        let history = vec![ag_ui::Message::user("u1", "go")];
        check(&history, &events(&frames), false);
        assert_eq!(pod.tailer.check_failures(), 0);
    }
}

async fn b16_after_n_inside_a_wrapping_run_resends_its_run_started_without_the_echo(
    backend: Backend,
) {
    let log = backend.log().await;
    card_posted(&log).await;
    let n = log.head().await + 1;
    let mut answer = Message::user("Tue").id("u2");
    answer.question_id = Some(QuestionId::from("q2"));
    log.person_message(answer, "user:1").await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(
        types(&frames),
        ["RUN_STARTED", "ACTIVITY_SNAPSHOT", "RUN_FINISHED"]
    );
    assert_eq!(frames[0].seq, Some(n));
    assert!(as_json(&frames[0].known_event()).get("input").is_none());
    check(&log.conversation().await, &events(&frames), false);
}

async fn reconnect_finds_the_latest_wrapping_run_across_a_byte_limit(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "first", "user:1").await;
    let cursor = log.head().await + 1;
    // The new RUN_STARTED is bigger than the page budget. An ascending page starting
    // before it will only contain events of the preceding wrapping run.
    log.person("u2", &"x".repeat(1_100_000), "user:1").await;
    let current = log
        .store
        .events(&log.thread, cursor - 1, Some(cursor), 1)
        .await
        .unwrap();
    let run_id = &current[0].payload["runId"];
    let head = log.head().await;
    for prune_first_start in [false, true] {
        if prune_first_start {
            log.clock.advance(Duration::from_secs(1));
            let pruned = log
                .store
                .prune_events(&log.thread, Duration::ZERO, 1)
                .await
                .unwrap();
            assert_eq!(pruned.pruned_through, 1);
        }
        let pod = pod(&log.store);
        let mut stream = pod.subscribe(&log, Subscribe::after(cursor)).await;
        let frames = until(&mut stream, head).await;
        assert_eq!(types(&frames), ["RUN_STARTED", "RUN_FINISHED"]);
        assert_eq!(frames[0].seq, Some(cursor));
        assert_eq!(&as_json(&frames[0].known_event())["runId"], run_id);
        assert!(as_json(&frames[0].known_event()).get("input").is_none());
        assert_eq!(pod.tailer.check_failures(), 0);
    }
}

async fn b17_after_n_of_a_run_that_later_failed_replays_up_to_n(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m9".into(),
            },
            RunEvent::TextDelta {
                message: "m9".into(),
                delta: "Do".into(),
            },
        ],
    )
    .await;
    let n = log.head().await;
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m9".into(),
            delta: "ne".into(),
        }],
    )
    .await;
    log.finish(run, RunStatus::Failed, vec![]).await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "RUN_ERROR"
        ]
    );
    check(&[ag_ui::Message::user("u1", "go")], &events(&frames), false);
}

async fn b18_after_n_whose_run_lost_its_run_started_becomes_join(backend: Backend) {
    let log = backend.log().await;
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
                delta: "old".into(),
            },
        ],
    )
    .await;
    log.clock.advance(Duration::from_hours(25));
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m1".into(),
            delta: " tail".into(),
        }],
    )
    .await;
    let n = log.head().await;
    log.emit(
        &mut run,
        &[RunEvent::TextFinished {
            message: "m1".into(),
            incomplete: false,
        }],
    )
    .await;
    log.step(
        &mut run,
        vec![Message::assistant("old tail").id("m1")],
        vec![],
        &[],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let pruned = log.prune_older_than(Duration::from_hours(24)).await;
    assert!(
        pruned > 0 && pruned < n,
        "the run's head is pruned, its tail kept"
    );
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(n)).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ],
        "a join"
    );
    assert_eq!(frames.last().unwrap().seq, Some(head));
}

async fn b19_after_n_below_the_pruned_position_becomes_join(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    log.prune().await;
    log.person("u2", "again", "user:1").await;
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(1)).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
}

#[tokio::test]
async fn reconnect_joins_if_pruning_overtakes_its_first_read() {
    let log = Log::new();
    one_finished_run(&log).await;
    let head = log.head().await;
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let pod = pod(&store);
    probe.hold_events(log.thread.clone());
    let start = pod.subscribe(&log, Subscribe::after(head - 1));
    tokio::pin!(start);
    assert!(futures::poll!(start.as_mut()).is_pending());
    assert_eq!(probe.calls("events"), 1);
    assert_eq!(log.prune().await, head);
    probe.release_events();
    let mut stream = start.await;
    let frames = until(&mut stream, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
}

#[tokio::test]
async fn reconnect_at_the_head_sees_a_new_message_pruned_during_registration() {
    let log = Log::new();
    one_finished_run(&log).await;
    let head = log.head().await;
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let pod = pod(&store);
    probe.hold_events(log.thread.clone());
    let start = pod.subscribe(&log, Subscribe::after(head));
    tokio::pin!(start);
    assert!(futures::poll!(start.as_mut()).is_pending());
    assert_eq!(probe.calls("events"), 1);
    log.person("u2", "again", "user:1").await;
    let pruned = log.prune().await;
    assert!(pruned > head);
    probe.release_events();
    let mut stream = start.await;
    assert_eq!(probe.calls("conversation"), 1);
    let frames = until(&mut stream, pruned).await;
    assert_eq!(digest(&snapshot_of(&frames))["u2"], "user:again");
    check(&[], &events(&frames), false);
}

async fn join_recovers_when_the_running_run_finishes_and_is_pruned(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "hello", "user:1").await;
    let run = log.start("r1", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let other = log.clone();
    probe.after_conversation(Box::new(move || {
        async move {
            other.finish(run, RunStatus::Succeeded, vec![]).await;
            other.person("u2", "again", "user:1").await;
            assert_eq!(other.prune().await, other.head().await);
        }
        .boxed()
    }));
    let pod = pod(&store);
    let mut stream = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut stream, log.head().await).await;
    assert_eq!(digest(&snapshot_of(&frames))["u2"], "user:again");
    check(&[], &events(&frames), false);
}

async fn b20_after_n_beyond_the_head_becomes_join(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let head = log.head().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::after(head + 10)).await;
    let frames = until(&mut subscription, head).await;
    assert_eq!(
        types(&frames),
        [
            "RUN_STARTED",
            "MESSAGES_SNAPSHOT",
            "STATE_SNAPSHOT",
            "RUN_FINISHED"
        ]
    );
}

async fn b21_beginning_skips_to_the_first_kept_run_started(backend: Backend) {
    // P = 0: from event 1.
    let log = backend.log().await;
    one_finished_run(&log).await;
    let pod0 = pod(&log.store);
    let mut subscription = pod0.subscribe(&log, Subscribe::beginning()).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames[0].seq, Some(1));

    // P at a run boundary: from P + 1.
    let log = backend.log().await;
    one_finished_run(&log).await;
    let pruned = log.prune().await;
    log.person("u2", "again", "user:1").await;
    let pod1 = pod(&log.store);
    let mut subscription = pod1.subscribe(&log, Subscribe::beginning()).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames[0].seq, Some(pruned + 1));
    check(&[], &events(&frames), false);

    // P inside a run: from the next RUN_STARTED after P.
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
    log.clock.advance(Duration::from_hours(25));
    log.emit(
        &mut run,
        &[
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "tail".into(),
            },
            RunEvent::TextFinished {
                message: "m1".into(),
                incomplete: false,
            },
        ],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let pruned = log.prune_older_than(Duration::from_hours(24)).await;
    let next = log.head().await + 1;
    log.person("u2", "again", "user:1").await;
    let pod2 = pod(&log.store);
    let mut subscription = pod2.subscribe(&log, Subscribe::beginning()).await;
    let frames = until(&mut subscription, log.head().await).await;
    assert!(pruned + 1 < next);
    assert_eq!(frames[0].seq, Some(next));
    assert_eq!(types(&frames), ["RUN_STARTED", "RUN_FINISHED"]);
    check(&[], &events(&frames), false);
}

async fn b22_a_subscription_to_an_unknown_thread_waits_for_its_first_event(backend: Backend) {
    let log = backend.log().await;
    let pod = pod(&log.store);
    let mut subscription = pod.subscribe(&log, Subscribe::beginning()).await;
    assert_eq!(quiet(&mut subscription).await.0, []);
    log.request("r1", "assistant", Some(("u1", "hello"))).await;
    pod.tailer.tick().await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames[0].seq, Some(1));
    let started = as_json(&frames[0].known_event());
    assert_eq!(started["type"], "RUN_STARTED");
    assert_eq!(started["input"]["messages"][0]["id"], "u1");
}

async fn b30_a_deleted_thread_cannot_be_subscribed(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    log.store
        .archive_thread(&log.thread, &|_: &stonetread_core::ThreadMoment| Vec::new())
        .await
        .unwrap();
    let pod = pod(&log.store);
    let mut archived = pod.subscribe(&log, Subscribe::join()).await;
    until(&mut archived, log.head().await).await;
    log.delete().await;
    let error = pod
        .subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    let error = stonetread_agui::snapshot(log.store.as_ref(), &log.thread)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
}

/// b31, as amended by the closing ruling: each open subscription says why it
/// closes, then ends; a later `subscribe` is `SHUT_DOWN`.
async fn b31_close_ends_every_subscription_and_later_ones_at_once(backend: Backend) {
    let log = backend.log().await;
    one_finished_run(&log).await;
    let pod = pod(&log.store);
    let mut first = pod.subscribe(&log, Subscribe::join()).await;
    let mut second = pod.subscribe(&log, Subscribe::beginning()).await;
    until(&mut first, log.head().await).await;
    until(&mut second, log.head().await).await;
    pod.subscriptions.close();
    for subscription in [&mut first, &mut second] {
        let closing = to_end(subscription).await;
        assert_eq!(
            types(&closing),
            ["RUN_STARTED", "CUSTOM", "RUN_FINISHED"],
            "between runs: a closing run"
        );
        assert_eq!(
            as_json(&closing[1].known_event())["value"]["reason"],
            "shutdown"
        );
    }
    let error = pod
        .subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
}

async fn b32_a_catch_up_is_checked_once_when_built(backend: Backend) {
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
    // A writer bug: content for a message that never started.
    let broken = log.drafts(
        &run,
        &[RunEvent::TextDelta {
            message: "nowhere".into(),
            delta: "x".into(),
        }],
    );
    log.emit_drafts(&mut run, broken).await;
    let captured = support::capture_errors();
    let pod = pod(&log.store);
    let mut joiner = pod.subscribe(&log, Subscribe::join()).await;
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(
        types(&frames)[0],
        "RUN_STARTED",
        "the catch-up is still sent"
    );
    assert_eq!(pod.tailer.check_failures(), 1);
    let errors = captured.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("thread=t-1"), "{errors:?}");
}

async fn b40_until_idle_ends_when_the_thread_waits_for_a_client_tool(backend: Backend) {
    let log = backend.log().await;
    let (run, question) = start_client_call(&log).await;
    let (_tailer, subscriptions) = support::fast_subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join().until_idle())
        .await
        .unwrap();
    log.finish(run, RunStatus::Succeeded, vec![question]).await;
    let frames = support::to_end(&mut subscription).await;
    assert_eq!(types(&frames).last(), Some(&"RUN_FINISHED"));
    assert!(!types(&frames).contains(&"TOOL_CALL_RESULT"));
    assert_eq!(frames.last().unwrap().seq, Some(log.head().await));
}

/// Screens join one after another while a second connection writes: a run streams text,
/// patches an activity (a non-idempotent `add /items/-`), changes the state, and people answer
/// cards an earlier run posted. Each joiner, once it has read up to the final head, holds what the
/// store holds under a concurrent writer.
async fn b42_joins_under_a_concurrent_writer_end_with_the_store(backend: Backend) {
    let log = backend.log().await;
    log.person("u0", "plan", "user:1").await;
    let mut r0 = log.start("r0", "planner").await;
    for n in 0..5 {
        log.post_card(&mut r0, &format!("q{n}"), "Which day?", &["Mon", "Tue"])
            .await;
    }
    log.finish(r0, RunStatus::Succeeded, vec![]).await;
    let (tailer, subscriptions) = support::fast_subscriptions(&log.store);
    // The writer: another pod, on the second handle, with r1 running before any screen joins.
    let writer = log.on(Arc::clone(&log.second));
    let mut run = writer.start("r1", "assistant").await;
    let writing = tokio::spawn(async move {
        writer
            .emit(
                &mut run,
                &[
                    RunEvent::TextStarted {
                        message: "m1".into(),
                    },
                    RunEvent::Activity {
                        message: "plan-1".into(),
                        kind: "plan".into(),
                        content: object(json!({ "items": [] })),
                    },
                ],
            )
            .await;
        let mut text = String::new();
        for n in 0..40_u64 {
            let delta = format!("{n} ");
            text.push_str(&delta);
            writer
                .emit(
                    &mut run,
                    &[RunEvent::TextDelta {
                        message: "m1".into(),
                        delta,
                    }],
                )
                .await;
            if n % 4 == 0 {
                let previous = n.checked_sub(4).map(|before| json!({ "n": before }));
                writer
                    .emit(
                        &mut run,
                        &[
                            RunEvent::ActivityPatch {
                                message: "plan-1".into(),
                                kind: "plan".into(),
                                patch: vec![json!({ "op": "add", "path": "/items/-", "value": n })],
                            },
                            RunEvent::State {
                                state: json!({ "n": n }),
                                previous,
                            },
                        ],
                    )
                    .await;
            }
            if n % 8 == 0 {
                let mut answer = Message::user("Tue").id(format!("a{n}"));
                answer.question_id = Some(QuestionId::from(format!("q{}", n / 8)));
                writer.person_message(answer, "user:2").await;
            }
            // Paced, so that screens join at many points of the run.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        writer
            .emit(
                &mut run,
                &[RunEvent::TextFinished {
                    message: "m1".into(),
                    incomplete: false,
                }],
            )
            .await;
        // The step stores the activity message as it stands, as the engine does.
        let items: Vec<u64> = (0..40).step_by(4).collect();
        writer
            .step(
                &mut run,
                vec![
                    Message::assistant(text).id("m1"),
                    Message::activity("plan", object(json!({ "items": items }))).id("plan-1"),
                ],
                vec![],
                &[],
            )
            .await;
        writer
            .finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
                finish.state = Some(json!({ "n": 36 }));
                finish.activities = vec![("plan-1".into(), object(json!({ "items": items })))];
                finish
            })
            .await;
    });
    let mut joiners = Vec::new();
    while !writing.is_finished() {
        joiners.push(
            subscriptions
                .subscribe(&log.thread, Subscribe::join())
                .await
                .unwrap(),
        );
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    writing.await.unwrap();
    assert!(joiners.len() > 2, "screens joined while the writer wrote");
    let head = log.head().await;
    let stored = log.conversation().await;
    let state = log.store.thread(&log.thread).await.unwrap().unwrap().state;
    for mut joiner in joiners {
        let frames = until(&mut joiner, head).await;
        check(&[], &events(&frames), false);
        let screen = client(&[], &events(&frames));
        assert_eq!(digest(screen.messages()), digest(&stored));
        assert_eq!(Some(screen.state().clone()), state);
    }
    assert_eq!(tailer.check_failures(), 0);
}

on_both_stores!(
    run_text_seeds_the_watch_from_one_requester_range,
    run_text_stops_when_deleted_during_page_read,
    b42_joins_under_a_concurrent_writer_end_with_the_store,
    b1_join_while_idle_is_four_events_from_the_store,
    b2_join_while_idle_after_a_failed_run_carries_the_open_interrupts,
    b3_join_while_idle_works_when_every_event_is_pruned,
    b4_join_on_a_thread_without_state_sends_an_empty_state,
    b5_join_while_running_restates_what_is_open,
    b6_join_while_running_gives_the_finished_but_unstored_step,
    b7_join_reads_the_conversation_at_one_moment,
    b8_join_keeps_a_message_written_just_before_its_read,
    b9_join_while_running_with_an_open_approval_starts_with_a_catch_up_run,
    b10_a_continuing_run_is_replayed_with_the_seed,
    b11_an_open_card_rides_in_the_snapshot,
    b12_custom_news_as_the_last_event_is_not_restated,
    b13_after_n_between_runs_has_no_catch_up,
    b14_after_n_at_a_runs_last_event_has_no_catch_up,
    b15_after_n_mid_run_reopens_without_content,
    b16_after_n_inside_a_wrapping_run_resends_its_run_started_without_the_echo,
    reconnect_finds_the_latest_wrapping_run_across_a_byte_limit,
    b17_after_n_of_a_run_that_later_failed_replays_up_to_n,
    b18_after_n_whose_run_lost_its_run_started_becomes_join,
    b19_after_n_below_the_pruned_position_becomes_join,
    join_recovers_when_the_running_run_finishes_and_is_pruned,
    b20_after_n_beyond_the_head_becomes_join,
    b21_beginning_skips_to_the_first_kept_run_started,
    b22_a_subscription_to_an_unknown_thread_waits_for_its_first_event,
    b30_a_deleted_thread_cannot_be_subscribed,
    b31_close_ends_every_subscription_and_later_ones_at_once,
    b32_a_catch_up_is_checked_once_when_built,
    b40_until_idle_ends_when_the_thread_waits_for_a_client_tool,
);
