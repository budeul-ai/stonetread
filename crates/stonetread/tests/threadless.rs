//! A private execution scope must stay outside all conversation-facing entry points.

mod support;

use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, observers_delivered};
use stonetread::{ErrorCode, RunRef, Store};
use stonetread::{ExecutionScope, FinishedRun, ObserverError, RunObserver, callbacks::BoxFuture};

struct ObservePrivateSummary;

impl RunObserver for ObservePrivateSummary {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        let result = if run.scope.standalone_root() == Some(&run.run_id)
            && run
                .run_summary
                .as_ref()
                .is_some_and(|summary| summary.scope == run.scope && summary.response == "draft")
        {
            Ok(())
        } else {
            Err(ObserverError::new(
                "the private run summary was not delivered",
            ))
        };
        Box::pin(std::future::ready(result))
    }
}

#[tokio::test]
async fn standalone_journal_is_inaccessible_to_conversation_operations() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new().then(Reply::text("draft"));
    let runtime = support::builder(&store, &provider)
        .agent(support::scripted_agent("wiki", vec![]))
        .observer("private_summary", ObservePrivateSummary)
        .build()
        .await?;
    let run = runtime
        .run(
            RunRequest::threadless("wiki")
                .run_id("article")
                .message(Message::user("sources").id("source")),
        )
        .await?;
    assert_eq!(run.wait().await?.text(), "draft");
    assert_eq!(run.conversation_id(), None);
    let key = RunRef::threadless("article");
    assert_eq!(run.run_ref(), key);
    assert!(
        runtime
            .run_handle(&key)
            .await?
            .messages()
            .await?
            .iter()
            .any(|message| message.content == "draft")
    );
    let scope = &key.scope;
    assert!(store.thread(scope).await?.is_none());

    let named = ThreadId::parse("article")?;
    assert!(store.thread(&ExecutionScope::from(&named)).await?.is_none());
    assert!(runtime.public_message(&named, "source").await?.is_none());
    assert_eq!(
        runtime
            .run_summaries(stonetread::RunSummaryQuery::new().threads([&named]))
            .await?,
        []
    );
    observers_delivered(&runtime).await?;
    assert_eq!(runtime.snapshot(&named).await?.messages, []);
    assert_eq!(runtime.last_event_seq(&named).await?, 0);
    assert_eq!(
        runtime
            .run_handle(&RunRef::new(&named, "article"))
            .await
            .expect_err("no named run")
            .code(),
        ErrorCode::RunNotFound
    );
    runtime
        .append(&named, [Message::user("unrelated").id("source")])
        .await?;
    assert_eq!(
        runtime
            .public_message(&named, "source")
            .await?
            .expect("public message")
            .content,
        "unrelated"
    );
    runtime.cancel_thread(&named).await?;
    runtime.delete_thread(&named).await?;
    assert_eq!(
        runtime.run_handle(&key).await?.wait().await?.text(),
        "draft"
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn cancelling_the_root_reaches_an_approval_several_continuations_later()
-> stonetread::Result<()> {
    let store = MemoryStore::new();
    let call = || Reply::call("publish", serde_json::json!({}));
    let provider = ScriptedProvider::new()
        .then(call())
        .then(call())
        .then(call());
    let runtime = support::builder(&store, &provider)
        .agent(support::scripted_agent(
            "wiki",
            vec![support::approval_tool("publish")],
        ))
        .build()
        .await?;
    let editor = Author::user("editor");
    let root = runtime
        .run(
            RunRequest::threadless("wiki")
                .run_id("revision")
                .requested_by(editor.clone()),
        )
        .await?;
    let mut current = root.clone();
    for _ in 0..2 {
        let question = current.wait().await?.pending_questions.remove(0);
        current = current
            .answer([Answer::approve(question.id)], &editor)
            .await?;
    }
    let third = current.wait().await?.pending_questions.remove(0);
    runtime
        .run_handle(&RunRef::threadless("revision"))
        .await?
        .cancel()
        .await?;
    assert_eq!(
        current
            .answer([Answer::approve(third.id)], &editor)
            .await
            .expect_err("root cancellation closed the question")
            .code(),
        ErrorCode::QuestionNotPending
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}
