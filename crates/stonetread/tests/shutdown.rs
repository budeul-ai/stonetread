//! The ending: `shutdown_signal()`, the `Drop` of the last
//! Runtime, and the three phases of a Runtime as `SHUT_DOWN` sees them: running; shutting down (`shutdown()` called, not returned); shut down.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`.

#![allow(clippy::unwrap_used)]

mod support;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{
    ClientToolResult, ErrorCode, GrantQuery, Outcome, QuestionId, RunStatus, ToolCallId,
    agui::Subscribe, agui::Subscription, shutdown_signal,
};
use stonetread::{
    ClockOffset, GrantId, NewGrant, QuestionStatus, RunSummaryQuery, Store, agui::Frame,
};
use support::{approval_tool, builder, request, scripted_agent, wait_until, within};

fn code_of<T: std::fmt::Debug>(result: stonetread::Result<T>) -> ErrorCode {
    result.unwrap_err().code()
}

fn user(text: &str) -> Message {
    Message::user(text).author("user:1")
}

fn noop() -> Tool {
    Tool::builder("noop")
        .description("Does nothing.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _| async move { Ok::<_, ToolError>("ok") })
}

/// What is logged at `warn` and above while it is held. A `#[tokio::test]` runs every task on
/// the test's thread, so the thread's default subscriber sees the engine's tasks too.
struct Log {
    written: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl Log {
    fn capture() -> Self {
        let written = Arc::new(Mutex::new(Vec::new()));
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .without_time()
            .with_writer(move || Writer(writer.clone()))
            .finish();
        Self {
            written,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.written.lock().unwrap())
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

struct Writer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Waits until `runtime` is shutting down: a new subscription is then `SHUT_DOWN` (or, before
/// the output part said so, ended at once), because the subscriptions are closed first.
async fn shutting_down(runtime: &Runtime) {
    let thread = ThreadId::generate();
    wait_until("the shutdown to begin", || async {
        let Ok(mut subscription) = agui::subscribe(runtime, &thread, Subscribe::join()).await
        else {
            return true;
        };
        matches!(
            tokio::time::timeout(Duration::from_millis(5), subscription.next()).await,
            Ok(None | Some(Err(_)))
        )
    })
    .await;
}

// ---- shutdown_signal ----

// `shutdown_signal_completes_on_sigterm` is in tests/sigterm.rs, a test binary of its own: it
// sends SIGTERM to its process, which would end this test's wait under plain `cargo test`,
// where the tests of a file share one process.

#[tokio::test]
async fn shutdown_signal_waits_without_a_signal() {
    let waited = tokio::time::timeout(Duration::from_millis(100), shutdown_signal()).await;
    assert!(waited.is_err(), "it completed without a signal");
}

// ---- the Drop of the last Runtime ----

/// The reviewer's probe (`review-probes/tests/zombie.rs`): a Runtime dropped without
/// `shutdown()` takes no more runs. `new` works one run at a time; while it is busy, a queued
/// run is left for it, and the dropped one's model gets no request.
#[tokio::test]
async fn a_dropped_runtime_takes_no_more_runs() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let old_model = ScriptedProvider::new().then_text("from the dropped runtime");
    let old = builder(&store, &old_model)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            name: "old".into(),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    drop(old);

    let held = Pause::new();
    let new_model = ScriptedProvider::new()
        .then(Reply::text("하나").pause_after(0, held.clone()))
        .then_text("from the new runtime");
    let new = builder(&store, &new_model)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            name: "new".into(),
            max_concurrent_runs: 1,
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    let first = new
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("하나")))
        .await?;
    within("the model", held.entered()).await;
    let second = new
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("둘")))
        .await?;
    // A Runtime that still worked would take the queued run now; `new` is busy.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(second.current_status().await?, RunStatus::Queued);
    assert!(
        old_model.requests().is_empty(),
        "the dropped runtime's model got a request"
    );

    held.release();
    assert_eq!(within("the first run", first.wait()).await?.text(), "하나");
    assert_eq!(
        within("the queued run", second.wait()).await?.text(),
        "from the new runtime"
    );
    assert!(old_model.requests().is_empty());
    new.shutdown().await;
    new_model.assert_done();
    Ok(())
}

/// A Runtime dropped while its run works: the body stops where it is, the run is let go (handed
/// over, so another Runtime takes it after the takeover grace, not after the lease), the engine
/// logs the one warning, and the dropped runtime's model is not asked again. Its handle answers
/// `SHUT_DOWN`. (The first version of this test was `a_dropped_runtime_stops_and_lets_its_run_go`.)
#[tokio::test]
async fn dropping_a_runtime_while_a_run_works_hands_it_over() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    // The other process, up for a lease's length already: a process takes runs over only after
    // a lease of working store calls (runtime.md "남의 run은 조심해서 인계받는다").
    let model = ScriptedProvider::new().then_text("from the new runtime");
    let taking = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![noop()]))
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await?;
    taking.test_control().tick_sweep().await;
    clock.advance(Duration::from_secs(16));

    let held = Pause::new();
    let dropped_model = ScriptedProvider::new()
        .then(Reply::call("noop", json!({})).pause_after(0, held.clone()))
        .then_text("from the dropped runtime");
    let dropped = builder(&store, &dropped_model)
        .agent(scripted_agent("assistant", vec![noop()]))
        .clock(clock.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = dropped
        .run(RunRequest::new(&thread, "assistant").message(user("해 줘")))
        .await?;
    within("the model", held.entered()).await;

    let log = Log::capture();
    drop(dropped);
    held.release();
    wait_until("the run to be let go", || async {
        let record = store.run(&run.run_ref()).await.unwrap().unwrap();
        assert!(
            !record.status.is_finished(),
            "the dropped runtime went on and ended the run: {:?}",
            record.status
        );
        let now = store.now().await.unwrap();
        record.lease_until.is_some_and(|until| until <= now)
    })
    .await;
    let warnings = log.lines();
    drop(log);
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    assert!(
        warnings[0].contains("WARN") && warnings[0].contains("dropped without shutdown()"),
        "{warnings:#?}"
    );

    // Taken over after the takeover grace (1 s), well before its lease (15 s) would have
    // lapsed, and finished with the other process's model.
    clock.advance(Duration::from_millis(1_500));
    taking.test_control().tick_sweep().await;
    assert_eq!(code_of(run.wait().await), ErrorCode::ShutDown);
    wait_until("the run to end on the new runtime", || async {
        store.run(&run.run_ref()).await.unwrap().unwrap().status == RunStatus::Succeeded
    })
    .await;
    let stored = taking.stored_messages(&thread).await?;
    assert_eq!(
        stored.last().map(|m| m.text()),
        Some("from the new runtime")
    );
    assert_eq!(
        dropped_model.requests().len(),
        1,
        "the dropped runtime's model was not asked again"
    );
    assert_eq!(dropped_model.remaining(), 1);
    taking.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn dropping_a_clone_keeps_the_runtime() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("남아 있다");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    drop(runtime.clone());
    let result = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("있니")))
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "남아 있다");
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_drop_after_shutdown_logs_nothing() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("해 줘")))
        .await?
        .wait()
        .await?;
    runtime.shutdown().await;
    let log = Log::capture();
    drop(runtime);
    tokio::task::yield_now().await;
    assert!(log.lines().is_empty(), "{:#?}", log.lines());
    provider.assert_done();
    Ok(())
}

// ---- SHUT_DOWN ----

/// During shutdown, new requests queue for another process or for this process
/// after a restart, carries it on. The run in progress finishes its step; it was the last, so
/// the run is finished here.
#[tokio::test]
async fn while_shutting_down_a_request_is_stored_and_not_started() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider =
        ScriptedProvider::new().then(Reply::text("하던 일").pause_after(0, held.clone()));
    let store = MemoryStore::new();
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let working = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("하나")))
        .await?;
    within("the model", held.entered()).await;
    let stopping = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.shutdown().await })
    };
    shutting_down(&runtime).await;
    // A new subscription or watch is `SHUT_DOWN` already.
    let other = ThreadId::generate();
    assert_eq!(
        code_of(agui::subscribe(&runtime, &other, Subscribe::join()).await),
        ErrorCode::ShutDown
    );
    assert_eq!(
        code_of(agui::watch(&runtime, [other]).await),
        ErrorCode::ShutDown
    );

    let thread = ThreadId::generate();
    let later = runtime
        .run(RunRequest::new(&thread, "assistant").message(user("둘")))
        .await
        .expect("a run is stored while shutting down");
    assert_eq!(later.status, Some(RunStatus::Queued));
    runtime
        .append(&thread, [user("셋")])
        .await
        .expect("an append is stored while shutting down");
    let body = request(
        &thread,
        json!([{ "id": "u-4", "role": "user", "content": "넷" }]),
        json!([]),
        json!([]),
    );
    agui::receive(&runtime, &thread, &body, &Author::user("1"))
        .await
        .expect("a request is received while shutting down");

    held.release();
    within("the shutdown", stopping).await.unwrap();
    // The run in progress finished its step, which was its last: the leaving process finishes
    // it rather than handing it over.
    let record = MemoryStore::run(&store, &working.run_ref()).await?.unwrap();
    assert_eq!(record.status, RunStatus::Succeeded);
    let written: Vec<String> = runtime
        .stored_messages(working.conversation_id().unwrap())
        .await?
        .iter()
        .map(|m| m.text().to_owned())
        .collect();
    assert_eq!(written, ["하나", "하던 일"], "its step was written");
    assert_eq!(working.wait().await?.text(), "하던 일");
    assert_eq!(
        later.current_status().await?,
        RunStatus::Queued,
        "not started here"
    );
    let texts: Vec<String> = runtime
        .stored_messages(&thread)
        .await?
        .iter()
        .map(|m| m.text().to_owned())
        .collect();
    assert_eq!(texts, ["둘", "셋", "넷"]);
    assert_eq!(provider.requests().len(), 1, "the model was asked once");
    provider.assert_done();
    Ok(())
}

/// During shutdown, answers are stored and stops can end the run holding the shutdown.
#[tokio::test]
async fn while_shutting_down_answers_and_stops_work() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let held = Pause::new();
    let provider = ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then(Reply::text("오래 걸린다").pause_after(0, held.clone()));
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("deploy")]))
        .build()
        .await?;
    let asking = ThreadId::generate();
    let result = runtime
        .run(RunRequest::new(&asking, "assistant").message(user("배포해")))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("the approval interrupts the run: {:?}", result.outcome);
    };
    let question = asks[0].id.clone();
    let working = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&working, "assistant").message(user("오래 걸려")))
        .await?;
    within("the model", held.entered()).await;
    let stopping = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.shutdown().await })
    };
    shutting_down(&runtime).await;

    runtime
        .answer(&asking, [Answer::approve(&question)], &Author::user("1"))
        .await?;
    let answered = support::questions(&store, &asking).await;
    assert_eq!(answered[0].status, QuestionStatus::Answered);
    runtime.cancel_thread(&working).await?;
    let result = within("the stopped run", run.wait()).await?;
    assert!(
        matches!(result.outcome, Outcome::Cancelled),
        "{:?}",
        result.outcome
    );
    within("the shutdown", stopping).await.unwrap();
    provider.assert_done();
    Ok(())
}

/// After shutdown, calls requiring the engine return `SHUT_DOWN`.
#[tokio::test]
async fn after_shutdown_each_call_that_needs_the_engine_is_shut_down() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");
    let handle = runtime
        .run(RunRequest::new(&thread, "assistant").message(user("해 줘")))
        .await?;
    handle.wait().await?;
    runtime.shutdown().await;

    let shut_down = ErrorCode::ShutDown;
    let again = || RunRequest::new(&thread, "assistant").message(user("또"));
    assert_eq!(code_of(runtime.run(again()).await), shut_down, "run");
    let body = request(
        &thread,
        json!([{ "id": "u-2", "role": "user", "content": "또" }]),
        json!([]),
        json!([]),
    );
    assert_eq!(
        code_of(agui::receive(&runtime, &thread, &body, &me).await),
        shut_down,
        "receive"
    );
    assert_eq!(
        code_of(runtime.append(&thread, [user("또")]).await),
        shut_down,
        "append"
    );
    let answer = Answer::approve(QuestionId::from("q-1"));
    assert_eq!(
        code_of(runtime.answer(&thread, [answer], &me).await),
        shut_down,
        "answer"
    );
    let result = ClientToolResult::new(ToolCallId::from("call-1"), "화요일");
    assert_eq!(
        code_of(runtime.submit_tool_results(&thread, [result]).await),
        shut_down,
        "submit_tool_results"
    );
    assert_eq!(code_of(handle.cancel().await), shut_down, "cancel");
    assert_eq!(
        code_of(runtime.cancel_thread(&thread).await),
        shut_down,
        "cancel_thread"
    );
    let grant = NewGrant::new("assistant", "github.push:acme/site")
        .requested_by(&me)
        .thread(&thread)
        .granted_by(&me);
    assert_eq!(code_of(runtime.grant(grant).await), shut_down, "grant");
    assert_eq!(
        code_of(runtime.revoke_grant(GrantId(1), &me).await),
        shut_down,
        "revoke_grant"
    );
    assert_eq!(
        code_of(runtime.archive_thread(&thread).await),
        shut_down,
        "archive_thread"
    );
    assert_eq!(
        code_of(runtime.delete_thread(&thread).await),
        shut_down,
        "delete_thread"
    );
    assert_eq!(
        code_of(agui::subscribe(&runtime, &thread, Subscribe::join()).await),
        shut_down,
        "subscribe"
    );
    assert_eq!(
        code_of(agui::watch(&runtime, [thread.clone()]).await),
        shut_down,
        "watch"
    );
    provider.assert_done();
    Ok(())
}

/// After shutdown, callers can still read the store.
#[tokio::test]
async fn after_shutdown_the_store_reads_still_work() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(user("해 줘")))
        .await?
        .wait()
        .await?;
    runtime.shutdown().await;

    assert_eq!(agui::snapshot(&runtime, &thread).await?.messages.len(), 2);
    assert_eq!(runtime.stored_messages(&thread).await?.len(), 2);
    assert!(runtime.last_event_seq(&thread).await? > 0);
    let summaries = runtime
        .run_summaries(RunSummaryQuery::new().threads([thread.clone()]))
        .await?;
    assert_eq!(summaries.len(), 1);
    assert_eq!(runtime.grants(GrantQuery::new()).await?, []);
    provider.assert_done();
    Ok(())
}

/// A wait still waiting when the shutdown completes returns `SHUT_DOWN` instead of hanging.
#[tokio::test]
async fn a_wait_in_flight_returns_shut_down() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider =
        ScriptedProvider::new().then(Reply::text("끝나지 않는다").pause_after(0, held.clone()));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(50),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    let run = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("해 줘")))
        .await?;
    within("the model", held.entered()).await;
    let waiting = tokio::spawn(async move { run.wait().await });
    runtime.shutdown().await;
    assert_eq!(
        code_of(within("the wait", waiting).await.unwrap()),
        ErrorCode::ShutDown
    );
    provider.assert_done();
    Ok(())
}

/// After shutdown, `wait()` gives a finished run's result from the store; a run that did not
/// finish here is `SHUT_DOWN`.
#[tokio::test]
async fn a_wait_after_shutdown_gives_a_finished_runs_result() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let held = Pause::new();
    let provider = ScriptedProvider::new()
        .then_text("끝났다")
        .then(Reply::text("못 끝낸다").pause_after(0, held.clone()));
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(50),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    let finished = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("하나")))
        .await?;
    wait_until("the first run to finish", || async {
        finished.current_status().await.unwrap() == RunStatus::Succeeded
    })
    .await;
    let unfinished = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("둘")))
        .await?;
    within("the model", held.entered()).await;
    runtime.shutdown().await;

    assert_eq!(finished.wait().await?.text(), "끝났다");
    assert_eq!(code_of(unfinished.wait().await), ErrorCode::ShutDown);
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn current_status_works_after_shutdown() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let run = runtime
        .run(RunRequest::new(ThreadId::generate(), "assistant").message(user("해 줘")))
        .await?;
    run.wait().await?;
    runtime.shutdown().await;
    assert_eq!(run.current_status().await?, RunStatus::Succeeded);
    provider.assert_done();
    Ok(())
}

// ---- open streams say why they close ----

/// Reads frames until none comes for 50 ms (the stream is waiting), and returns them.
async fn drained(subscription: &mut Subscription) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(Duration::from_millis(50), subscription.next()).await
    {
        frames.push(frame.unwrap());
    }
    frames
}

/// The `stonetread.closing` frame's value among `frames`, if there is one.
fn closing_of(frames: &[Frame]) -> Option<serde_json::Value> {
    frames.iter().find_map(|frame| match &frame.known_event() {
        stonetread::agui::Event::Custom(custom) if custom.name == "stonetread.closing" => {
            Some(custom.value.clone())
        }
        _ => None,
    })
}

/// A subscription between runs and one inside a run, both open when the Runtime shuts down (or
/// its last clone is dropped): each ends with `stonetread.closing`, reason `shutdown`, and its
/// position as `lastEventSeq`.
#[tokio::test]
async fn open_streams_say_closing_on_shutdown() -> stonetread::Result<()> {
    for dropped in [false, true] {
        let held = Pause::new();
        let provider = ScriptedProvider::new().then_text("끝").then(
            Reply::text("쓰는 중이다")
                .in_pieces(2)
                .pause_after(1, held.clone()),
        );
        let runtime = builder(&MemoryStore::new(), &provider)
            .agent(scripted_agent("assistant", vec![]))
            .worker(stonetread::WorkerSettings {
                shutdown_timeout: Duration::from_millis(50),
                ..crate::support::test_worker()
            })
            .build()
            .await?;
        let idle = ThreadId::generate();
        runtime
            .run(RunRequest::new(&idle, "assistant").message(user("하나")))
            .await?
            .wait()
            .await?;
        let mut between = agui::subscribe(&runtime, &idle, Subscribe::join()).await?;
        let mut between_seen = drained(&mut between).await;

        let busy = ThreadId::generate();
        runtime
            .run(RunRequest::new(&busy, "assistant").message(user("둘")))
            .await?;
        within("the model", held.entered()).await;
        let mut inside = agui::subscribe(&runtime, &busy, Subscribe::join()).await?;
        let mut inside_seen = drained(&mut inside).await;
        let heads = (
            runtime.last_event_seq(&idle).await?,
            runtime.last_event_seq(&busy).await?,
        );

        if dropped {
            drop(runtime);
        } else {
            runtime.shutdown().await;
        }
        for (name, stream, seen, head) in [
            ("between runs", &mut between, &mut between_seen, heads.0),
            ("inside a run", &mut inside, &mut inside_seen, heads.1),
        ] {
            within("the stream to end", async {
                while let Some(frame) = stream.next().await {
                    match frame {
                        Ok(frame) => seen.push(frame),
                        Err(error) => panic!("{name}: {error}"),
                    }
                }
            })
            .await;
            // The position the closing carries is the stream's own: the last id it gave before
            // it (a catch-up's last frame carries its position). Read from the frames, so a
            // stream still behind the store when the shutdown came is no false failure.
            let at = seen
                .iter()
                .position(|frame| closing_of(std::slice::from_ref(frame)).is_some())
                .unwrap_or_else(|| panic!("{name}: no closing in {seen:?}"));
            let position = seen[..at]
                .iter()
                .filter_map(|frame| frame.seq)
                .max()
                .unwrap_or_else(|| panic!("{name}: no position before the closing"));
            assert!(position <= head, "{name}: {position} > {head}");
            assert_eq!(
                closing_of(&seen[at..]).unwrap(),
                json!({ "reason": "shutdown", "lastEventSeq": position }),
                "{name} (dropped: {dropped})"
            );
        }
        held.release();
    }
    Ok(())
}
