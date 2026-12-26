//! Group G: the tailer and the production check, on logs written by hand. (g4 runs
//! two pods on MySQL: part 2.)
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use stonetread_agui::{EventTailer, Subscriptions, TailerSettings, ThreadUpdated, Waking};
use stonetread_core::{
    ErrorCode, EventDraft, EventTranslator, RunEvent, RunStatus, Store, Subscribe, TeamRecord,
    ThreadNews,
};
use support::probe::Probe;
use support::{Backend, Log, check, events, quiet, subscriptions, text, until};

fn manual(store: &Arc<dyn Store>, idle_poll: Duration) -> (EventTailer, Subscriptions) {
    let mut settings = TailerSettings::new(Duration::from_millis(5));
    settings.idle_poll = idle_poll;
    settings.manual = true;
    let tailer = EventTailer::start(Arc::clone(store), settings);
    let subscriptions =
        Subscriptions::new(Arc::clone(store), tailer.clone(), Duration::from_millis(5));
    (tailer, subscriptions)
}

#[tokio::test(start_paused = true)]
async fn g1_one_heads_read_per_cycle_for_every_followed_thread() {
    let log = Log::new();
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut held = Vec::new();
    for n in 0..5 {
        let thread = log.thread(&format!("t-{n}"));
        thread.person("u1", "hi", "user:1").await;
        held.push(
            subscriptions
                .subscribe(&thread.thread, Subscribe::join())
                .await
                .unwrap(),
        );
    }
    probe.reset();
    tailer.tick().await;
    assert_eq!(probe.calls("thread_heads"), 1);
    assert_eq!(probe.heads_asked()[0].len(), 5);
    // Past the 50 ms idle poll, on the paused clock.
    tokio::time::advance(Duration::from_millis(60)).await;
    tailer.tick().await;
    assert_eq!(probe.calls("thread_heads"), 2);
    assert_eq!(probe.heads_asked()[1].len(), 5);
}

#[tokio::test(start_paused = true)]
async fn g2_running_threads_every_cycle_others_every_idle_poll() {
    let log = Log::new();
    let idle = log.thread("t-idle");
    idle.person("u1", "hi", "user:1").await;
    let running = log.thread("t-running");
    let _run = running.start("r1", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = manual(&probed, Duration::from_millis(50));
    let _a = subscriptions
        .subscribe(&idle.thread, Subscribe::join())
        .await
        .unwrap();
    let _b = subscriptions
        .subscribe(&running.thread, Subscribe::join())
        .await
        .unwrap();
    probe.reset();
    for _ in 0..=20 {
        tailer.tick().await;
        tokio::time::advance(Duration::from_millis(10)).await;
    }
    let asked = probe.heads_asked();
    let count = |thread: &str| {
        asked
            .iter()
            .filter(|ids| {
                ids.iter().any(|id| {
                    id.conversation_id()
                        .is_some_and(|named| named.as_str() == thread)
                })
            })
            .count()
    };
    assert_eq!(count("t-running"), 21, "every cycle");
    assert_eq!(count("t-idle"), 5, "at 0, 50, 100, 150 and 200 ms");
}

async fn g3_a_moved_thread_is_read_once_for_all_its_subscribers(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "hi", "user:1").await;
    let head = log.head().await;
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (tailer, subscriptions) = subscriptions(&probed);
    let mut subscribers = Vec::new();
    for _ in 0..3 {
        subscribers.push(
            subscriptions
                .subscribe(&log.thread, Subscribe::after(head))
                .await
                .unwrap(),
        );
    }
    probe.reset();
    log.person("u2", "again", "user:1").await;
    tailer.tick().await;
    for subscriber in &mut subscribers {
        let frames = until(subscriber, log.head().await).await;
        assert_eq!(frames[0].seq, Some(head + 1));
    }
    assert_eq!(probe.calls("events"), 1, "one read for three subscribers");
}

#[tokio::test]
async fn g5_a_wake_delivers_without_waiting_for_a_poll() {
    let log = Log::new();
    let mut settings = TailerSettings::new(Duration::from_millis(5));
    settings.idle_poll = Duration::from_secs(3600);
    settings.manual = true;
    let tailer = EventTailer::start(Arc::clone(&log.store), settings);
    let subscriptions = Subscriptions::new(
        Arc::clone(&log.store),
        tailer.clone(),
        Duration::from_millis(5),
    );
    let waking: Arc<dyn Store> = Arc::new(Waking::new(Arc::clone(&log.store), tailer.clone()));
    log.person("u1", "hi", "user:1").await;
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await;
    // The first cycle polls the thread; the next idle poll is an hour away.
    tailer.tick().await;
    log.person("u2", "not woken", "user:1").await;
    tailer.tick().await;
    assert_eq!(
        quiet(&mut subscription).await.0,
        [],
        "a write elsewhere waits for the idle poll"
    );
    let woken = log.on(waking);
    woken.person("u3", "woken", "user:1").await;
    tailer.tick().await;
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(
        frames.len(),
        4,
        "both wrapping runs, delivered on the next cycle"
    );
}

#[tokio::test(start_paused = true)]
async fn a_local_write_during_an_event_read_is_delivered_without_a_timer() {
    let log = Log::new();
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let flush = Duration::from_secs(3600);
    let tailer = EventTailer::start(Arc::clone(&store), TailerSettings::new(flush));
    let subscriptions = Subscriptions::new(store, tailer.clone(), flush);
    let woken = log.on(Arc::new(Waking::new(
        Arc::clone(&log.store),
        tailer.clone(),
    )));
    let mut stream = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    probe.hold_events(log.thread.clone());
    woken.person("u1", "first", "user:1").await;
    // The paused clock advances only when the tailer is waiting again.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(probe.calls("events"), 1);
    woken.person("u2", "second", "user:1").await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(probe.calls("events"), 1, "only one read per conversation");
    probe.release_events();
    let frames = until(&mut stream, log.head().await).await;
    assert_eq!(frames.len(), 4);
    assert_eq!(probe.calls("events"), 2);
    tailer.close().await;
}

/// Each kind of write the engine makes through `Waking` reaches a subscriber on the same pod
/// with no poll due: the loop sleeps an hour between cycles, so only a wake polls.
async fn g5_every_write_that_appends_events_wakes_the_tailer(backend: Backend) {
    let log = backend.log().await;
    let mut settings = TailerSettings::new(Duration::from_secs(3600));
    settings.idle_poll = Duration::from_secs(3600);
    let tailer = EventTailer::start(Arc::clone(&log.store), settings);
    let subscriptions = Subscriptions::new(
        Arc::clone(&log.store),
        tailer.clone(),
        Duration::from_secs(3600),
    );
    let waking: Arc<dyn Store> = Arc::new(Waking::new(Arc::clone(&log.store), tailer.clone()));
    let woken = log.on(waking);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    // After each write, its events arrive (`until` waits 5 s at most; the next poll is an
    // hour away).
    woken.request("r1", "x", Some(("u1", "go"))).await;
    until(&mut subscription, log.head().await).await;
    let mut run = woken.start_queued("r1", "x").await;
    until(&mut subscription, log.head().await).await;
    woken.emit(&mut run, &text("m1", &["Hi"])).await;
    until(&mut subscription, log.head().await).await;
    let (message, new) = support::calling(
        "m2",
        "",
        "c1",
        "delete_file",
        "{}",
        stonetread_core::RunsOn::Server,
    );
    let calls = support::call("c1", "delete_file", "m2", &["{}"]);
    woken.step(&mut run, vec![message], vec![new], &calls).await;
    until(&mut subscription, log.head().await).await;
    woken.result(&mut run, "c1", "res-1", "done").await;
    until(&mut subscription, log.head().await).await;
    woken
        .post_card(&mut run, "q2", "Which day?", &["Mon"])
        .await;
    until(&mut subscription, log.head().await).await;
    woken
        .finish(
            run,
            RunStatus::Interrupted,
            vec![support::approval("c9", "x")],
        )
        .await;
    until(&mut subscription, log.head().await).await;
    woken.person("u2", "again", "user:1").await;
    until(&mut subscription, log.head().await).await;
    woken.expire("q2").await;
    until(&mut subscription, log.head().await).await;
    woken.cancel_thread().await;
    until(&mut subscription, log.head().await).await;

    // A task update wakes an idle thread, even with no ordinary run due to start.
    let team = TeamRecord {
        thread: log.thread.validate_conversation().unwrap().clone(),
        root: "task-1".into(),
        version: 0,
        active: true,
        state: serde_json::json!({}),
    };
    let news = ThreadNews::TaskChanged {
        id: team.root.clone(),
        root_id: team.root.clone(),
        agent: "lead".into(),
        status: "running".into(),
    };
    let translator = stonetread_agui::Translator::new();
    assert!(
        woken
            .store
            .team_store()
            .unwrap()
            .save_team(team, vec![news], &|at| translator.news(at))
            .await
            .unwrap()
    );
    let frames = until(&mut subscription, log.head().await).await;
    assert_eq!(frames.len(), 3);
    assert_eq!(tailer.check_failures(), 0);
    tailer.close().await;
}

async fn g6_a_subscriber_behind_the_recent_events_reads_the_store(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut slow = subscriptions
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let mut run = log.start("r1", "assistant").await;
    log.emit(
        &mut run,
        &[RunEvent::TextStarted {
            message: "m1".into(),
        }],
    )
    .await;
    for batch in 0..5 {
        let deltas: Vec<RunEvent> = (0..500)
            .map(|n| RunEvent::TextDelta {
                message: "m1".into(),
                delta: format!("{batch}.{n} "),
            })
            .collect();
        log.emit(&mut run, &deltas).await;
        tailer.tick().await;
    }
    log.emit(
        &mut run,
        &[RunEvent::TextFinished {
            message: "m1".into(),
            incomplete: false,
        }],
    )
    .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    tailer.tick().await;
    let head = log.head().await;
    assert!(head > 2_500);
    let frames = until(&mut slow, head).await;
    let seqs: Vec<u64> = frames.iter().map(|frame| frame.seq.unwrap()).collect();
    assert_eq!(seqs, (1..=head).collect::<Vec<_>>());
    check(&[], &events(&frames), false);
    assert_eq!(tailer.check_failures(), 0);
}

async fn g7_a_subscriber_whose_next_event_was_pruned_ends(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    log.person("u2", "again", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    // After the first wrapping run: no catch-up; the next event is 3.
    let mut behind = subscriptions
        .subscribe(&log.thread, Subscribe::after(2))
        .await
        .unwrap();
    log.prune().await;
    log.person("u3", "later", "user:1").await;
    tailer.tick().await;
    let (frames, ended) = quiet(&mut behind).await;
    assert!(frames.is_empty(), "{:?}", support::types(&frames));
    assert!(ended);
}

#[tokio::test]
async fn g8_latency_on_one_pod_is_within_three_flush_intervals() {
    // The one wall-clock test: output.md promises two write cycles on one pod;
    // it allows three, so a loaded machine does not fail it.
    let log = Log::new();
    let flush = Duration::from_millis(50);
    let mut settings = TailerSettings::new(flush);
    settings.idle_poll = Duration::from_secs(1);
    let tailer = EventTailer::start(Arc::clone(&log.store), settings);
    let subscriptions = Subscriptions::new(Arc::clone(&log.store), tailer.clone(), flush);
    let mut run = log.start("r1", "assistant").await;
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await;
    log.emit(
        &mut run,
        &[RunEvent::TextStarted {
            message: "m1".into(),
        }],
    )
    .await;
    until(&mut subscription, log.head().await).await;
    let mut worst = Duration::ZERO;
    for n in 0..10 {
        tokio::time::sleep(Duration::from_millis(13)).await;
        log.emit(
            &mut run,
            &[RunEvent::TextDelta {
                message: "m1".into(),
                delta: format!("{n}"),
            }],
        )
        .await;
        let written = tokio::time::Instant::now();
        until(&mut subscription, log.head().await).await;
        worst = worst.max(written.elapsed());
    }
    assert!(worst <= flush * 3, "the slowest event took {worst:?}");
    tailer.close().await;
}

#[tokio::test(start_paused = true)]
async fn g9_a_store_read_failure_is_retried_then_reported() {
    let log = Log::new();
    for n in 0..3 {
        log.person(&format!("u{n}"), "hi", "user:1").await;
    }
    let probe = Probe::new(Arc::clone(&log.store));
    let probed: Arc<dyn Store> = probe.clone();
    let (_tailer, subscriptions) = subscriptions(&probed);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::after(2))
        .await
        .unwrap();
    probe.fail_events(4);
    let error = subscription.next().await.unwrap().unwrap_err();
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    assert_eq!(
        probe.calls("events"),
        4 + 1,
        "the start's read, then four tries"
    );
    assert!(subscription.next().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn tail_read_failure_waits_even_when_another_write_wakes_the_thread() {
    let log = Log::new();
    let mut run = log.start("run", "assistant").await;
    let probe = Probe::new(Arc::clone(&log.store));
    let store: Arc<dyn Store> = probe.clone();
    let (tailer, subs) = manual(&store, Duration::from_millis(50));
    let _subscription = subs
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    log.emit(&mut run, &text("m1", &["arrived"])).await;
    probe.reset();
    probe.fail_events(1);
    tailer.tick().await;
    assert_eq!(tailer.read_retries(), 1);
    for _ in 0..3 {
        tailer.wake(&log.thread);
        tailer.tick().await;
    }
    assert_eq!(probe.calls("events"), 1);
    tokio::time::advance(Duration::from_millis(51)).await;
    tailer.tick().await;
    assert_eq!(probe.calls("events"), 2);
    assert_eq!(tailer.read_retries(), 1);
    tailer.close().await;
}

async fn g10_an_undecodable_event_leaves_the_last_delivered_cursor_intact(backend: Backend) {
    let log = backend.log().await;
    let mut run = log.start("r1", "assistant").await;
    let n = log.head().await;
    log.emit_drafts(
        &mut run,
        vec![EventDraft::new(
            "TEXT_MESSAGE_CONTENT",
            serde_json::json!({ "type": "TEXT_MESSAGE_CONTENT" }),
        )],
    )
    .await;
    log.emit(&mut run, &text("m1", &["after"])).await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::after(n))
        .await
        .unwrap();
    loop {
        match subscription.next().await.unwrap() {
            Ok(frame) => assert!(frame.seq.is_none_or(|seq| seq <= n)),
            Err(error) => {
                assert_eq!(error.code(), ErrorCode::StoreFailed);
                assert!(error.message().contains(&format!("last safe cursor {n}")));
                break;
            }
        }
    }
    assert!(subscription.next().await.is_none());
}

async fn future_event_survives_live_after_and_join(backend: Backend) {
    let log = backend.log().await;
    let mut run = log.start("future", "assistant").await;
    let n = log.head().await;
    let (tailer, subs) = subscriptions(&log.store);
    let mut live = subs
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut live, n).await;
    let payload = serde_json::json!({"type":"FUTURE_EVENT","extra":{"v":42}});
    log.emit_drafts(
        &mut run,
        vec![EventDraft::new("FUTURE_EVENT", payload.clone())],
    )
    .await;
    log.emit(&mut run, &text("m1", &["after"])).await;
    tailer.tick().await;
    let mut after = subs
        .subscribe(&log.thread, Subscribe::after(n))
        .await
        .unwrap();
    for subscription in [&mut live, &mut after] {
        let frames = until(subscription, log.head().await).await;
        let future = frames.iter().find(|f| f.seq == Some(n + 1)).unwrap();
        assert!(future.event().unwrap().is_none());
        assert!(matches!(future.kind(),ag_ui::EventKind::Unknown(s) if s=="FUTURE_EVENT"));
        assert_eq!(future.text(), payload.to_string());
        assert!(frames.iter().any(|f| f.text().contains("after")));
    }
    for mode in [Subscribe::join(), Subscribe::after(n + 1)] {
        let mut sub = subs.subscribe(&log.thread, mode).await.unwrap();
        let frames = until(&mut sub, log.head().await).await;
        assert!(frames.iter().any(|f| f.text().contains("after")));
    }
    assert_eq!(tailer.check_failures(), 0);
}

async fn g11_a_stored_event_goes_out_as_its_stored_text(backend: Backend) {
    let log = backend.log().await;
    let mut run = log.start("r1", "assistant").await;
    let n = log.head().await;
    let payload =
        serde_json::json!({ "type": "STEP_STARTED", "stepName": "compaction", "futureField": 1 });
    log.emit_drafts(&mut run, vec![EventDraft::new("STEP_STARTED", payload)])
        .await;
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::after(n))
        .await
        .unwrap();
    let frames = until(&mut subscription, n + 1).await;
    let stored = frames.last().unwrap();
    let sse = stonetread_agui::frame(stored);
    assert!(sse.contains(r#""futureField":1"#), "{sse}");
    assert!(
        support::json(&stored.known_event())
            .get("futureField")
            .is_none()
    );
}

async fn g12_a_check_failure_is_reported_and_the_event_still_sent(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "go", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, Subscribe::join())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await;
    let captured = support::capture_errors();

    let mut run = log.start("r1", "assistant").await;
    let broken = log.drafts(
        &run,
        &[RunEvent::TextDelta {
            message: "nowhere".into(),
            delta: "x".into(),
        }],
    );
    log.emit_drafts(&mut run, broken).await;
    let bad = log.head().await;
    tailer.tick().await;
    let frames = until(&mut subscription, bad).await;
    assert_eq!(
        support::types(&frames).last(),
        Some(&"TEXT_MESSAGE_CONTENT"),
        "the event is still sent"
    );
    assert_eq!(tailer.check_failures(), 1);
    let errors = captured.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("thread=t-1"), "{errors:?}");
    assert!(errors[0].contains(&format!("seq={bad}")), "{errors:?}");
    assert!(errors[0].contains("rule="), "{errors:?}");

    // The rest of the broken run is not checked; the next run is, from a fresh seed.
    log.emit(&mut run, &text("m1", &["fine"])).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let mut next = log.start("r2", "assistant").await;
    log.emit(&mut next, &text("m2", &["fine too"])).await;
    tailer.tick().await;
    until(&mut subscription, log.head().await).await;
    assert_eq!(tailer.check_failures(), 1);
    let broken = log.drafts(
        &next,
        &[RunEvent::ToolCallFinished {
            call: "never-started".into(),
        }],
    );
    log.emit_drafts(&mut next, broken).await;
    tailer.tick().await;
    until(&mut subscription, log.head().await).await;
    assert_eq!(
        tailer.check_failures(),
        2,
        "checking again since r2's RUN_STARTED"
    );
}

async fn g13_watch_yields_each_thread_that_moved(backend: Backend) {
    let log = backend.log().await;
    let other = log.thread("t-2");
    log.person("u1", "hi", "user:1").await;
    other.person("u1", "hi", "user:1").await;
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut watch = subscriptions
        .watch(vec![log.thread.clone(), other.thread.clone()])
        .await
        .unwrap();
    log.person("u2", "again", "user:1").await;
    tailer.tick().await;
    let update = tokio::time::timeout(Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        update,
        ThreadUpdated {
            thread_id: log.thread.conversation_id().unwrap().clone(),
            last_event_seq: log.head().await,
            deleted: false,
        }
    );
    let nothing = tokio::time::timeout(Duration::from_millis(100), watch.next()).await;
    assert!(nothing.is_err(), "t-2 did not move");
    subscriptions.close();
    // Once, then the end.
    let error = watch.next().await.unwrap().unwrap_err();
    assert_eq!(error.code(), stonetread_core::ErrorCode::ShutDown);
    assert!(watch.next().await.is_none());
}

#[tokio::test]
async fn watches_report_shutdown_when_the_tailer_stops() {
    let log = Log::new();
    let (tailer, subscriptions) = subscriptions(&log.store);
    let mut empty = subscriptions.watch(vec![]).await.unwrap();
    let mut active = subscriptions.watch(vec![log.thread.clone()]).await.unwrap();
    tailer.close().await;
    for watch in [&mut empty, &mut active] {
        let std::task::Poll::Ready(Some(Err(error))) = futures::poll!(Box::pin(watch.next()))
        else {
            panic!("a watch cannot make progress after the tailer has stopped");
        };
        assert_eq!(error.code(), ErrorCode::ShutDown);
        assert!(watch.next().await.is_none());
    }
    assert!(matches!(subscriptions.watch(vec![]).await, Err(e) if e.code() == ErrorCode::ShutDown));
}

/// Which of the two entry points a racing reader calls.
#[derive(Debug, Clone, Copy)]
enum Entry {
    Inherent,
    Stream,
}

/// `next` raced against a timer of `millis` ms: `None` when the timer won and the pending call
/// was dropped.
async fn raced<T>(next: impl std::future::Future<Output = T>, millis: u64) -> Option<T> {
    tokio::select! {
        value = next => Some(value),
        () = tokio::time::sleep(Duration::from_millis(millis)) => None,
    }
}

#[tokio::test]
async fn g14_a_dropped_pending_next_loses_and_repeats_no_frame() {
    use futures::StreamExt;
    for entry in [Entry::Inherent, Entry::Stream] {
        let log = Log::new();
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
                    delta: "start ".into(),
                },
            ],
        )
        .await;
        // Every other read of events, heads, activity and runs waits 2 ms, so that timers of
        // 0 to 3 ms drop pending calls inside them.
        let probe = Probe::new(Arc::clone(&log.store));
        probe.delay_reads(2, Duration::from_millis(2));
        let probed: Arc<dyn Store> = probe.clone();
        let (tailer, subscriptions) = support::fast_subscriptions(&probed);
        let mut subscription = subscriptions
            .subscribe(&log.thread, Subscribe::join().until_idle())
            .await
            .unwrap();
        let writer = {
            let log = log.clone();
            tokio::spawn(async move {
                for burst in 0..50 {
                    let deltas: Vec<RunEvent> = (0..10)
                        .map(|n| RunEvent::TextDelta {
                            message: "m1".into(),
                            delta: format!("{burst}.{n} "),
                        })
                        .collect();
                    log.emit(&mut run, &deltas).await;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                log.emit(
                    &mut run,
                    &[RunEvent::TextFinished {
                        message: "m1".into(),
                        incomplete: false,
                    }],
                )
                .await;
                log.finish(run, RunStatus::Succeeded, vec![]).await;
            })
        };
        let mut frames = Vec::new();
        let mut dropped = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        for turn in 0_u64.. {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{entry:?}: no end within 10 s"
            );
            let millis = turn % 4;
            let next = match entry {
                Entry::Inherent => raced(subscription.next(), millis).await,
                Entry::Stream => raced(StreamExt::next(&mut subscription), millis).await,
            };
            match next {
                None => dropped += 1,
                Some(None) => break,
                Some(Some(frame)) => frames.push(frame.unwrap()),
            }
        }
        writer.await.unwrap();
        assert!(dropped > 0, "{entry:?}: the timers dropped pending calls");

        // One whole catch-up, its last frame at k; then k + 1 ..= H, each once, in order.
        let last = frames.iter().position(|frame| frame.seq.is_some()).unwrap();
        assert_eq!(
            support::types(&frames[..=last]),
            [
                "RUN_STARTED",
                "MESSAGES_SNAPSHOT",
                "STATE_SNAPSHOT",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT"
            ],
            "{entry:?}"
        );
        let k = frames[last].seq.unwrap();
        let head = log.head().await;
        let seqs: Vec<u64> = frames[last + 1..]
            .iter()
            .map(|frame| frame.seq.unwrap())
            .collect();
        assert_eq!(seqs, (k + 1..=head).collect::<Vec<_>>(), "{entry:?}");
        check(&[], &events(&frames), false);
        let (_watcher_tailer, watcher_subscriptions) = support::subscriptions(&log.store);
        let mut watcher = watcher_subscriptions
            .subscribe(&log.thread, Subscribe::beginning())
            .await
            .unwrap();
        let reference = until(&mut watcher, head).await;
        assert_eq!(
            support::digest(support::client(&[], &events(&frames)).messages()),
            support::digest(support::client(&[], &events(&reference)).messages()),
            "{entry:?}"
        );
        assert_eq!(tailer.check_failures(), 0, "{entry:?}");
        tailer.close().await;
    }
}

#[tokio::test]
async fn g15_a_dropped_pending_watch_next_loses_and_repeats_no_update() {
    use futures::StreamExt;
    for entry in [Entry::Inherent, Entry::Stream] {
        let log = Log::new();
        let threads: Vec<Log> = (0..3).map(|n| log.thread(&format!("t-{n}"))).collect();
        for thread in &threads {
            thread.person("u0", "hi", "user:1").await;
        }
        let probe = Probe::new(Arc::clone(&log.store));
        probe.delay_reads(2, Duration::from_millis(2));
        let probed: Arc<dyn Store> = probe.clone();
        let (tailer, subscriptions) = support::fast_subscriptions(&probed);
        let mut watch = subscriptions
            .watch(threads.iter().map(|thread| thread.thread.clone()).collect())
            .await
            .unwrap();
        let writer = {
            let threads = threads.clone();
            tokio::spawn(async move {
                for round in 0..30 {
                    for thread in &threads {
                        thread.person(&format!("w{round}"), "more", "user:1").await;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        };
        let mut seen: std::collections::HashMap<String, Vec<u64>> =
            std::collections::HashMap::new();
        let mut finals: Option<Vec<u64>> = None;
        let mut dropped = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        for turn in 0_u64.. {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{entry:?}: updates missing: {seen:?}"
            );
            if finals.is_none() && writer.is_finished() {
                let mut heads = Vec::new();
                for thread in &threads {
                    heads.push(thread.head().await);
                }
                finals = Some(heads);
            }
            if let Some(finals) = &finals {
                let reached = threads.iter().zip(finals).all(|(thread, last)| {
                    seen.get(thread.thread.conversation_id().unwrap().as_str())
                        .and_then(|seqs| seqs.last())
                        == Some(last)
                });
                if reached {
                    break;
                }
            }
            let millis = turn % 4;
            let next = match entry {
                Entry::Inherent => raced(watch.next(), millis).await,
                Entry::Stream => raced(StreamExt::next(&mut watch), millis).await,
            };
            match next {
                None => dropped += 1,
                Some(None) => panic!("{entry:?}: the watch ended"),
                Some(Some(update)) => {
                    let update = update.unwrap();
                    seen.entry(update.thread_id.as_str().to_owned())
                        .or_default()
                        .push(update.last_event_seq);
                }
            }
        }
        writer.await.unwrap();
        assert!(dropped > 0, "{entry:?}: the timers dropped pending calls");
        for (thread, seqs) in &seen {
            assert!(
                seqs.windows(2).all(|pair| pair[0] < pair[1]),
                "{entry:?} {thread}: {seqs:?}"
            );
        }
        tailer.close().await;
    }
}

/// Two pods on one store (the second handle): pod A runs 20 runs, pod B writes a person's
/// message during each; a subscriber on each pod from the beginning sees the same seqs `1..H`,
/// no gap, no repeat (no event seen before a lower one).
async fn g4_delivery_is_gapless_and_in_order_across_two_pods(backend: Backend) {
    let log = backend.log().await;
    let pod_b = log.on(Arc::clone(&log.second));
    let (tailer_a, subscriptions_a) = support::fast_subscriptions(&log.store);
    let (tailer_b, subscriptions_b) = support::fast_subscriptions(&log.second);
    let mut on_a = subscriptions_a
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    let mut on_b = subscriptions_b
        .subscribe(&log.thread, Subscribe::beginning())
        .await
        .unwrap();
    for n in 0..20 {
        let mut run = log.start(&format!("r{n}"), "assistant").await;
        let news = {
            let pod_b = pod_b.clone();
            tokio::spawn(async move { pod_b.person(&format!("u{n}"), "meanwhile", "user:2").await })
        };
        log.emit(&mut run, &text(&format!("m{n}"), &["a", "b", "c"]))
            .await;
        news.await.unwrap();
        log.finish(run, RunStatus::Succeeded, vec![]).await;
    }
    let head = log.head().await;
    let seqs = |frames: &[stonetread_agui::Frame]| {
        frames
            .iter()
            .map(|frame| frame.seq.unwrap())
            .collect::<Vec<_>>()
    };
    let a = until(&mut on_a, head).await;
    let b = until(&mut on_b, head).await;
    assert_eq!(seqs(&a), (1..=head).collect::<Vec<_>>());
    assert_eq!(seqs(&b), seqs(&a));
    check(&[], &events(&a), false);
    assert_eq!(tailer_a.check_failures() + tailer_b.check_failures(), 0);
}

on_both_stores!(
    g4_delivery_is_gapless_and_in_order_across_two_pods,
    g3_a_moved_thread_is_read_once_for_all_its_subscribers,
    g5_every_write_that_appends_events_wakes_the_tailer,
    g6_a_subscriber_behind_the_recent_events_reads_the_store,
    g7_a_subscriber_whose_next_event_was_pruned_ends,
    g10_an_undecodable_event_leaves_the_last_delivered_cursor_intact,
    future_event_survives_live_after_and_join,
    g11_a_stored_event_goes_out_as_its_stored_text,
    g12_a_check_failure_is_reported_and_the_event_still_sent,
    g13_watch_yields_each_thread_that_moved,
);
