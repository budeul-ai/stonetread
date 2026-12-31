//! A text reader follows one foreground run within its exact scope. Stream reattachment never
//! resubmits the request or takes ownership of a different input.
mod support;

use futures::TryStreamExt;
use serde_json::json;
use std::time::Duration;
use stonetread::agui;
use stonetread::agui::RunTextEvent::{Delta, End, Finished, Start};
use stonetread::{
    ClockOffset, Store,
    model::ModelError,
    prelude::*,
    testing::{Pause, Reply, ScriptedProvider},
};
use stonetread::{
    ErrorCode, ExecutionScope, Outcome, RunStatus, agui::RunTextCursor, agui::RunTextEvent,
    agui::RunTextStream,
};
use stonetread_store::testing::TestDatabase;
use tokio::time::timeout;

async fn host(
    store: impl stonetread::IntoStore,
    model: &ScriptedProvider,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(support::scripted_agent(
            "desk",
            vec![support::approval_tool("order")],
        ))
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await
}

fn request(thread: &ThreadId, who: &Author) -> RunRequest {
    RunRequest::new(thread, "desk")
        .message(Message::user("lookup").author(who))
        .requested_by(who)
}

async fn collect(stream: RunTextStream) -> anyhow::Result<Vec<RunTextEvent>> {
    Ok(timeout(Duration::from_secs(15), stream.try_collect()).await??)
}

async fn replay(
    write: impl stonetread::IntoStore,
    read: impl stonetread::IntoStore,
) -> anyhow::Result<()> {
    let hold = Pause::new();
    let model = ScriptedProvider::new()
        .then_text("other run")
        .then(
            Reply::text("Blue")
                .in_pieces(2)
                .pause_after(1, hold.clone()),
        )
        .then_text("a later run");
    let a = host(write, &model).await?;
    let b = host(read, &model).await?;
    let t = ThreadId::generate();
    let by = Author::user("visitor");
    let original = a.run(request(&t, &by)).await?;
    original.wait().await?;
    let prior = a.last_event_seq(&t).await?;
    let run = a.run(request(&t, &by)).await?;
    hold.entered().await;
    let mut early =
        agui::subscribe_run_text(&b, &run.run_ref(), &by.clone().name("new name"), None).await?;
    let start = early.next().await.expect("start")?;
    let part = early.next().await.expect("first part")?;
    assert!(matches!(&part,Delta{delta,..} if delta=="Bl"));
    assert!(
        timeout(Duration::from_millis(20), early.next())
            .await
            .is_err()
    );
    drop(early);
    let later = agui::subscribe_run_text(&b, &run.run_ref(), &by, part.cursor()).await?;
    a.append(&t, [Message::user("unrelated news").author("writer")])
        .await?;
    hold.release();
    let rest = collect(later).await?;
    assert!(
        matches!(rest.as_slice(), [Start{cursor:None,..},Delta{delta,..},End{incomplete:false,..},Finished{status:RunStatus::Succeeded}] if delta=="ue")
    );
    assert_eq!(run.wait().await?.text(), "Blue");
    a.run(request(&t, &by)).await?.wait().await?;
    let all = collect(agui::subscribe_run_text(&b, &run.run_ref(), &by, None).await?).await?;
    assert_eq!(all[..2], [start, part]);
    assert_eq!(all[2..], rest[1..]);
    for (i, item) in all.iter().enumerate() {
        let Some(cursor) = item.cursor() else {
            continue;
        };
        assert!(cursor.seq > prior);
        let cursor = serde_json::from_str::<RunTextCursor>(&serde_json::to_string(cursor)?)?;
        let resumed =
            collect(agui::subscribe_run_text(&b, &run.run_ref(), &by, Some(&cursor)).await?)
                .await?;
        let tail = if let Start { message_id, .. } | Delta { message_id, .. } = item {
            assert_eq!(
                resumed[0],
                Start {
                    message_id: message_id.clone(),
                    cursor: None
                }
            );
            &resumed[1..]
        } else {
            &resumed
        };
        assert_eq!(tail, &all[i + 1..]);
    }

    check_invalid_cursors(
        &b,
        &by,
        all[0].cursor().expect("start cursor"),
        original.run_id,
        prior,
    )
    .await;
    assert_eq!(model.requests().len(), 3);
    b.shutdown().await;
    a.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn check_invalid_cursors(
    b: &Runtime,
    by: &Author,
    good: &RunTextCursor,
    original: RunId,
    prior: u64,
) {
    let t = &good.scope;
    let id = &good.run_id;
    let bad = [
        RunTextCursor {
            scope: ThreadId::generate().into(),
            ..good.clone()
        },
        RunTextCursor {
            run_id: original,
            ..good.clone()
        },
        RunTextCursor {
            seq: u64::MAX,
            ..good.clone()
        },
        RunTextCursor {
            seq: 0,
            ..good.clone()
        },
        RunTextCursor {
            seq: prior,
            ..good.clone()
        },
        RunTextCursor {
            seq: good.seq - 1,
            ..good.clone()
        },
    ];
    for cursor in &bad {
        assert_eq!(
            agui::subscribe_run_text(b, &RunRef::new(t, id), by, Some(cursor))
                .await
                .expect_err("invalid cursor")
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    let missing = agui::subscribe_run_text(b, &RunRef::new(t, RunId::generate()), by, None)
        .await
        .expect_err("unknown run");
    let wrong = agui::subscribe_run_text(b, &RunRef::new(t, id), &Author::user("other"), None)
        .await
        .expect_err("other requester");
    assert_eq!(missing.code(), ErrorCode::InvalidArgument);
    assert_eq!(missing.to_string(), wrong.to_string());
}

#[tokio::test]
async fn replay_and_resume() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    timeout(Duration::from_secs(20), replay(store.clone(), store)).await?
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn replay_and_resume_mysql() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_run_text").await else {
        return Ok(());
    };
    timeout(
        Duration::from_secs(60),
        replay(db.store(), db.second_store().await),
    )
    .await?
}

#[tokio::test]
async fn questions_end_the_run() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then(Reply::call("order", json!({})).reasoning("private"))
        .then_text("Reserved");
    let rt = host(MemoryStore::new(), &model).await?;
    let t = ThreadId::generate();
    let who = Author::user("requester");
    let first = rt.run(request(&t, &who)).await?;
    let Outcome::Interrupted(asks) = first.wait().await?.outcome else {
        panic!("expected approval")
    };
    let at_end = agui::subscribe_run_text(&rt, &first.run_ref(), &who, None).await?;
    let next = rt.answer(&t, [Answer::approve(&asks[0].id)], &who).await?;
    let text = collect(agui::subscribe_run_text(&rt, &next.run_ref(), &who, None).await?).await?;
    assert!(
        matches!(text.as_slice(),[Start{..},Delta{delta,..},End{incomplete:false,..},Finished{status:RunStatus::Succeeded}] if delta=="Reserved")
    );
    let stop = [Finished {
        status: RunStatus::Interrupted,
    }];
    assert_eq!(collect(at_end).await?, stop);
    assert_eq!(
        collect(agui::subscribe_run_text(&rt, &first.run_ref(), &who, None).await?).await?,
        stop
    );
    assert_eq!(model.requests().len(), 2);
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_and_failed() -> anyhow::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::text("Hello")
                .in_pieces(2)
                .pause_after(1, pause.clone()),
        )
        .then(Reply::fails(ModelError::Other("internal error".into())));
    let rt = host(MemoryStore::new(), &model).await?;
    let t = ThreadId::generate();
    let by = Author::user("visitor");
    let run = rt.run(request(&t, &by)).await?;
    timeout(Duration::from_secs(10), pause.entered()).await?;
    let stream = agui::subscribe_run_text(&rt, &run.run_ref(), &by, None).await?;
    run.cancel().await?;
    pause.release();
    let rows = collect(stream).await?;
    assert!(
        matches!(rows.as_slice(),[Start{..},Delta{delta,..},End{incomplete:true,..},Finished{status:RunStatus::Cancelled}] if delta=="He"),
        "{rows:?}"
    );
    let error = rt.run(request(&t, &by)).await?;
    assert_eq!(
        collect(agui::subscribe_run_text(&rt, &error.run_ref(), &by, None).await?).await?,
        [Finished {
            status: RunStatus::Failed
        }]
    );
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn deleted_and_shutdown() -> anyhow::Result<()> {
    for shutdown in [false, true] {
        let model = ScriptedProvider::new().then_text("complete");
        let rt = host(MemoryStore::new(), &model).await?;
        let t = ThreadId::generate();
        let by = Author::user("visitor");
        let run = rt.run(request(&t, &by)).await?;
        run.wait().await?;
        let mut stream = agui::subscribe_run_text(&rt, &run.run_ref(), &by, None).await?;
        let boundary = stream.next().await.expect("text start")?;
        let resumed = agui::subscribe_run_text(&rt, &run.run_ref(), &by, boundary.cursor()).await?;
        let unopened = agui::subscribe_run_text(&rt, &run.run_ref(), &by, None).await?;
        let code = if shutdown {
            rt.shutdown().await;
            ErrorCode::ShutDown
        } else {
            rt.delete_thread(&t).await?;
            ErrorCode::ThreadDeleted
        };
        assert_eq!(
            agui::subscribe_run_text(&rt, &run.run_ref(), &by, None)
                .await
                .expect_err("deleted or closed")
                .code(),
            code
        );
        for mut pending in [stream, resumed, unopened] {
            assert_eq!(
                pending
                    .next()
                    .await
                    .expect("closed")
                    .expect_err("no more buffered text")
                    .code(),
                code
            );
            assert!(pending.next().await.is_none());
        }
        rt.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn merged() -> anyhow::Result<()> {
    let hold = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("list", json!({})).pause_after(0, hold.clone()))
        .then_text("belongs to the original");
    let noop = Tool::builder("list")
        .description("List entries")
        .input_schema(json!({"type":"object"}))
        .function(|_, _| async { Ok::<_, ToolError>("done") });
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(support::scripted_agent("desk", vec![noop]))
        .build()
        .await?;
    let t = ThreadId::generate();
    let by = Author::user("owner");
    let first = rt.run(request(&t, &by)).await?;
    timeout(Duration::from_secs(10), hold.entered()).await?;
    let second = rt.run(request(&t, &by)).await?;
    let stream = agui::subscribe_run_text(&rt, &second.run_ref(), &by, None).await?;
    hold.release();
    assert_eq!(
        collect(stream).await?,
        [Finished {
            status: RunStatus::Merged
        }]
    );
    assert_eq!(first.wait().await?.text(), "belongs to the original");
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn stale_cursor() -> anyhow::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let model = ScriptedProvider::new().then_text("Done").then_text("Next");
    let rt = host(store.clone(), &model).await?;
    let t = ThreadId::generate();
    let by = Author::user("visitor");
    let first = rt.run(request(&t, &by)).await?;
    first.wait().await?;
    let mut slow = agui::subscribe_run_text(&rt, &first.run_ref(), &by, None).await?;
    let rows = collect(agui::subscribe_run_text(&rt, &first.run_ref(), &by, None).await?).await?;
    let cursor = rows[0].cursor();
    clock.advance(Duration::from_secs(1));
    let pruned = store
        .prune_events(&ExecutionScope::from(&t), Duration::ZERO, 100)
        .await?;
    assert!(pruned.removed > 0);
    assert_eq!(
        slow.next()
            .await
            .expect("gap")
            .expect_err("pruned while reading")
            .code(),
        ErrorCode::StoreFailed
    );
    assert!(slow.next().await.is_none());
    for after in [None, cursor] {
        assert_eq!(
            agui::subscribe_run_text(&rt, &first.run_ref(), &by, after)
                .await
                .expect_err("expired cursor")
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    let next = rt.run(request(&t, &by)).await?;
    let rows = collect(agui::subscribe_run_text(&rt, &next.run_ref(), &by, None).await?).await?;
    assert!(matches!(&rows[1],Delta{delta,..} if delta=="Next"));
    rt.shutdown().await;
    Ok(())
}
#[tokio::test]
async fn no_requester() -> anyhow::Result<()> {
    let m = ScriptedProvider::new()
        .then_text("private")
        .then_text("independent");
    let rt = host(MemoryStore::new(), &m).await?;
    let t = ThreadId::generate();
    let by = Author::user("visitor");
    let nobody = rt
        .run(RunRequest::new(&t, "desk").message(Message::user("self")))
        .await?;
    nobody.wait().await?;
    let solo = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&by)
                .message(Message::user("solo")),
        )
        .await?;
    solo.wait().await?;
    for run in [nobody, solo] {
        let err = agui::subscribe_run_text(&rt, &RunRef::new(&t, &run.run_id), &by, None)
            .await
            .expect_err("unowned run");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert_eq!(err.message(), "unknown run");
    }
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn takeover() -> anyhow::Result<()> {
    let hold = Pause::new();
    let provider = ScriptedProvider::new()
        .then(
            Reply::text("Partial")
                .in_pieces(2)
                .pause_after(2, hold.clone()),
        )
        .then_text("Restored");
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let build = || {
        support::builder(&store, &provider)
            .agent(support::scripted_agent("desk", vec![]))
            .clock(clock.clone())
            .manual_ticks()
    };
    let a = build().build().await?;
    let b = build().build().await?;
    let t = ThreadId::generate();
    let by = Author::user("reader");
    let h = a.run(request(&t, &by)).await?;
    timeout(Duration::from_secs(10), hold.entered()).await?;
    a.test_control().tick_flush().await;
    let mut old = agui::subscribe_run_text(&b, &h.run_ref(), &by, None).await?;
    let start = old.next().await.expect("first start")?;
    let part = old.next().await.expect("first piece")?;
    let again = agui::subscribe_run_text(&b, &h.run_ref(), &by, part.cursor()).await?;
    a.test_control().kill().await;
    hold.release();
    clock.advance(Duration::from_secs(17));
    b.test_control().tick_sweep().await;
    assert_eq!(
        timeout(Duration::from_secs(10), h.wait()).await??.text(),
        "Restored"
    );
    b.test_control().tick_tail().await;
    let rest = collect(old).await?;
    let replayed = collect(again).await?;
    assert!(
        matches!(&start,Start{message_id,..} if Some(&Start{message_id:message_id.clone(),cursor:None})==replayed.first())
    );
    assert_eq!(rest, replayed[1..]);
    assert!(
        matches!(rest.as_slice(), [
        .., End{incomplete:true,..}, Start{..},
        Delta{delta,..}, End{incomplete:false,..}, Finished{status:RunStatus::Succeeded}
    ] if delta=="Restored"),
        "{rest:?}"
    );
    b.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn remote_deletion() -> anyhow::Result<()> {
    let model = ScriptedProvider::new().then_text("final");
    let store = MemoryStore::new();
    let a = host(store.clone(), &model).await?;
    let b = support::builder(&store, &model)
        .agent(support::scripted_agent("desk", vec![]))
        .manual_ticks()
        .build()
        .await?;
    let t = ThreadId::generate();
    let by = Author::user("owner");
    let run = a.run(request(&t, &by)).await?;
    run.wait().await?;
    let mut paused = agui::subscribe_run_text(&b, &run.run_ref(), &by, None).await?;
    let marker = paused.next().await.expect("first event")?;
    let mut replay = agui::subscribe_run_text(&b, &run.run_ref(), &by, marker.cursor()).await?;
    a.delete_thread(&t).await?;
    // Resume checks the store even before a remote delete reaches the local tailer.
    assert_eq!(
        replay
            .next()
            .await
            .expect("closed")
            .expect_err("remote deletion")
            .code(),
        ErrorCode::ThreadDeleted
    );
    b.test_control().tick_tail().await;
    assert_eq!(
        paused
            .next()
            .await
            .expect("closed")
            .expect_err("observed deletion")
            .code(),
        ErrorCode::ThreadDeleted
    );
    a.shutdown().await;
    b.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn queued_cancellation() -> anyhow::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("first").pause_after(0, pause.clone()));
    let rt = host(MemoryStore::new(), &model).await?;
    let t = ThreadId::generate();
    let by = Author::user("other");
    let first = rt.run(request(&t, &Author::user("visitor"))).await?;
    timeout(Duration::from_secs(10), pause.entered()).await?;
    let second = rt.run(request(&t, &by)).await?;
    let stream = agui::subscribe_run_text(&rt, &second.run_ref(), &by, None).await?;
    second.cancel().await?;
    assert_eq!(
        collect(stream).await?,
        [Finished {
            status: RunStatus::Cancelled
        }]
    );
    pause.release();
    assert_eq!(first.wait().await?.text(), "first");
    rt.shutdown().await;
    Ok(())
}

struct LimitedPages {
    inner: MemoryStore,
    prior: u64,
}

impl Store for LimitedPages {
    stonetread::forward_store_methods!((inner);
        event_writes,run_state,sweeps,observers,grants,thread_admin,reads,maintenance
    );

    fn event_page<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after: u64,
        through: Option<u64>,
        _limit: u32,
        bytes: usize,
    ) -> stonetread::store::StoreFuture<'a, Vec<stonetread::event::StoredEvent>> {
        assert!(after >= self.prior, "scanned prior runs");
        self.inner.event_page(scope, after, through, 1, bytes)
    }
}

#[tokio::test]
async fn no_prior_run_reads() -> anyhow::Result<()> {
    let mut model = ScriptedProvider::new();
    for _ in 0..32 {
        model = model.then_text("earlier");
    }
    let model = model.then_text("answer");
    let store = MemoryStore::new();
    let rt = host(store.clone(), &model).await?;
    let t = ThreadId::generate();
    let by = Author::user("owner");
    for _ in 0..32 {
        rt.run(request(&t, &by)).await?.wait().await?;
    }
    let prior = rt.last_event_seq(&t).await?;
    let target = rt.run(request(&t, &by)).await?;
    target.wait().await?;
    let other = host(
        LimitedPages {
            inner: store,
            prior,
        },
        &model,
    )
    .await?;
    let full =
        collect(agui::subscribe_run_text(&other, &target.run_ref(), &by, None).await?).await?;
    let tail =
        collect(agui::subscribe_run_text(&other, &target.run_ref(), &by, full[1].cursor()).await?)
            .await?;
    assert!(
        matches!(full.as_slice(),[Start{..},Delta{delta,..},End{..},Finished{status:RunStatus::Succeeded}] if delta=="answer")
    );
    assert_eq!(tail[1..], full[2..]);
    rt.shutdown().await;
    other.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn standalone_cursor_is_bound_to_the_exact_scope() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("staff")
        .then_text("private");
    let rt = host(MemoryStore::new(), &model).await?;
    let by = Author::user("visitor");
    let room = rt.run(request(&"same".into(), &by).run_id("same")).await?;
    room.wait().await?;
    let solo = rt
        .run(
            RunRequest::threadless("desk")
                .run_id("same")
                .requested_by(&by)
                .message(Message::user("lookup").author(&by)),
        )
        .await?;
    solo.wait().await?;
    let events = collect(agui::subscribe_run_text(&rt, &solo.run_ref(), &by, None).await?).await?;
    assert!(matches!(&events[1], Delta { delta, .. } if delta=="private"));
    let saved = events[1].cursor();
    let rest = collect(agui::subscribe_run_text(&rt, &solo.run_ref(), &by, saved).await?).await?;
    assert!(matches!(rest[0], Start { cursor: None, .. }));
    assert_eq!(rest[1..], events[2..]);
    assert!(
        agui::subscribe_run_text(&rt, &room.run_ref(), &by, saved)
            .await
            .is_err()
    );
    assert!(
        agui::subscribe_run_text(&rt, &solo.run_ref(), &Author::user("other"), saved)
            .await
            .is_err()
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
