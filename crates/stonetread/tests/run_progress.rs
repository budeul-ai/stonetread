//! Reconnect to a caller's run after approvals, cancellation and merging.
mod support;

use serde_json::json;
use std::time::Duration;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{RuntimeBuilder, Usage, prelude::*};

async fn resume(rt: &Runtime, request: RunRequest, by: &Author) -> anyhow::Result<()> {
    let first = rt
        .run(request.requested_by(by).message(Message::user("hold")))
        .await?;
    let original = first.run_ref();
    let mut handle = first;
    let mut refs = vec![original.clone()];
    for n in 1..=2 {
        let question = handle.wait().await?.pending_questions.remove(0);
        let progress = rt.run_progress(&original, by).await?;
        assert_eq!(progress.current.status, RunStatus::Interrupted);
        assert_eq!(progress.current.run_id, handle.run_id);
        assert_eq!(progress.origin, original);
        assert_eq!(progress.usage, Usage::new(n * 5, n * 2));
        handle = rt
            .answer_run(&handle.run_ref(), [Answer::approve(question.id)], by)
            .await?;
        refs.push(handle.run_ref());
    }
    assert_eq!(handle.wait().await?.text(), "done");
    for at in refs {
        assert_eq!(
            rt.run_progress(&at, &Author::user("other"))
                .await
                .expect_err("private")
                .code(),
            ErrorCode::RunNotFound
        );
        let progress = rt.run_progress(&at, by).await?;
        assert_eq!(progress.origin, original);
        assert_eq!(progress.agent.as_str(), "desk");
        assert_eq!(progress.current.run_ref(), handle.run_ref());
        assert_eq!(progress.current.status, RunStatus::Succeeded);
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
        .flush_interval(Duration::from_millis(2))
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
    let stopped = runtime
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(&by)
                .message(Message::user("stop")),
        )
        .await?;
    assert_eq!(stopped.wait().await?.pending_questions.len(), 1);
    runtime.cancel(&stopped.run_ref()).await?;
    let progress = runtime.run_progress(&stopped.run_ref(), &by).await?;
    assert_eq!(progress.current.status, RunStatus::Cancelled);
    assert_eq!(
        progress.current.current_status().await?,
        RunStatus::Interrupted
    );
    assert_eq!(progress.usage, Usage::new(2, 3));
    runtime.delete_thread(&thread).await?;
    assert!(runtime.run_progress(&stopped.run_ref(), &by).await.is_err());
    let standalone = runtime
        .run_progress(&RunRef::threadless("same"), &by)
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
    let progress = rt.run_progress(&first.run_ref(), &by).await?;
    assert_eq!(progress.current.status, RunStatus::Running);
    assert_eq!(progress.usage, Usage::default());
    let alias = rt.run(req("extra")).await?;
    pause.release();
    assert_eq!(first.wait().await?.text(), "done");
    assert_eq!(alias.current_status().await?, RunStatus::Merged);
    let progress = rt.run_progress(&alias.run_ref(), &by).await?;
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
    assert_eq!(
        rt.run_progress(&first.run_ref(), &by).await?.current.run_id,
        first.run_id
    );
    let reader = rt.run_progress(&later.run_ref(), &by).await?;
    assert_eq!(reader.origin, later.run_ref());
    assert_eq!(reader.usage, Usage::new(8, 3));
    rt.shutdown().await;
    Ok(())
}
