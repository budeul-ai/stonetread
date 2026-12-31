//! Sub-agents on the wire (subagents.md "AG-UI"), against the real engine: the parked run
//! announces the sub-agent and suspends it before its `RUN_FINISHED`; the run that carries the
//! parent on announces it again under the same id, ends it, and gives the call's result. A
//! stream that waits for the thread to be idle stays open while the sub-agent works.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::time::Duration;

use futures::TryStreamExt;
use serde_json::{Value, json};
use stonetread_agui::{EventTailer, Frame, Subscription, decode, read_request};
use stonetread_core::{
    Agent, Author, ErrorCode, ExecutionScope, Message, ModelError, Outcome, RunRef, RunRequest,
    RunStatus, Subagent, Subscribe, ToolCallId, ToolCallQuery,
};
use stonetread_engine::RunHandle;
use stonetread_model_provider::scripted::{Pause, Reply};
use support::engines::{Engines, Model, Setup};
use support::{Backend, check, client, digest, events, json as as_json, to_end};

fn thread(id: &str) -> ExecutionScope {
    ExecutionScope::from(id)
}

fn lead() -> Agent {
    Agent::builder("lead")
        .name("Lead")
        .model("scripted:lead")
        .subagent(Subagent::new("researcher").description("Finds sources and sums them up."))
        .build()
        .unwrap()
}

fn researcher() -> Agent {
    Agent::builder("researcher")
        .name("Researcher")
        .model("scripted:researcher")
        .build()
        .unwrap()
}

fn delegate(task: &str) -> Reply {
    Reply::call(
        "delegate_task",
        json!({ "agent": "researcher", "task": task }),
    )
}

fn ask(t: &ExecutionScope, text: &str) -> RunRequest {
    RunRequest::new(t, "lead").message(
        Message::user(text)
            .id("u1")
            .author(Author::user("1").name("Minsu")),
    )
}

/// These tests drive delivery explicitly. While a child is deliberately parked, avoid
/// polling MySQL for cancellation every 2 ms and sweeping the whole database every 10 ms.
fn streaming(model: &Model, backend: Backend) -> Setup {
    let setup = Setup::new(1, model).manual_tailer();
    match backend {
        Backend::Memory => setup,
        Backend::Mysql => setup.settings(|settings| {
            settings.worker.flush_interval = Duration::from_millis(25);
            settings.sweep_interval = Duration::from_millis(250);
        }),
    }
}

/// Start reading now, including while children are parked and other clients join.
/// Only `ended` starts the delivery deadline, once the test permits completion.
fn read_to_end(subscription: Subscription) -> tokio::task::JoinHandle<Vec<Frame>> {
    tokio::spawn(async move { subscription.try_collect().await.unwrap() })
}

/// Ticks the manual tailer a few times, letting the readers run between ticks.
async fn settle(tailer: &EventTailer) {
    for _ in 0..4 {
        tailer.tick().await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
}

/// Keep delivering while waiting for either the engine or the reader.
async fn ticking<T>(tailer: &EventTailer, ready: impl Future<Output = T>) -> T {
    tokio::pin!(ready);
    let mut ticks = tokio::time::interval(Duration::from_millis(5));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            result = &mut ready => return result,
            _ = ticks.tick() => tailer.tick().await,
        }
    }
}

async fn ended(tailer: &EventTailer, reader: tokio::task::JoinHandle<Vec<Frame>>) -> Vec<Frame> {
    tokio::time::timeout(Duration::from_secs(5), ticking(tailer, reader))
        .await
        .expect("the subscription did not end within 5 s")
        .unwrap()
}

/// Bound each engine stage independently. Launching several children or committing
/// the continuation can take multiple rounds of database writes under load.
async fn wait_for<T>(stage: &str, ready: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), ready)
        .await
        .unwrap_or_else(|_| panic!("waited 20 s for {stage}"))
}

async fn continued(tailer: &EventTailer, run: &RunHandle) {
    let result = wait_for(
        "the parent to finish its continuation",
        ticking(tailer, Box::pin(run.wait())),
    )
    .await
    .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
}

async fn status_is(e: &Engines, run: &RunRef, status: RunStatus) {
    wait_for(&format!("{} to become {status:?}", run.run_id), async {
        while e.status(run).await != status {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// The thread's `delegate_task` call.
async fn delegated(e: &Engines, t: &ExecutionScope) -> ToolCallId {
    e.base
        .tool_calls(&ToolCallQuery::new(t))
        .await
        .unwrap()
        .into_iter()
        .find(|call| call.name == "delegate_task")
        .unwrap()
        .tool_call_id
}

/// The frames of one run: from its `RUN_STARTED` to its end.
fn of_run<'a>(frames: &'a [Frame], run: &str) -> &'a [Frame] {
    let start = frames
        .iter()
        .position(
            |frame| matches!(&frame.known_event(), ag_ui::Event::RunStarted(s) if s.run_id.as_str() == run),
        )
        .unwrap_or_else(|| panic!("no RUN_STARTED of {run}"));
    let end = frames[start..]
        .iter()
        .position(|frame| {
            matches!(
                frame.known_event(),
                ag_ui::Event::RunFinished(_) | ag_ui::Event::RunError(_)
            )
        })
        .map_or(frames.len(), |end| start + end + 1);
    &frames[start..end]
}

/// The ids of the runs these frames hold, other than the wrapping runs of news.
fn runs_in(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| match &frame.known_event() {
            ag_ui::Event::RunStarted(started) if !started.run_id.as_str().starts_with("news ") => {
                Some(started.run_id.as_str().to_owned())
            }
            _ => None,
        })
        .collect()
}

/// The JSON of the frames whose type is one of `kinds`, in order.
fn only(frames: &[Frame], kinds: &[&str]) -> Vec<Value> {
    frames
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .filter(|event| kinds.contains(&event["type"].as_str().unwrap_or_default()))
        .collect()
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect()
}

async fn a_delegate_is_announced_suspended_and_carried_on(backend: Backend) {
    let pause = Pause::new();
    let model = Model::new();
    model
        .then_for("lead", delegate("Find the 2025 revenue."))
        .then_for(
            "researcher",
            Reply::text("10 billion").pause_after(0, pause.clone()),
        )
        .then_for("lead", Reply::text("It made 10 billion."));
    let Some(e) = streaming(&model, backend)
        .agent(lead())
        .agent(researcher())
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let tailer = &e.a().tailer;
    let reader = read_to_end(
        e.a()
            .subscriptions
            .subscribe(&t, Subscribe::after(0).until_idle())
            .await
            .unwrap(),
    );
    let run = e
        .a()
        .engine
        .run(ask(&t, "How much did ACME make?"))
        .await
        .unwrap();
    wait_for("the child to pause", pause.entered()).await;
    status_is(&e, &run.run_ref(), RunStatus::Succeeded).await;
    settle(tailer).await;
    settle(tailer).await;
    assert!(
        !reader.is_finished(),
        "a sub-agent works: the thread is not idle"
    );
    assert!(e.base.thread_activity(&t).await.unwrap().subagents_pending);
    // The snapshot lists no question for the client: the sub-agent's is the engine's to close.
    let snapshot = stonetread_agui::snapshot(e.base.as_ref(), &t)
        .await
        .unwrap();
    assert!(
        snapshot.pending_questions.is_empty(),
        "{:?}",
        snapshot.pending_questions
    );
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap()["pendingQuestions"],
        json!([])
    );

    // A screen that loads the conversation now, and follows it from the head.
    let history = e.conversation(&t).await;
    let head = e.head(&t).await;
    let late = read_to_end(
        e.a()
            .subscriptions
            .subscribe(&t, Subscribe::after(head).until_idle())
            .await
            .unwrap(),
    );
    // A screen that joins now reads a catch-up that verifies by itself.
    let mut joining = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let catch_up = tokio::spawn(async move { support::until(&mut joining, head).await });
    for _ in 0..200 {
        if catch_up.is_finished() {
            break;
        }
        settle(tailer).await;
    }
    let catch_up = catch_up.await.unwrap();
    check(&[], &events(&catch_up), false);
    assert_eq!(
        kinds(&only(&catch_up, &["SUBAGENT_STARTED", "SUBAGENT_FINISHED"])),
        ["SUBAGENT_STARTED", "SUBAGENT_FINISHED"]
    );

    // A tool message for the call that waits is not the client's to give.
    let call = delegated(&e, &t).await;
    let forged = decode(
        &serde_json::to_vec(&json!({
            "threadId": "t", "runId": "r-forged",
            "messages": [
                { "id": "forged", "role": "tool", "toolCallId": call.as_str(), "content": "made up" },
            ],
        }))
        .unwrap(),
    )
    .unwrap();
    let refused = read_request(e.base.as_ref(), &t, &forged)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);

    pause.release();
    continued(tailer, &run).await;
    let frames = ended(tailer, reader).await;
    let late = ended(tailer, late).await;
    check(&[], &events(&frames), false);
    check(&history, &events(&late), false);

    let runs = runs_in(&frames);
    assert_eq!(
        runs.len(),
        2,
        "the parked run and the one that carried it on"
    );
    assert_eq!(runs[0], run.run_ref().run_id.as_str());
    let parked = of_run(&frames, &runs[0]);
    let told = only(
        parked,
        &[
            "TOOL_CALL_END",
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED",
            "RUN_FINISHED",
        ],
    );
    assert_eq!(
        kinds(&told),
        [
            "TOOL_CALL_END",
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED",
            "RUN_FINISHED"
        ]
    );
    let started = &told[1];
    let child = started["subagentRunId"].as_str().unwrap().to_owned();
    assert!(child.starts_with("sub-"));
    assert_eq!(started["name"], "researcher");
    assert_eq!(started["description"], "Finds sources and sums them up.");
    assert_eq!(started["parentToolCallId"], call.as_str());
    assert_eq!(
        started["metadata"]["stonetread"]["subagent"],
        json!({ "agent": "researcher", "runId": child, "state": "running" })
    );
    assert_eq!(told[2]["subagentRunId"], child.as_str());
    assert_eq!(told[2]["outcome"], json!({ "type": "suspended" }));
    // A success with no interrupt: the client has nothing to answer.
    assert_eq!(told[3]["outcome"], json!({ "type": "success" }));

    let carried = of_run(&frames, &runs[1]);
    let again = only(
        carried,
        &["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_CALL_RESULT"],
    );
    assert_eq!(
        kinds(&again),
        ["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_CALL_RESULT"]
    );
    assert_eq!(again[0]["subagentRunId"], child.as_str());
    assert_eq!(again[0]["parentToolCallId"], call.as_str());
    assert_eq!(again[1]["outcome"], json!({ "type": "success" }));
    assert_eq!(again[2]["toolCallId"], call.as_str());
    assert_eq!(again[2]["content"], "10 billion");
    // The late screen read the same continuation.
    assert_eq!(
        kinds(&only(
            &late,
            &["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_CALL_RESULT"]
        )),
        ["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_CALL_RESULT"]
    );

    // What the screen holds is what the store holds.
    let screen = client(&[], &events(&frames));
    assert_eq!(digest(screen.messages()), digest(&e.conversation(&t).await));
    e.finish().await;
}

async fn a_failed_sub_agent_ends_in_subagent_error(backend: Backend) {
    let model = Model::new();
    model
        .then_for("lead", delegate("Try it."))
        .then_for(
            "researcher",
            Reply::fails(ModelError::Transport("the line dropped".into())),
        )
        .then_for("lead", Reply::text("It could not be found."));
    let Some(e) = Setup::new(1, &model)
        .agent(lead())
        .agent(researcher())
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(0).until_idle())
        .await
        .unwrap();
    e.a().engine.run(ask(&t, "Try.")).await.unwrap();
    let frames = to_end(&mut stream).await;
    check(&[], &events(&frames), false);
    let runs = runs_in(&frames);
    assert_eq!(runs.len(), 2);
    let again = only(
        of_run(&frames, &runs[1]),
        &[
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED",
            "SUBAGENT_ERROR",
            "TOOL_CALL_RESULT",
        ],
    );
    assert_eq!(
        kinds(&again),
        ["SUBAGENT_STARTED", "SUBAGENT_ERROR", "TOOL_CALL_RESULT"]
    );
    // The event carries the child's error; the call's result says it to the model.
    assert_eq!(again[1]["code"], "MODEL_FAILED");
    let message = again[1]["message"].as_str().unwrap();
    assert_eq!(
        again[2]["content"],
        format!("The sub-agent failed (MODEL_FAILED): {message}")
    );
    e.finish().await;
}

/// How the parent is stopped while its sub-agent works.
#[derive(Debug, Clone, Copy)]
enum Stop {
    Run,
    Thread,
    Archive,
}

/// The sub-agent events of these frames for `child`, by type.
fn told_of(frames: &[Frame], child: &str) -> Vec<String> {
    only(
        frames,
        &["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "SUBAGENT_ERROR"],
    )
    .into_iter()
    .filter(|event| event["subagentRunId"] == child)
    .map(|event| event["type"].as_str().unwrap().to_owned())
    .collect()
}

/// A sub-agent stopped with its parent (`cancel` of the parent run, `cancel_thread`,
/// `archive_thread`) is closed on the conversation's stream at once, as news outside a run:
/// announced again and ended with `SUBAGENT_ERROR`. A screen that followed the stream, one that
/// joined while the sub-agent worked (its catch-up names it), and a full replay all read it
/// closed, once, and pass the verifier.
async fn a_stopped_sub_agent_is_closed_on_the_stream(backend: Backend) {
    for stop in [Stop::Run, Stop::Thread, Stop::Archive] {
        let pause = Pause::new();
        let model = Model::new();
        model
            .then_for("lead", delegate("Take your time."))
            .then_for(
                "researcher",
                Reply::text("never").pause_after(0, pause.clone()),
            );
        let Some(e) = streaming(&model, backend)
            .agent(lead())
            .agent(researcher())
            .on(backend)
            .await
        else {
            return;
        };
        let t = thread("t");
        let tailer = &e.a().tailer;
        let live = read_to_end(
            e.a()
                .subscriptions
                .subscribe(&t, Subscribe::after(0).until_idle())
                .await
                .unwrap(),
        );
        let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
        wait_for("the child to pause", pause.entered()).await;
        status_is(&e, &run.run_ref(), RunStatus::Succeeded).await;
        settle(tailer).await;
        // A screen that joins while the sub-agent works: its catch-up names it.
        let joined = read_to_end(
            e.a()
                .subscriptions
                .subscribe(&t, Subscribe::join().until_idle())
                .await
                .unwrap(),
        );
        settle(tailer).await;
        match stop {
            Stop::Run => e.a().engine.cancel(&run.run_ref()).await.unwrap(),
            Stop::Thread => e.a().engine.cancel_thread(&t).await.unwrap(),
            Stop::Archive => e.a().engine.archive_thread(&t).await.unwrap(),
        }
        let frames = ended(tailer, live).await;
        let joined = ended(tailer, joined).await;
        check(&[], &events(&frames), false);
        check(&[], &events(&joined), false);
        let child = only(&frames, &["SUBAGENT_STARTED"])[0]["subagentRunId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            told_of(&frames, &child),
            [
                "SUBAGENT_STARTED",
                "SUBAGENT_FINISHED",
                "SUBAGENT_STARTED",
                "SUBAGENT_ERROR"
            ],
            "{stop:?}"
        );
        assert_eq!(
            told_of(&joined, &child),
            [
                "SUBAGENT_STARTED",
                "SUBAGENT_FINISHED",
                "SUBAGENT_STARTED",
                "SUBAGENT_ERROR"
            ],
            "{stop:?}"
        );
        let closed = only(&frames, &["SUBAGENT_ERROR"]);
        assert_eq!(
            closed[0]["message"],
            "The sub-agent was stopped before it finished."
        );
        // E9: a stop is told apart from a failure without reading the sentence.
        assert_eq!(closed[0]["code"], "CANCELLED", "{stop:?}");
        // The close is news: in a run of its own after the parked run's end.
        let framing = frames
            .iter()
            .rev()
            .find_map(|frame| match &frame.known_event() {
                ag_ui::Event::RunStarted(started) => Some(started.run_id.as_str().to_owned()),
                _ => None,
            })
            .unwrap();
        assert!(framing.starts_with("news "), "{stop:?}: {framing}");
        assert!(
            told_of(&frames, &child).len() == 4
                && frames
                    .iter()
                    .rposition(|frame| matches!(frame.known_event(), ag_ui::Event::RunStarted(_)))
                    < frames.iter().rposition(|frame| matches!(
                        frame.known_event(),
                        ag_ui::Event::SubagentError(_)
                    )),
            "{stop:?}"
        );
        // A full replay reads the same, once.
        let head = e.head(&t).await;
        let mut replay = e
            .a()
            .subscriptions
            .subscribe(&t, Subscribe::beginning())
            .await
            .unwrap();
        let replayed = tokio::spawn(async move { support::until(&mut replay, head).await });
        for _ in 0..200 {
            if replayed.is_finished() {
                break;
            }
            settle(tailer).await;
        }
        let replayed = replayed.await.unwrap();
        check(&[], &events(&replayed), false);
        assert_eq!(
            told_of(&replayed, &child),
            [
                "SUBAGENT_STARTED",
                "SUBAGENT_FINISHED",
                "SUBAGENT_STARTED",
                "SUBAGENT_ERROR"
            ],
            "{stop:?}"
        );
        // A screen that joins now sees no sub-agent at work.
        let mut late = e
            .a()
            .subscriptions
            .subscribe(&t, Subscribe::join())
            .await
            .unwrap();
        let caught = tokio::spawn(async move { support::until(&mut late, head).await });
        for _ in 0..200 {
            if caught.is_finished() {
                break;
            }
            settle(tailer).await;
        }
        let caught = caught.await.unwrap();
        check(&[], &events(&caught), false);
        assert!(told_of(&caught, &child).is_empty(), "{stop:?}");
        pause.release();
        e.finish().await;
    }
}

/// A lead whose step delegates and calls `look`, which waits for `release` after telling
/// `entered`.
fn lead_that_looks(
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
) -> Agent {
    let slow = stonetread_core::Tool::builder("look")
        .description("Looks for a while.")
        .input_schema(json!({ "type": "object" }))
        .function(move |_cx, _args| {
            let (entered, release) = (entered.clone(), release.clone());
            async move {
                entered.notify_one();
                release.notified().await;
                Ok::<_, stonetread_core::ToolError>("looked")
            }
        });
    Agent::builder("lead")
        .name("Lead")
        .model("scripted:lead")
        .subagent(Subagent::new("researcher").description("Finds sources and sums them up."))
        .tool(slow)
        .build()
        .unwrap()
}

/// A stop that lands while the run that parks the calls still runs (its step's other tool
/// works): the run suspends its sub-agent before its end, and its finish tells it closed
/// (core F6), once. A screen that joined in the middle and a full replay read the same.
async fn a_sub_agent_stopped_while_its_run_parks_it_is_closed_after_the_run(backend: Backend) {
    for stop in [Stop::Run, Stop::Thread, Stop::Archive] {
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let pause = Pause::new();
        let model = Model::new();
        model
            .then_for("lead", delegate("Find it.").and_call("look", json!({})))
            .then_for(
                "researcher",
                Reply::text("never").pause_after(0, pause.clone()),
            );
        let Some(e) = streaming(&model, backend)
            .agent(lead_that_looks(entered.clone(), release.clone()))
            .agent(researcher())
            .on(backend)
            .await
        else {
            return;
        };
        let t = thread("t");
        let tailer = &e.a().tailer;
        let live = read_to_end(
            e.a()
                .subscriptions
                .subscribe(&t, Subscribe::after(0).until_idle())
                .await
                .unwrap(),
        );
        let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
        wait_for("the tool to start", entered.notified()).await;
        wait_for("the child to pause", pause.entered()).await;
        settle(tailer).await;
        let joined = read_to_end(
            e.a()
                .subscriptions
                .subscribe(&t, Subscribe::join().until_idle())
                .await
                .unwrap(),
        );
        settle(tailer).await;
        match stop {
            Stop::Run => e.a().engine.cancel(&run.run_ref()).await.unwrap(),
            Stop::Thread => e.a().engine.cancel_thread(&t).await.unwrap(),
            Stop::Archive => e.a().engine.archive_thread(&t).await.unwrap(),
        }
        release.notify_one();
        // The step that parked is the run's last: its tool done, the run ends either way.
        for _ in 0..1_000 {
            if matches!(
                e.status(&run.run_ref()).await,
                RunStatus::Succeeded | RunStatus::Cancelled
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let frames = ended(tailer, live).await;
        let joined = ended(tailer, joined).await;
        check(&[], &events(&frames), false);
        check(&[], &events(&joined), false);
        let child = only(&frames, &["SUBAGENT_STARTED"])[0]["subagentRunId"]
            .as_str()
            .unwrap()
            .to_owned();
        let closed_after = [
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED",
            "SUBAGENT_STARTED",
            "SUBAGENT_ERROR",
        ];
        assert_eq!(told_of(&frames, &child), closed_after, "{stop:?}");
        assert_eq!(told_of(&joined, &child), closed_after, "{stop:?}");
        let finished = frames
            .iter()
            .position(|frame| {
                matches!(&frame.known_event(), ag_ui::Event::RunFinished(done) if done.run_id.as_str() == run.run_ref().run_id.as_str())
            })
            .unwrap();
        let error = frames
            .iter()
            .position(|frame| matches!(frame.known_event(), ag_ui::Event::SubagentError(_)))
            .unwrap();
        assert!(finished < error, "{stop:?}: closed after the run's end");
        let head = e.head(&t).await;
        let mut replay = e
            .a()
            .subscriptions
            .subscribe(&t, Subscribe::beginning())
            .await
            .unwrap();
        let replayed = tokio::spawn(async move { support::until(&mut replay, head).await });
        for _ in 0..200 {
            if replayed.is_finished() {
                break;
            }
            settle(tailer).await;
        }
        let replayed = replayed.await.unwrap();
        check(&[], &events(&replayed), false);
        assert_eq!(told_of(&replayed, &child), closed_after, "{stop:?}");
        pause.release();
        e.finish().await;
    }
}

/// A screen that joins in the middle of the run that parks the calls: the run's replay holds
/// the `SUBAGENT_STARTED` already sent, so the live `SUBAGENT_FINISHED(suspended)` that
/// follows is valid, and so is the carrier's announcement after it.
async fn a_screen_that_joins_while_the_calls_are_parked_sees_the_sub_agent(backend: Backend) {
    let tool_entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let tool_release = std::sync::Arc::new(tokio::sync::Notify::new());
    let lead = lead_that_looks(tool_entered.clone(), tool_release.clone());
    let pause = Pause::new();
    let model = Model::new();
    model
        .then_for("lead", delegate("Find it.").and_call("look", json!({})))
        .then_for(
            "researcher",
            Reply::text("found").pause_after(0, pause.clone()),
        )
        .then_for("lead", Reply::text("Both done."));
    let Some(e) = streaming(&model, backend)
        .agent(lead)
        .agent(researcher())
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let tailer = &e.a().tailer;
    let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
    wait_for("the tool to start", tool_entered.notified()).await;
    settle(tailer).await;
    // The parking run is in progress: its replay restates the sub-agent.
    let joined = read_to_end(
        e.a()
            .subscriptions
            .subscribe(&t, Subscribe::join().until_idle())
            .await
            .unwrap(),
    );
    settle(tailer).await;
    tool_release.notify_one();
    wait_for("the child to pause", pause.entered()).await;
    pause.release();
    continued(tailer, &run).await;
    let joined = ended(tailer, joined).await;
    check(&[], &events(&joined), false);
    let child = only(&joined, &["SUBAGENT_STARTED"])[0]["subagentRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        told_of(&joined, &child),
        [
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED",
            "SUBAGENT_STARTED",
            "SUBAGENT_FINISHED"
        ]
    );
    e.finish().await;
}

/// The whole stored log of the thread, read from its beginning by a new subscriber.
async fn replay(e: &Engines, t: &ExecutionScope) -> Vec<Frame> {
    let head = e.head(t).await;
    let mut replay = e
        .a()
        .subscriptions
        .subscribe(t, Subscribe::beginning())
        .await
        .unwrap();
    support::until(&mut replay, head).await
}

/// The `TOOL_CALL_RESULT`s of `call` in these frames.
fn results_of(frames: &[Frame], call: &ToolCallId) -> usize {
    only(frames, &["TOOL_CALL_RESULT"])
        .iter()
        .filter(|event| event["toolCallId"] == call.as_str())
        .count()
}

/// The sub-agents of these frames, each with its events by type and outcome or code: the
/// `SUBAGENT_STARTED` once in each run that names it, and its end.
fn stories(frames: &[Frame]) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut told: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for event in only(
        frames,
        &["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "SUBAGENT_ERROR"],
    ) {
        let said = match event["type"].as_str().unwrap() {
            "SUBAGENT_STARTED" => "STARTED".to_owned(),
            "SUBAGENT_FINISHED" => format!(
                "FINISHED:{}",
                event["outcome"]["type"].as_str().unwrap_or("success")
            ),
            _ => format!("ERROR:{}", event["code"].as_str().unwrap_or("")),
        };
        told.entry(event["subagentRunId"].as_str().unwrap().to_owned())
            .or_default()
            .push(said);
    }
    told
}

/// The text of every message of the model's request, joined by newlines.
fn request_text(request: &stonetread_model_provider::scripted::ScriptedRequest) -> String {
    request
        .messages()
        .iter()
        .map(|message| message.text().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn reviewer() -> Agent {
    Agent::builder("reviewer")
        .name("Reviewer")
        .model("scripted:reviewer")
        .build()
        .unwrap()
}

/// What closed a parked call before the run that parked it was taken over.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Before {
    /// Its question expired.
    Expired,
    /// Its sub-agent's result came in.
    Answered,
    /// One of two expired; the other still works.
    OneOfTwo,
}

/// E2: the parent's worker dies after the park and before the run's finish, and a parked call is
/// closed before another worker takes the run over. The taken-over run ends as the parking run
/// would have (its sub-agents suspended, `succeeded`) and writes no result of its own parked
/// calls; the one run that continues it announces each sub-agent and gives each call its result,
/// once, and its model request reads them. The stored events of every run pass the verifier.
async fn a_run_taken_over_after_its_park(backend: Backend, before: Before) {
    let hold = support::engines::Hold::new();
    let (look, _) = support::engines::held_tool("look", &hold, true);
    // ClockOffset adds to elapsed database time. Only the expiry scenarios
    // should race a short deadline while two workers finish their writes.
    let research = Subagent::new("researcher").description("Finds sources and sums them up.");
    let research = match before {
        Before::Answered => research,
        Before::Expired | Before::OneOfTwo => research.timeout(Duration::from_secs(2)),
    };
    let lead = Agent::builder("lead")
        .name("Lead")
        .model("scripted:lead")
        .subagent(research)
        .subagent(Subagent::new("reviewer").description("Reads a draft."))
        .tool(look)
        .build()
        .unwrap();
    let researching = Pause::new();
    let reviewing = Pause::new();
    let model = Model::new();
    let step = if before == Before::OneOfTwo {
        delegate("Find it.")
            .and_call(
                "delegate_task",
                json!({ "agent": "reviewer", "task": "Read it." }),
            )
            .and_call("look", json!({}))
    } else {
        delegate("Find it.").and_call("look", json!({}))
    };
    model
        .then_for("lead", step)
        .then_for(
            "researcher",
            Reply::text("found").pause_after(0, researching.clone()),
        )
        .then_for("lead", Reply::text("Carried on."));
    if before == Before::OneOfTwo {
        model.then_for(
            "reviewer",
            Reply::text("read").pause_after(0, reviewing.clone()),
        );
    }
    // Pod a runs the parent alone: its children run on pod b, which lives on.
    let Some(e) = Setup::new(2, &model)
        .agent(lead)
        .agent(researcher())
        .agent(reviewer())
        .pod_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    // Pod b looks at nothing until the parent runs on pod a.
    e.b().control.suspend();
    let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
    hold.entered().await;
    e.b().control.resume();
    researching.entered().await;
    if before == Before::OneOfTwo {
        reviewing.entered().await;
    }
    let parent = run.run_ref();
    assert_eq!(e.status(&parent).await, RunStatus::Running);
    // The parent's worker dies with its step's tool at work, the calls parked.
    e.a().control.kill();
    let calls: Vec<stonetread_core::ToolCallRecord> = e
        .base
        .tool_calls(&ToolCallQuery::new(&t))
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.name == "delegate_task")
        .collect();
    let first = calls[0].tool_call_id.clone();
    let status_of = |call: ToolCallId| {
        let base = e.base.clone();
        let t = t.clone();
        async move {
            base.tool_calls(&ToolCallQuery::new(&t))
                .await
                .unwrap()
                .into_iter()
                .find(|found| found.tool_call_id == call)
                .unwrap()
                .status
        }
    };
    // Model a slow result after the worker dies, before the parent's lease expires.
    e.clock.advance(Duration::from_secs(3));
    match before {
        Before::Expired | Before::OneOfTwo => {
            for _ in 0..1_000 {
                if status_of(first.clone()).await == stonetread_core::ToolCallStatus::Expired {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(
                status_of(first.clone()).await,
                stonetread_core::ToolCallStatus::Expired
            );
        }
        Before::Answered => {
            researching.release();
            for _ in 0..1_000 {
                if status_of(first.clone()).await == stonetread_core::ToolCallStatus::Succeeded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(
                status_of(first.clone()).await,
                stonetread_core::ToolCallStatus::Succeeded
            );
        }
    }
    // C4: an ordinary parent must first commit a successful finish, even if
    // its last result or expiry won the race with takeover. A failed parent
    // must never leave a speculative continuation behind.
    let made: Vec<_> = e
        .base
        .runs(&stonetread_core::RunQuery::new(&t))
        .await
        .unwrap();
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].run_ref(), parent);
    assert_eq!(made[0].status, RunStatus::Running);
    hold.release();
    // Past the parent's lease, in steps pod b renews its own leases between (the reviewer's
    // child works there): pod b takes the parent over.
    for _ in 0..4 {
        e.clock.advance(Duration::from_secs(5));
        e.b().control.tick_lease().await;
    }
    status_is(&e, &parent, RunStatus::Succeeded).await;
    if before == Before::OneOfTwo {
        reviewing.release();
    }
    // The run that carries the parent on ends.
    for _ in 0..2_000 {
        let runs = e
            .base
            .runs(&stonetread_core::RunQuery::new(&t))
            .await
            .unwrap();
        if runs.len() == 2 && runs.iter().all(|run| run.status.is_finished()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let runs = e
        .base
        .runs(&stonetread_core::RunQuery::new(&t))
        .await
        .unwrap();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    assert_eq!(runs[0].attempt, 2, "the parent was taken over");
    assert_eq!(runs[1].status, RunStatus::Succeeded);
    assert_eq!(runs[1].continues.as_ref(), Some(&runs[0].run_id));

    // Every run's stored events pass the verifier, and each sub-agent is closed once in each.
    let replayed = replay(&e, &t).await;
    check(&[], &events(&replayed), false);
    let told = stories(&replayed);
    assert_eq!(told.len(), if before == Before::OneOfTwo { 2 } else { 1 });
    let carried = of_run(&replayed, runs[1].run_id.as_str());
    for (child, story) in &told {
        let end = match (before, story.last().map(String::as_str)) {
            (Before::Answered, _) | (Before::OneOfTwo, Some("FINISHED:success")) => {
                "FINISHED:success"
            }
            _ => "ERROR:EXPIRED",
        };
        assert_eq!(
            story,
            &["STARTED", "FINISHED:suspended", "STARTED", end],
            "{child}: {before:?}"
        );
        // The sub-agent's end is the carrier's, not the taken-over run's.
        assert!(
            !told_of(of_run(&replayed, runs[0].run_id.as_str()), child)
                .iter()
                .any(|kind| kind == "SUBAGENT_ERROR"),
            "{child}: {before:?}"
        );
        assert_eq!(told_of(carried, child).len(), 2, "{child}: {before:?}");
    }
    for call in &calls {
        assert_eq!(
            results_of(&replayed, &call.tool_call_id),
            1,
            "{}: {before:?}",
            call.tool_call_id
        );
        assert_eq!(results_of(carried, &call.tool_call_id), 1);
    }
    // One later run read the results: the lead's second request, which holds them.
    let asked = e.model.provider.requests_for("lead");
    assert_eq!(asked.len(), 2);
    let read = request_text(&asked[1]);
    match before {
        Before::Expired => assert!(
            read.contains("The sub-agent did not finish in time."),
            "{read}"
        ),
        Before::Answered => assert!(read.contains("found"), "{read}"),
        Before::OneOfTwo => assert!(
            read.contains("The sub-agent did not finish in time.") && read.contains("read"),
            "{read}"
        ),
    }
    researching.release();
    e.finish().await;
}

async fn a_run_taken_over_after_its_park_whose_call_expired(backend: Backend) {
    a_run_taken_over_after_its_park(backend, Before::Expired).await;
}

async fn a_run_taken_over_after_its_park_whose_result_came(backend: Backend) {
    a_run_taken_over_after_its_park(backend, Before::Answered).await;
}

async fn a_run_taken_over_after_its_park_with_one_of_two_closed(backend: Backend) {
    a_run_taken_over_after_its_park(backend, Before::OneOfTwo).await;
}

/// E8: three sub-agents of one step, finishing in another order than they were started. A
/// screen that followed the stream, one that joined while they worked and the thread had no
/// run, and a full replay each read every sub-agent started and closed once in each run that
/// names it, one `TOOL_CALL_RESULT` each, and pass the verifier.
async fn several_sub_agents_finishing_in_another_order(backend: Backend) {
    let lead = Agent::builder("lead")
        .name("Lead")
        .model("scripted:lead")
        .subagent(Subagent::new("researcher").description("Finds sources and sums them up."))
        .subagent(Subagent::new("reviewer").description("Reads a draft."))
        .subagent(Subagent::new("writer").description("Writes it up."))
        .build()
        .unwrap();
    let writer = Agent::builder("writer")
        .name("Writer")
        .model("scripted:writer")
        .build()
        .unwrap();
    let pauses = [Pause::new(), Pause::new(), Pause::new()];
    let model = Model::new();
    model
        .then_for(
            "lead",
            delegate("Find it.")
                .and_call(
                    "delegate_task",
                    json!({ "agent": "reviewer", "task": "Read it." }),
                )
                .and_call(
                    "delegate_task",
                    json!({ "agent": "writer", "task": "Write it." }),
                ),
        )
        .then_for(
            "researcher",
            Reply::text("found").pause_after(0, pauses[0].clone()),
        )
        .then_for(
            "reviewer",
            Reply::text("read").pause_after(0, pauses[1].clone()),
        )
        .then_for(
            "writer",
            Reply::text("written").pause_after(0, pauses[2].clone()),
        )
        .then_for("lead", Reply::text("All three are in."));
    let Some(e) = streaming(&model, backend)
        .agent(lead)
        .agent(researcher())
        .agent(reviewer())
        .agent(writer)
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let tailer = &e.a().tailer;
    let live = read_to_end(
        e.a()
            .subscriptions
            .subscribe(&t, Subscribe::after(0).until_idle())
            .await
            .unwrap(),
    );
    let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
    for pause in &pauses {
        wait_for("the child to pause", pause.entered()).await;
    }
    status_is(&e, &run.run_ref(), RunStatus::Succeeded).await;
    settle(tailer).await;
    // The thread has no run: the join's catch-up names the three that work.
    let joined = read_to_end(
        e.a()
            .subscriptions
            .subscribe(&t, Subscribe::join().until_idle())
            .await
            .unwrap(),
    );
    settle(tailer).await;
    // The last started finishes first, the first last.
    let calls: Vec<ToolCallId> = e
        .base
        .tool_calls(&ToolCallQuery::new(&t))
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.name == "delegate_task")
        .map(|call| call.tool_call_id)
        .collect();
    assert_eq!(calls.len(), 3);
    for index in [2, 1, 0] {
        pauses[index].release();
        wait_for(
            &format!("delegate call {} to succeed", calls[index]),
            async {
                loop {
                    let done = e
                        .base
                        .tool_calls(&ToolCallQuery::new(&t))
                        .await
                        .unwrap()
                        .into_iter()
                        .any(|call| {
                            call.tool_call_id == calls[index]
                                && call.status == stonetread_core::ToolCallStatus::Succeeded
                        });
                    if done {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            },
        )
        .await;
        settle(tailer).await;
    }
    continued(tailer, &run).await;
    let frames = ended(tailer, live).await;
    let joined = ended(tailer, joined).await;
    let mut replaying = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let head = e.head(&t).await;
    let replayed = tokio::spawn(async move { support::until(&mut replaying, head).await });
    for _ in 0..200 {
        if replayed.is_finished() {
            break;
        }
        settle(tailer).await;
    }
    let replayed = replayed.await.unwrap();
    for (name, stream) in [
        ("live", &frames),
        ("joined", &joined),
        ("replayed", &replayed),
    ] {
        check(&[], &events(stream), false);
        let told = stories(stream);
        assert_eq!(told.len(), 3, "{name}");
        for (child, story) in &told {
            assert_eq!(
                story,
                &[
                    "STARTED",
                    "FINISHED:suspended",
                    "STARTED",
                    "FINISHED:success"
                ],
                "{name}: {child}"
            );
        }
        for call in &calls {
            assert_eq!(results_of(stream, call), 1, "{name}: {call}");
        }
    }
    // The carrier announces them in the order of the calls.
    let carried = runs_in(&frames).pop().unwrap();
    let order: Vec<String> = only(of_run(&frames, &carried), &["TOOL_CALL_RESULT"])
        .iter()
        .map(|event| event["toolCallId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        order,
        calls.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    e.finish().await;
}

/// E9: a sub-agent stopped by itself (its own run cancelled): the run that carries the parent on
/// closes it with `SUBAGENT_ERROR` whose code is `CANCELLED`, so a screen tells it from a failure.
async fn a_stopped_child_is_closed_with_the_code_cancelled(backend: Backend) {
    let pause = Pause::new();
    let model = Model::new();
    model
        .then_for("lead", delegate("Take your time."))
        .then_for(
            "researcher",
            Reply::text("never").pause_after(0, pause.clone()),
        )
        .then_for("lead", Reply::text("It was stopped."));
    let Some(e) = Setup::new(1, &model)
        .agent(lead())
        .agent(researcher())
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(0).until_idle())
        .await
        .unwrap();
    let run = e.a().engine.run(ask(&t, "Go.")).await.unwrap();
    pause.entered().await;
    status_is(&e, &run.run_ref(), RunStatus::Succeeded).await;
    let child = e
        .base
        .questions(&stonetread_core::QuestionQuery::new(&t))
        .await
        .unwrap()
        .remove(0)
        .body
        .subagent
        .unwrap()
        .run_id;
    e.a()
        .engine
        .cancel(&RunRef::new(
            ExecutionScope::standalone(&child),
            child.clone(),
        ))
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    check(&[], &events(&frames), false);
    let errors = only(&frames, &["SUBAGENT_ERROR"]);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["code"], "CANCELLED");
    assert_eq!(
        errors[0]["message"],
        "The sub-agent was stopped before it finished."
    );
    pause.release();
    e.finish().await;
}

crate::on_both_stores!(
    a_delegate_is_announced_suspended_and_carried_on,
    a_failed_sub_agent_ends_in_subagent_error,
    a_stopped_sub_agent_is_closed_on_the_stream,
    a_sub_agent_stopped_while_its_run_parks_it_is_closed_after_the_run,
    a_screen_that_joins_while_the_calls_are_parked_sees_the_sub_agent,
    a_run_taken_over_after_its_park_whose_call_expired,
    a_run_taken_over_after_its_park_whose_result_came,
    a_run_taken_over_after_its_park_with_one_of_two_closed,
    several_sub_agents_finishing_in_another_order,
    a_stopped_child_is_closed_with_the_code_cancelled,
);
