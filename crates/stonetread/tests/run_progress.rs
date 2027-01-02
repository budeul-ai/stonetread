//! Reconnect to a caller's run after approvals, cancellation and merging.
mod support;

use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, RuntimeBuilder, Usage, prelude::*};
use stonetread::{
    ErrorCode, FinishedRun, ObserverError, Outcome, RunObserver, RunStatus, callbacks::BoxFuture,
};

async fn resume(rt: &Runtime, request: RunRequest, by: &Author) -> anyhow::Result<()> {
    let first = rt
        .run(request.requested_by(by).message(Message::user("hold")))
        .await?;
    let original = first.run_ref();
    let other = Author::user("other");
    let mut handle = first;
    let mut refs = vec![original.clone()];
    for n in 1..=2 {
        let question = handle.wait().await?.pending_questions.remove(0);
        let progress = rt.run_handle(&original).progress(by).await?;
        let group = rt
            .run_progress(&[
                (original.clone(), by.clone()),
                (original.clone(), other.clone()),
                (handle.run_ref(), by.clone()),
            ])
            .await?;
        assert!(group[1].is_none());
        for item in [0, 2] {
            let checked = group[item]
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("missing carrier"))?;
            assert_eq!(checked.current.run_ref(), progress.current.run_ref());
            assert_eq!(checked.origin, original);
            assert!(!checked.has_task_launch);
            assert_eq!(checked.usage, progress.usage);
        }
        assert_eq!(progress.current.status, Some(RunStatus::Interrupted));
        assert_eq!(progress.current.run_id, handle.run_id);
        assert_eq!(progress.origin, original);
        assert_eq!(progress.usage, Usage::new(n * 5, n * 2));
        handle = handle.answer([Answer::approve(question.id)], by).await?;
        refs.push(handle.run_ref());
    }
    assert_eq!(handle.wait().await?.text(), "done");
    for at in refs {
        let opened = rt.run_handle(&at);
        assert_eq!(
            opened
                .progress(&Author::user("other"))
                .await
                .expect_err("private")
                .code(),
            ErrorCode::RunNotFound
        );
        let progress = opened.progress(by).await?;
        assert_eq!(progress.origin, original);
        assert_eq!(progress.agent.as_str(), "desk");
        assert_eq!(progress.current.run_ref(), handle.run_ref());
        assert_eq!(progress.current.status, Some(RunStatus::Succeeded));
        assert_eq!(progress.usage, Usage::new(19, 7));
    }
    Ok(())
}

async fn chain(builder: RuntimeBuilder) -> anyhow::Result<()> {
    let model = ScriptedProvider::new().script(
        "desk",
        (0..2)
            .flat_map(|_| {
                [
                    Reply::call("reserve", json!({})).usage(Usage::new(5, 2)),
                    Reply::call("reserve", json!({})).usage(Usage::new(5, 2)),
                    Reply::text("done").usage(Usage::new(9, 3)),
                ]
            })
            .chain([Reply::call("reserve", json!({})).usage(Usage::new(2, 3))]),
    );
    let runtime = builder
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .tool(support::approval_tool("reserve"))
                .build()?,
        )
        .worker(crate::support::test_worker())
        .build()
        .await?;
    let by = Author::user("visitor");
    let thread = ThreadId::from("same");
    for request in [
        RunRequest::new(&thread, "desk"),
        RunRequest::threadless("desk"),
    ] {
        Box::pin(resume(&runtime, request.run_id("same"), &by)).await?;
    }
    let batch = runtime
        .run_progress(&[
            (RunRef::threadless("same"), by.clone()),
            (RunRef::new(&thread, "missing"), by.clone()),
            (RunRef::new(&thread, "same"), by.clone()),
        ])
        .await?;
    assert!(batch[1].is_none());
    assert_eq!(
        batch[0].as_ref().map(|p| &p.origin),
        Some(&RunRef::threadless("same"))
    );
    assert_eq!(
        batch[2].as_ref().map(|p| &p.origin),
        Some(&RunRef::new(&thread, "same"))
    );
    let stopped = runtime
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(&by)
                .message(Message::user("stop")),
        )
        .await?;
    assert_eq!(stopped.wait().await?.pending_questions.len(), 1);
    stopped.cancel().await?;
    let progress = stopped.progress(&by).await?;
    assert_eq!(progress.current.status, Some(RunStatus::Cancelled));
    assert_eq!(
        progress.current.current_status().await?,
        RunStatus::Interrupted
    );
    assert_eq!(progress.usage, Usage::new(2, 3));
    runtime.delete_thread(&thread).await?;
    assert!(
        runtime
            .run_progress(&[(stopped.run_ref(), by.clone())])
            .await
            .is_err()
    );
    assert!(stopped.progress(&by).await.is_err());
    let standalone = runtime
        .run_handle(&RunRef::threadless("same"))
        .progress(&by)
        .await?;
    assert_eq!(standalone.usage, Usage::new(19, 7));
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn approvals_memory() -> anyhow::Result<()> {
    Box::pin(chain(Runtime::builder().store(MemoryStore::new()))).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn approvals_mysql() -> anyhow::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_progress").await else {
        return Ok(());
    };
    Box::pin(chain(Runtime::builder().store(db.store()))).await
}

#[tokio::test]
async fn a_merged_alias_tracks_one_effective_request() -> anyhow::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("list", json!({}))
                .usage(Usage::new(1, 2))
                .pause_after(0, pause.clone()),
        )
        .then(Reply::text("done").usage(Usage::new(3, 4)));
    let tool = Tool::builder("list")
        .description("List entries")
        .input_schema(json!({"type":"object"}))
        .function(|_, _| async { Ok::<_, ToolError>("items") });
    let rt = support::builder(&MemoryStore::new(), &model)
        .agent(support::scripted_agent("desk", vec![tool]))
        .build()
        .await?;
    let by = Author::user("sam");
    let req = |id: &str| {
        RunRequest::new("room", "desk")
            .requested_by(&by)
            .run_id(id)
            .message(Message::user(id))
    };
    let first = rt.run(req("first")).await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    let progress = first.progress(&by).await?;
    assert_eq!(progress.current.status, Some(RunStatus::Running));
    assert_eq!(progress.usage, Usage::default());
    let alias = rt.run(req("extra")).await?;
    pause.release();
    assert_eq!(first.wait().await?.text(), "done");
    assert_eq!(alias.current_status().await?, RunStatus::Merged);
    let progress = alias.progress(&by).await?;
    let batch = rt.run_progress(&[(alias.run_ref(), by.clone())]).await?;
    assert_eq!(batch[0].as_ref().map(|p| &p.origin), Some(&first.run_ref()));
    assert_eq!(progress.origin, first.run_ref());
    assert_eq!(progress.current.run_ref(), first.run_ref());
    assert_eq!(progress.usage, Usage::new(4, 6));
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn nonblocking_reply_is_its_own_request() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("ask_user", json!({"question":"Which day?", "wait":false}))
        .then_text("first")
        .then(Reply::text("reader").usage(Usage::new(8, 3)));
    let rt = support::builder(&MemoryStore::new(), &model)
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .tool(stonetread::tools::ask_user())
                .build()?,
        )
        .build()
        .await?;
    let by = Author::user("sam");
    let thread = ThreadId::generate();
    let first = rt
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(&by)
                .message(Message::user("ask")),
        )
        .await?;
    let question = first.wait().await?.pending_questions.remove(0);
    assert!(!question.blocking);
    let later = rt
        .answer(&thread, [Answer::reply(question.id, json!("Mon"))], &by)
        .await?;
    assert_eq!(later.wait().await?.text(), "reader");
    assert_eq!(first.progress(&by).await?.current.run_id, first.run_id);
    let reader = later.progress(&by).await?;
    assert_eq!(reader.origin, later.run_ref());
    assert_eq!(reader.usage, Usage::new(8, 3));
    rt.shutdown().await;
    Ok(())
}

#[derive(Clone, Default)]
struct ParentStops(Arc<AtomicUsize>);

impl RunObserver for ParentStops {
    fn observe_stops(&self) -> bool {
        true
    }

    fn run_finished<'a>(
        &'a self,
        _: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if run.agent == "lead" && matches!(run.outcome, Outcome::Cancelled) {
                assert_eq!(run.messages().len(), 0);
                assert_eq!(run.requested_by, Some(Author::user("sam")));
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ObserverError::new("try once more"));
                }
            }
            Ok(())
        })
    }
}

async fn parked_parent(builder: RuntimeBuilder, clock: ClockOffset) -> anyhow::Result<()> {
    let hold = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("delegate_task", json!({"agent":"child", "task":"read"}))
                    .usage(Usage::new(5, 2)),
            ],
        )
        .script(
            "child",
            [Reply::text("private").pause_after(0, hold.clone())],
        );
    let stops = ParentStops::default();
    let rt = builder
        .model_provider(model.clone())
        .clock(clock.clone())
        .observer("desk", stops.clone())
        .manual_ticks()
        .worker(crate::support::test_worker())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .subagent(Subagent::new("child").description("Read books"))
                .build()?,
        )
        .agent(Agent::builder("child").model("scripted:child").build()?)
        .build()
        .await?;
    let owner = Author::user("sam");
    let thread = ThreadId::generate();
    let first = rt
        .run(
            RunRequest::new(&thread, "lead")
                .requested_by(&owner)
                .message(Message::user("read")),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(10), hold.entered()).await?;
    support::wait_until("parent parked", || async {
        first
            .current_status()
            .await
            .is_ok_and(|s| s == RunStatus::Succeeded)
    })
    .await;
    let pending = first.progress(&owner).await?;
    assert_eq!(pending.usage, Usage::new(5, 2));
    first.cancel().await?;
    first.cancel().await?;
    hold.release();
    let end = first.progress(&owner).await?;
    assert_eq!(end.usage, pending.usage);
    for _ in 0..3 {
        clock.advance(Duration::from_secs(2));
        rt.test_control().tick_sweep().await;
    }
    rt.shutdown().await;
    assert_eq!(
        (
            pending.current.status,
            end.current.status,
            stops.0.load(Ordering::SeqCst)
        ),
        (Some(RunStatus::Running), Some(RunStatus::Cancelled), 2)
    );
    Ok(())
}

#[tokio::test]
async fn parent_waiting_on_delegation_stops_once_and_retries() -> anyhow::Result<()> {
    let clock = ClockOffset::new();
    Box::pin(parked_parent(
        Runtime::builder().store(MemoryStore::with_clock(clock.clone())),
        clock,
    ))
    .await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_parent_waiting_on_delegation_stops_once_and_retries() -> anyhow::Result<()> {
    let clock = ClockOffset::new();
    let Some(db) =
        stonetread_store::testing::TestDatabase::create_with_clock("st_wait", clock.clone()).await
    else {
        return Ok(());
    };
    Box::pin(parked_parent(Runtime::builder().store(db.store()), clock)).await
}
