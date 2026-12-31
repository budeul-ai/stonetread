//! `RunObserver`: it gets the Runtime, its errors are tried again, and a row an earlier process
//! left is delivered once the Runtime exists.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered};
use stonetread::{ClockOffset, Store};
use stonetread::{
    ErrorCode, FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture,
};
use support::{builder, scripted_agent, wait_until, within};

/// Starts a run of `second` when a run of `first` finished.
#[derive(Clone, Default)]
struct Chain {
    started: Arc<Mutex<Option<RunHandle>>>,
}

impl RunObserver for Chain {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let Some(thread) = run.scope.conversation_id() else {
                return Ok(());
            };
            if run.agent != "first" {
                return Ok(());
            }
            let handle = runtime
                .run(RunRequest::new(thread, "second").requested_by("user:1"))
                .await
                .map_err(ObserverError::from)?;
            *self.started.lock().unwrap() = Some(handle);
            Ok(())
        })
    }
}

#[tokio::test]
async fn an_observer_gets_the_runtime_and_can_start_a_run() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("첫째").then_text("둘째");
    let chain = Chain::default();
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("first", vec![]))
        .agent(scripted_agent("second", vec![]))
        .observer("chain", chain.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "first").message(Message::user("시작").author("user:1")))
        .await?
        .wait()
        .await?;
    observers_delivered(&runtime).await?;

    let second = chain
        .started
        .lock()
        .unwrap()
        .take()
        .expect("the observer started a run");
    let result = second.wait().await?;
    assert_eq!(result.text(), "둘째");

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Fails its first `failing` calls, then succeeds; counts them.
#[derive(Clone)]
struct Flaky {
    calls: Arc<AtomicUsize>,
    failing: usize,
}

impl RunObserver for Flaky {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call < self.failing {
                Err(ObserverError::new("the feed is down"))
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn an_observer_error_is_retried_by_the_engine() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let provider = ScriptedProvider::new().then_text("끝");
    let flaky = Flaky {
        calls: Arc::new(AtomicUsize::new(0)),
        failing: 1,
    };
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("feed", flaky.clone())
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await?;
    let control = runtime.test_control();
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("해 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    wait_until("the first try", || async {
        flaky.calls.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(store.undelivered_observers().await?, 1);

    // The first retry is due a second later (runtime.md "끝난 run 알리기").
    clock.advance(Duration::from_secs(1));
    control.tick_sweep().await;
    assert_eq!(flaky.calls.load(Ordering::SeqCst), 2);
    within("the observers", observers_delivered(&runtime)).await?;

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Reads the run's thread through the Runtime it is given.
#[derive(Clone, Default)]
struct Reader {
    read: Arc<Mutex<Vec<usize>>>,
}

impl RunObserver for Reader {
    fn run_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let Some(thread) = run.scope.conversation_id() else {
                return Ok(());
            };
            let snapshot = runtime
                .snapshot(thread)
                .await
                .map_err(ObserverError::from)?;
            self.read.lock().unwrap().push(snapshot.messages.len());
            Ok(())
        })
    }
}

#[tokio::test]
async fn an_observer_row_left_by_another_process_is_delivered_after_build() -> stonetread::Result<()>
{
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let provider = ScriptedProvider::new().then_text("끝");
    let flaky = Flaky {
        calls: Arc::new(AtomicUsize::new(0)),
        failing: usize::MAX,
    };
    // Process A finishes the run; its delivery fails, and it dies before the retry.
    let a = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("feed", flaky.clone())
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await?;
    let thread = ThreadId::generate();
    a.run(RunRequest::new(&thread, "assistant").message(Message::user("해 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    wait_until("A's try", || async {
        flaky.calls.load(Ordering::SeqCst) == 1
    })
    .await;
    a.test_control().kill().await;
    clock.advance(Duration::from_secs(2));

    // Process B starts with its background loops on: its first sweep finds the row due, maybe
    // while `build()` is still running.
    let reader = Reader::default();
    let b = builder(&store, &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .observer("feed", reader.clone())
        .clock(clock.clone())
        .build()
        .await?;
    within("B's delivery", observers_delivered(&b)).await?;
    assert_eq!(
        reader.read.lock().unwrap().as_slice(),
        [2],
        "the user's message and the answer"
    );

    b.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Counts the runs it is told about, and answers at once.
#[derive(Clone, Default)]
struct Count(Arc<AtomicUsize>);

impl RunObserver for Count {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(Ok(())))
    }
}

#[tokio::test]
async fn a_ready_observer_is_delivered_once_and_stays_delivered_after_shutdown()
-> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let count = Count::default();
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("count", count.clone())
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    within("the observers", observers_delivered(&runtime)).await?;
    assert_eq!(count.0.load(Ordering::SeqCst), 1);
    runtime.shutdown().await;
    within(
        "the observers after shutdown",
        observers_delivered(&runtime),
    )
    .await?;
    provider.assert_done();
    Ok(())
}

/// Fails every delivery with the feed database's error.
struct FeedDown;

impl RunObserver for FeedDown {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async { Err(ObserverError::new("the feed database is down")) })
    }
}

/// With a failing observer, `observers_delivered` fails at once, naming it.
#[tokio::test]
async fn observers_delivered_fails_naming_an_observer_that_failed() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("feed", FeedDown)
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let error = within("observers_delivered", observers_delivered(&runtime))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ObserverFailed);
    assert!(error.message().contains("`feed`"), "{}", error.message());
    assert!(
        error.message().contains("the feed database is down"),
        "{}",
        error.message()
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Panics in its delivery.
struct Panics {
    before_return: bool,
}

impl RunObserver for Panics {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        assert!(!self.before_return, "the feed's bug");
        Box::pin(async { panic!("the feed's bug") })
    }
}

#[tokio::test]
async fn observers_delivered_names_an_observer_that_panicked() -> stonetread::Result<()> {
    for before_return in [false, true] {
        check_observer_panic(before_return).await?;
    }
    Ok(())
}

async fn check_observer_panic(before_return: bool) -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("feed", Panics { before_return })
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let error = within("observers_delivered", observers_delivered(&runtime))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ObserverFailed);
    assert!(
        error
            .message()
            .contains("the observer panicked: the feed's bug"),
        "{}",
        error.message()
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Never ends its delivery.
struct Stuck;

impl RunObserver for Stuck {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(std::future::pending())
    }
}

/// After `shutdown()` nothing is delivered here any
/// more, so `observers_delivered` returns at once: `SHUT_DOWN` with a row left for another
/// process.
#[tokio::test]
async fn observers_delivered_returns_at_once_after_shutdown() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let store = MemoryStore::new();
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .observer("stuck", Stuck)
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(50),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    runtime.shutdown().await;
    assert_eq!(store.undelivered_observers().await?, 1, "the row is left");
    let error = within("observers_delivered", observers_delivered(&runtime))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    assert_eq!(
        error.message(),
        "this runtime has been shut down with 1 observer deliveries left; another process, or \
         this one after a restart, delivers them"
    );
    provider.assert_done();
    Ok(())
}

#[derive(Clone, Default)]
struct Stopped(Arc<AtomicUsize>);
impl RunObserver for Stopped {
    fn observe_stops(&self) -> bool {
        true
    }
    fn run_finished<'a>(
        &'a self,
        _: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            assert_eq!(run.outcome, Outcome::Cancelled);
            assert_eq!(run.run_id, "queued");
            assert_eq!(run.requested_by.as_ref().unwrap().id(), "user:1");
            assert!(run.text().is_empty());
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(ObserverError::new("try again"));
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn cancelled_before_start_retries_after_restart() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let provider = ScriptedProvider::new();
    let stops = Stopped::default();
    let ordinary = Reader::default();
    let make = || {
        builder(&store, &provider)
            .agent(scripted_agent("reader", vec![]))
            .observer("stops", stops.clone())
            .observer("ordinary", ordinary.clone())
            .clock(clock.clone())
            .manual_ticks()
            .build()
    };
    let runtime = make().await?;
    let run = RunRef::new("books", "queued");
    store
        .request_run(
            stonetread::store::NewRun {
                scope: run.scope.clone(),
                run_id: run.run_id.clone(),
                run_id_given: true,
                agent: "reader".into(),
                requested_by: Some(Author::new("user:1")),
                messages: vec![],
                request: stonetread::StoredRunRequest::default(),
                starts_after: None,
            },
            &|_| vec![],
        )
        .await?;
    runtime.run_handle(&run).await?.cancel().await?;
    runtime.run_handle(&run).await?.cancel().await?;
    assert_eq!(store.undelivered_observers().await?, 1);
    runtime.shutdown().await;
    let runtime = make().await?;
    let control = runtime.test_control();
    for _ in 0..3 {
        clock.advance(Duration::from_secs(2));
        control.tick_sweep().await;
    }
    assert_eq!(stops.0.load(Ordering::SeqCst), 2);
    assert!(ordinary.read.lock().unwrap().is_empty());
    assert_eq!(store.undelivered_observers().await?, 0);
    provider.assert_done();
    runtime.shutdown().await;
    Ok(())
}
