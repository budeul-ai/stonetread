//! Group A: what the standard client requires, one row of output.md's table each,
//! on logs written by hand. (a3 and a12 need the engine: part 2. a11 is in `sse.rs`.)
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use serde_json::{Value, json};
use stonetread_core::{Answer, Message, QuestionId, Role, RunEvent, RunStatus, RunsOn, Subscribe};
use support::{
    Backend, Log, approval, call, calling, check, client, digest, events, json as as_json,
    reasoning, subscriptions, text, types, until,
};

/// Every stored event of the thread, from the beginning, as a subscriber gets them.
async fn whole_log(log: &Log) -> Vec<ag_ui::Event> {
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    events(&until(&mut subscription, log.head().await).await)
}

/// Whether each event outside a run is `RUN_STARTED` or `RUN_ERROR`.
fn only_run_starts_between_runs(log: &[ag_ui::Event]) -> bool {
    let mut inside = false;
    for event in log {
        match event {
            ag_ui::Event::RunStarted(_) => inside = true,
            ag_ui::Event::RunFinished(_) | ag_ui::Event::RunError(_) => inside = false,
            _ if !inside => return false,
            _ => {}
        }
    }
    true
}

async fn a1_every_start_begins_with_run_started(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut done = log.start("r0", "assistant").await;
    log.emit(&mut done, &text("m0", &["done"])).await;
    log.finish(done, RunStatus::Succeeded, vec![]).await;
    let between = log.head().await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let first = |frames: Vec<stonetread_agui::Frame>| types(&frames)[0];

    let mut idle = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    assert_eq!(
        first(until(&mut idle, between).await),
        "RUN_STARTED",
        "join, idle"
    );

    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m1".into(),
            },
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "a".into(),
            },
        ],
    )
    .await;
    let mid = log.head().await;
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m1".into(),
            delta: "b".into(),
        }],
    )
    .await;
    let head = log.head().await;
    // The thread is followed since the first join: the tailer reads the run's events.
    tailer.tick().await;
    for (name, at, seq) in [
        ("join, text open", Subscribe::join(), head),
        ("after(n) mid-run", Subscribe::after(mid), head),
        ("after(n) between runs", Subscribe::after(between), head),
        ("beginning", Subscribe::beginning(), head),
    ] {
        let mut subscription = subscriptions.subscribe(&log.thread, at).await.unwrap();
        assert_eq!(
            first(until(&mut subscription, seq).await),
            "RUN_STARTED",
            "{name}"
        );
    }
}

async fn a2_nothing_but_run_started_or_run_error_between_runs(backend: Backend) {
    let log = backend.log().await;
    // A person's message with no run.
    log.person("u1", "delete /tmp/x and plan my week", "user:1")
        .await;
    let mut x = log.start("r1", "x").await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "delete_file", "m1", &["{}"]),
    )
    .await;
    log.post_card(&mut x, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    // An answer, an expiry and a stop, each with no run.
    log.answer(vec![Answer::approve("c1")], "user:1").await;
    log.expire("q2").await;
    let mut y = log.start("r3", "y").await;
    let (message, new) = calling("m3", "", "c3", "send_mail", "{}", RunsOn::Server);
    log.step(
        &mut y,
        vec![message],
        vec![new],
        &call("c3", "send_mail", "m3", &["{}"]),
    )
    .await;
    log.finish(y, RunStatus::Interrupted, vec![approval("c3", "send_mail")])
        .await;
    log.cancel_thread().await;
    // Then a run, and news during it.
    let mut z = log.start("r4", "z").await;
    log.emit(&mut z, &text("m4", &["working"])).await;
    log.person("u9", "and tomorrow?", "user:2").await;
    log.finish(z, RunStatus::Succeeded, vec![]).await;

    let whole = whole_log(&log).await;
    assert!(
        only_run_starts_between_runs(&whole),
        "{:?}",
        support::event_types(&whole)
    );
    let news_inside_r4 = whole.iter().skip_while(|event| !matches!(event, ag_ui::Event::RunStarted(started) if started.run_id.as_str() == "r4"));
    assert!(
        news_inside_r4.take_while(|event| !matches!(event, ag_ui::Event::RunFinished(_))).any(|event| matches!(event, ag_ui::Event::Custom(custom) if custom.name == "stonetread.message")),
        "the person's message during r4 is a CUSTOM inside it"
    );
    // One verifier over the whole thread log, from its first event.
    check(&[], &whole, false);
}

async fn hello_world(log: &Log) -> (u64, support::Running) {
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
    log.emit(
        &mut run,
        &[RunEvent::TextDelta {
            message: "m1".into(),
            delta: "lo ".into(),
        }],
    )
    .await;
    let n = log.head().await;
    (n, run)
}

async fn a4_after_n_mid_message_sends_no_text_twice(backend: Backend) {
    let log = backend.log().await;
    let (n, mut run) = hello_world(&log).await;
    log.emit(
        &mut run,
        &[
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "wor".into(),
            },
            RunEvent::TextDelta {
                message: "m1".into(),
                delta: "ld".into(),
            },
            RunEvent::TextFinished {
                message: "m1".into(),
                incomplete: false,
            },
        ],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut watcher = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let seen = until(&mut watcher, log.head().await).await;
    let mut subscriber = subscriptions
        .subscribe(&log.thread, Subscribe::after(n))
        .await
        .unwrap();
    let frames = until(&mut subscriber, log.head().await).await;
    let catch_up = frames
        .iter()
        .position(|frame| frame.seq == Some(n))
        .unwrap();
    assert_eq!(
        types(&frames[..=catch_up]),
        ["RUN_STARTED", "TEXT_MESSAGE_START"]
    );
    let held: Vec<ag_ui::Event> = seen
        .iter()
        .filter(|frame| frame.seq.is_some_and(|seq| seq <= n))
        .map(|frame| frame.known_event().clone())
        .chain(events(&frames))
        .collect();
    assert_eq!(client(&[], &held).text_of("m1"), Some("Hello world"));
}

async fn a4_join_mid_message_sends_the_text_so_far_once(backend: Backend) {
    let log = backend.log().await;
    let (_, mut run) = hello_world(&log).await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let mut frames = until(&mut joiner, log.head().await).await;
    let contents: Vec<Value> = frames
        .iter()
        .filter(|frame| frame.known_event().event_type().as_str() == "TEXT_MESSAGE_CONTENT")
        .map(|frame| as_json(&frame.known_event())["delta"].clone())
        .collect();
    assert_eq!(contents, [json!("Hello ")]);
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
    tailer.tick().await;
    frames.extend(until(&mut joiner, log.head().await).await);
    let held = client(&[], &events(&frames));
    assert_eq!(held.text_of("m1"), Some("Hello world"));
    assert_eq!(
        digest(held.messages()),
        digest(client(&[], &whole_log(&log).await).messages())
    );
}

async fn a5_the_snapshot_holds_every_visible_message_with_its_message_seq(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "find x", "user:1").await;
    let mut hidden = Message::user("context for one agent").id("h1");
    hidden.visible = false;
    log.person_message(hidden, "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    let (message, new) = calling(
        "m1",
        "Searching.",
        "c1",
        "search",
        r#"{"q":"x"}"#,
        RunsOn::Server,
    );
    log.step(
        &mut run,
        vec![Message::reasoning("think").id("th1"), message],
        vec![new],
        &[],
    )
    .await;
    log.result(&mut run, "c1", "res-1", "3 results").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon"]).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    let ag_ui::Event::MessagesSnapshot(snapshot) = &frames[1].known_event() else {
        panic!()
    };
    let shown: Vec<(String, String, Value, Value)> = snapshot
        .messages
        .iter()
        .map(|message| {
            let json = serde_json::to_value(message).unwrap();
            (
                json["id"].as_str().unwrap().to_owned(),
                json["role"].as_str().unwrap().to_owned(),
                json["metadata"]["stonetread"]["messageSeq"].clone(),
                json["metadata"]["stonetread"]["author"].clone(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("u1".into(), "user".into(), json!(1), json!("user:1")),
            (
                "th1".into(),
                "reasoning".into(),
                json!(3),
                json!("assistant")
            ),
            (
                "m1".into(),
                "assistant".into(),
                json!(4),
                json!("assistant")
            ),
            ("res-1".into(), "tool".into(), json!(5), json!("assistant")),
            (
                "card-q2".into(),
                "activity".into(),
                json!(6),
                json!("assistant")
            ),
        ]
    );
}

/// x waits on an approval of c1.
async fn x_waits(log: &Log, call_id: &str, agent: &str, run_id: &str) {
    let mut x = log.start(run_id, agent).await;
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
        &mut x,
        vec![message],
        vec![new],
        &call(call_id, "delete_file", &message_id, &["{}"]),
    )
    .await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval(call_id, "delete_file")],
    )
    .await;
}

fn interrupt_ids(event: &ag_ui::Event) -> Vec<String> {
    let json = as_json(event);
    json["outcome"]["interrupts"]
        .as_array()
        .map_or_default(|interrupts| {
            interrupts
                .iter()
                .map(|i| i["id"].as_str().unwrap().to_owned())
                .collect()
        })
}

async fn a6_every_run_finished_carries_the_open_interrupts(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "delete /tmp/x", "user:1").await;
    x_waits(&log, "c1", "x", "r1").await;
    log.person("u2", "still there?", "user:2").await;
    let mut y = log.start("r2", "y").await;
    log.emit(&mut y, &text("m2", &["y here"])).await;
    log.finish(y, RunStatus::Succeeded, vec![]).await;
    let whole = whole_log(&log).await;
    let finishes: Vec<Vec<String>> = whole
        .iter()
        .filter(|event| matches!(event, ag_ui::Event::RunFinished(_)))
        .map(interrupt_ids)
        .collect();
    assert_eq!(
        finishes,
        [
            vec![],
            vec!["c1".to_owned()],
            vec!["c1".to_owned()],
            vec!["c1".to_owned()]
        ]
    );
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut joiner = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    let frames = until(&mut joiner, log.head().await).await;
    assert_eq!(interrupt_ids(&frames[3].known_event()), ["c1"]);
}

async fn a7_an_answer_to_one_of_two_interrupts_keeps_the_other_on_the_wire(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "both", "user:1").await;
    x_waits(&log, "c1", "x", "r1").await;
    x_waits(&log, "c2", "y", "r2").await;
    let before = log.head().await;
    log.answer(vec![Answer::approve("c1")], "user:1").await;
    let whole = whole_log(&log).await;
    let wrapping = &whole[usize::try_from(before).unwrap()..];
    assert_eq!(
        support::event_types(wrapping),
        ["RUN_STARTED", "RUN_FINISHED"]
    );
    assert_eq!(interrupt_ids(&wrapping[1]), ["c2"]);
}

async fn a8_only_success_interrupt_and_cancelled_go_out(backend: Backend) {
    let log = backend.log().await;
    let mut outcomes = Vec::new();
    for (run_id, status) in [
        ("r1", RunStatus::Succeeded),
        ("r2", RunStatus::Cancelled),
        ("r3", RunStatus::Failed),
    ] {
        let run = log.start(run_id, "assistant").await;
        let drafts = log.finish(run, status, vec![]).await;
        outcomes.push(drafts[0].payload.clone());
    }
    let mut x = log.start("r4", "assistant").await;
    let (message, new) = calling("m4", "", "c4", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c4", "delete_file", "m4", &["{}"]),
    )
    .await;
    outcomes.push(
        log.finish(
            x,
            RunStatus::Interrupted,
            vec![approval("c4", "delete_file")],
        )
        .await[0]
            .payload
            .clone(),
    );
    assert_eq!(outcomes[0]["outcome"], json!({ "type": "success" }));
    assert_eq!(outcomes[1]["outcome"], json!({ "type": "cancelled" }));
    assert_eq!(
        outcomes[2],
        json!({ "type": "RUN_ERROR", "message": "the run took too many steps", "code": "TOO_MANY_STEPS" })
    );
    assert_eq!(outcomes[3]["outcome"]["type"], "interrupt");
    check(&[], &whole_log(&log).await, false);
}

/// Every key of a JSON value named `key`, anywhere inside it.
fn keys_named(value: &Value, key: &str, found: &mut Vec<Value>) {
    match value {
        Value::Object(object) => {
            for (name, inner) in object {
                if name == key {
                    found.push(inner.clone());
                }
                keys_named(inner, key, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys_named(item, key, found)),
        _ => {}
    }
}

async fn a9_extra_data_is_only_in_metadata_and_never_null(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    for (id, role) in [("s1", Role::System), ("d1", Role::Developer)] {
        let mut message = Message::user("instruction").id(id);
        message.role = role;
        log.person_message(message, "user:1").await;
    }
    let mut run = log.start("r1", "assistant").await;
    let mut all = vec![
        RunEvent::StepStarted {
            name: "compaction".into(),
        },
        RunEvent::StepFinished {
            name: "compaction".into(),
        },
    ];
    all.extend(reasoning("th1", &["hm"]));
    all.extend(text("m1", &["Looking."]));
    all.extend(call("c1", "search", "m1", &["{}"]));
    all.extend([
        RunEvent::ToolResult {
            message: "res-1".into(),
            call: "c1".into(),
            content: "ok".into(),
            allowed_by: None,
            approved_by: None,
        },
        RunEvent::State {
            state: json!({ "a": 1 }),
            previous: None,
        },
        RunEvent::Activity {
            message: "plan-1".into(),
            kind: "plan".into(),
            content: json!({ "n": 1 }).as_object().unwrap().clone(),
        },
        RunEvent::ActivityPatch {
            message: "plan-1".into(),
            kind: "plan".into(),
            patch: vec![json!({ "op": "replace", "path": "/n", "value": 2 })],
        },
        RunEvent::Custom {
            name: "progress".into(),
            value: json!(1),
        },
    ]);
    log.emit(&mut run, &all).await;
    let (message, new) = calling("m1", "Looking.", "c1", "search", "{}", RunsOn::Server);
    log.step(
        &mut run,
        vec![
            Message::reasoning("hm").id("th1"),
            message,
            Message::activity("plan", json!({ "n": 2 }).as_object().unwrap().clone()).id("plan-1"),
        ],
        vec![new],
        &[],
    )
    .await;
    log.result(&mut run, "c1", "res-2", "ok").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon"]).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;

    let stored = log
        .store
        .events(&log.thread, 0, None, 10_000)
        .await
        .unwrap();
    for event in &stored {
        let decoded: ag_ui::Event = serde_json::from_value(event.payload.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&decoded).unwrap(),
            event.payload,
            "nothing outside the schema"
        );
        let mut metadata = Vec::new();
        keys_named(&event.payload, "metadata", &mut metadata);
        assert!(metadata.iter().all(Value::is_object), "{}", event.payload);
        let mut authors = Vec::new();
        keys_named(&event.payload, "author", &mut authors);
        let mut marks = Vec::new();
        keys_named(&event.payload, "stonetread", &mut marks);
        let marked = marks
            .iter()
            .filter(|marks| marks.get("author").is_some())
            .count();
        assert_eq!(
            authors.len(),
            marked,
            "an author only in metadata.stonetread: {}",
            event.payload
        );
    }
    let snapshot = serde_json::to_value(
        stonetread_agui::snapshot(log.store.as_ref(), &log.thread)
            .await
            .unwrap(),
    )
    .unwrap();
    let roles: Vec<&str> = snapshot["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    for role in [
        "user",
        "system",
        "developer",
        "reasoning",
        "assistant",
        "activity",
        "tool",
    ] {
        assert!(roles.contains(&role), "{role} in {roles:?}");
    }
    for message in snapshot["messages"].as_array().unwrap() {
        let decoded: ag_ui::Message = serde_json::from_value(message.clone()).unwrap();
        assert_eq!(&serde_json::to_value(&decoded).unwrap(), message);
        assert!(message["metadata"].is_object());
    }
}

async fn a10_metadata_stonetread_is_sent_whole(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon"]).await;
    // A message cut short, stored incomplete, closed with `incomplete` on its END.
    log.emit(
        &mut run,
        &[
            RunEvent::TextStarted {
                message: "m7".into(),
            },
            RunEvent::TextDelta {
                message: "m7".into(),
                delta: "hello wor".into(),
            },
        ],
    )
    .await;
    let mut cut = Message::assistant("hello wor").id("m7");
    cut.incomplete = true;
    log.step(
        &mut run,
        vec![cut],
        vec![],
        &[RunEvent::TextFinished {
            message: "m7".into(),
            incomplete: true,
        }],
    )
    .await;
    // A person's answer to the card, during the run.
    let mut answer = Message::user("Mon").id("u2");
    answer.question_id = Some(QuestionId::from("q2"));
    log.person_message(answer, "user:2").await;
    let whole = whole_log(&log).await;
    let news = whole
        .iter()
        .find_map(|event| match event {
            ag_ui::Event::Custom(custom) if custom.name == "stonetread.message" => {
                Some(custom.value.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        news["metadata"]["stonetread"],
        json!({ "author": "user:2", "messageSeq": 4, "questionId": "q2" })
    );
    let watcher = client(&[], &whole);
    let m7 = serde_json::to_value(watcher.message(&"m7".into()).unwrap()).unwrap();
    assert_eq!(
        m7["metadata"]["stonetread"],
        json!({ "author": "assistant", "incomplete": true })
    );

    let snapshot = serde_json::to_value(
        stonetread_agui::snapshot(log.store.as_ref(), &log.thread)
            .await
            .unwrap(),
    )
    .unwrap();
    let by_id = |id: &str| {
        snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()["metadata"]["stonetread"]
            .clone()
    };
    assert_eq!(by_id("u1"), json!({ "author": "user:1", "messageSeq": 1 }));
    assert_eq!(
        by_id("m7"),
        json!({ "author": "assistant", "messageSeq": 3, "incomplete": true })
    );
    assert_eq!(
        by_id("u2"),
        json!({ "author": "user:2", "messageSeq": 4, "questionId": "q2" })
    );
}

on_both_stores!(
    a1_every_start_begins_with_run_started,
    a2_nothing_but_run_started_or_run_error_between_runs,
    a4_after_n_mid_message_sends_no_text_twice,
    a4_join_mid_message_sends_the_text_so_far_once,
    a5_the_snapshot_holds_every_visible_message_with_its_message_seq,
    a6_every_run_finished_carries_the_open_interrupts,
    a7_an_answer_to_one_of_two_interrupts_keeps_the_other_on_the_wire,
    a8_only_success_interrupt_and_cancelled_go_out,
    a9_extra_data_is_only_in_metadata_and_never_null,
    a10_metadata_stonetread_is_sent_whole,
);
