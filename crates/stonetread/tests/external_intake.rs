//! External deliveries use a source key; the framework generates the run and message IDs.
mod support;

use stonetread::agui;
use stonetread::{ErrorCode, ExternalMessage};
use stonetread::{
    IntoStore, Role, RunSummaryQuery,
    prelude::*,
    testing::{Pause, Reply, ScriptedProvider},
};
use stonetread_store::testing::TestDatabase;
use support::{scripted_agent, within};

async fn host(store: impl IntoStore, model: &ScriptedProvider) -> anyhow::Result<Runtime> {
    Ok(Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![]))
        .agent(scripted_agent("reviewer", vec![]))
        .build()
        .await?)
}

async fn shared_receipt(
    first_store: impl IntoStore,
    second_store: impl IntoStore,
) -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("first answer")
        .then_text("other source")
        .then_text("other scope");
    let first = host(first_store, &model).await?;
    let second = host(second_store, &model).await?;
    let thread = ThreadId::from("intake-room");
    let owner = Author::user("sam").name("Original");
    let event = || ExternalMessage::new("jobs:api", "42", "list my tasks");

    // Two callers submit the same event without coordinating or sharing a run ID.
    let (left, right) = tokio::try_join!(
        first.accept_message(&thread, "assistant", &owner, event()),
        second.accept_message(&thread, "assistant", &owner, event()),
    )?;
    assert_ne!(left.replayed, right.replayed);
    assert_eq!(left.message_seq, right.message_seq);
    assert_eq!(left.run.run_ref(), right.run.run_ref());
    assert_ne!(left.run.run_id.as_str(), "42");
    within("concurrent intake response", left.run.wait()).await?;
    let original = left.run.run_ref();
    first.shutdown().await;

    // The caller that lost the first response retries on another Runtime. Display names
    // may change; the authenticated identity and the original persisted message may not.
    let renamed = Author::user("sam").name("Updated");
    let replay = second
        .accept_message(&thread, "assistant", &renamed, event())
        .await?;
    assert!(replay.replayed);
    assert_eq!(replay.message_seq, left.message_seq);
    assert_eq!(replay.run.run_ref(), original);

    let transcript = second.stored_messages(&thread).await?;
    let users: Vec<_> = transcript
        .iter()
        .filter(|row| row.role == Role::User)
        .collect();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].seq, replay.message_seq);
    assert_eq!(users[0].author.as_ref(), Some(&owner));
    assert_eq!(users[0].content, "list my tasks");

    let other = Author::user("other");
    for (agent, by, body) in [
        ("assistant", &owner, "list my tasks "),
        ("reviewer", &owner, "list my tasks"),
        ("assistant", &other, "list my tasks"),
    ] {
        let failure = second
            .accept_message(
                &thread,
                agent,
                by,
                ExternalMessage::new("jobs:api", "42", body),
            )
            .await
            .expect_err("reusing the external key with a different admission fails");
        assert_eq!(failure.code(), ErrorCode::InvalidArgument);
    }
    assert_eq!(
        second.stored_messages(&thread).await?.len(),
        transcript.len()
    );
    assert_eq!(model.requests().len(), 1);
    assert_eq!(
        second
            .run_summaries(RunSummaryQuery::new().threads([thread.clone()]))
            .await?
            .len(),
        1
    );

    // Naive 'source:key' concatenation would collide with the first event.
    let other_source = second
        .accept_message(
            &thread,
            "assistant",
            &owner,
            ExternalMessage::new("jobs", "api:42", "list my tasks"),
        )
        .await?;
    assert!(!other_source.replayed);
    assert_ne!(other_source.run.run_ref(), original);
    assert!(other_source.message_seq > replay.message_seq);
    within("distinct source", other_source.run.wait()).await?;

    let separate = ThreadId::from("another-room");
    let scoped = second
        .accept_message(&separate, "assistant", &owner, event())
        .await?;
    assert!(!scoped.replayed);
    assert_eq!(scoped.message_seq, 1);
    assert_ne!(scoped.run.run_ref(), original);
    within("distinct scope", scoped.run.wait()).await?;
    model.assert_done();
    second.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn memory_deliveries_replay_across_runtimes() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    Box::pin(shared_receipt(store.clone(), store)).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_deliveries_replay_across_pools() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_intake_receipt").await else {
        return Ok(());
    };
    Box::pin(shared_receipt(db.store(), db.second_store().await)).await
}

async fn absorbed_reservation(store: impl IntoStore) -> anyhow::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("busy").pause_after(0, pause.clone()))
        .then_text("both external messages");
    let runtime = host(store, &model).await?;
    let thread = ThreadId::from("queued-input");
    let owner = Author::user("sam");
    // A different requester holds this conversation so the next two deliveries queue.
    let busy = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .requested_by(Author::user("other"))
                .message(Message::user("hold the conversation")),
        )
        .await?;
    within("unrelated run starts", pause.entered()).await;
    let first = runtime
        .accept_message(
            &thread,
            "assistant",
            &owner,
            ExternalMessage::new("inbox", "41", "original"),
        )
        .await?;
    let follow_up = || ExternalMessage::new("inbox", "42", "follow-up");
    let next = runtime
        .accept_message(&thread, "assistant", &owner, follow_up())
        .await?;
    assert!(!first.replayed && !next.replayed);
    assert!(next.message_seq > first.message_seq);
    assert_eq!(first.run.run_ref(), next.run.run_ref());
    assert_ne!(busy.run_ref(), next.run.run_ref());

    pause.release();
    within("blocker ends", busy.wait()).await?;
    within("absorbing run ends", next.run.wait()).await?;
    let replay = runtime
        .accept_message(&thread, "assistant", &owner, follow_up())
        .await?;
    assert!(replay.replayed);
    assert_eq!(replay.message_seq, next.message_seq);
    assert_eq!(replay.run.run_ref(), next.run.run_ref());
    assert_eq!(model.requests().len(), 2);
    let transcript = runtime.stored_messages(&thread).await?;
    let at_seq = |seq| {
        transcript
            .iter()
            .find(|row| row.seq == seq)
            .map(|row| row.content.as_str())
    };
    assert_eq!(at_seq(first.message_seq), Some("original"));
    assert_eq!(at_seq(next.message_seq), Some("follow-up"));
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn memory_intake_tracks_the_absorbing_run() -> anyhow::Result<()> {
    absorbed_reservation(MemoryStore::new()).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_intake_tracks_the_absorbing_run() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_intake_queued").await else {
        return Ok(());
    };
    absorbed_reservation(db.store()).await
}

#[tokio::test]
async fn invalid_external_keys_do_not_create_messages_or_call_the_model() -> anyhow::Result<()> {
    let model = ScriptedProvider::new();
    let runtime = host(MemoryStore::new(), &model).await?;
    let thread = ThreadId::from("invalid");
    let owner = Author::user("sam");
    for (source, key) in [("", "key"), ("source", ""), ("source", "two words")] {
        let failure = runtime
            .accept_message(
                &thread,
                "assistant",
                &owner,
                ExternalMessage::new(source, key, "hello"),
            )
            .await
            .expect_err("invalid key rejected");
        assert_eq!(failure.code(), ErrorCode::InvalidId);
    }
    assert_eq!(runtime.stored_messages(&thread).await?.len(), 0);
    assert_eq!(model.requests().len(), 0);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn external_key_coexists_with_agui_request_and_history_keys() -> anyhow::Result<()> {
    use serde_json::json;

    let model = ScriptedProvider::new()
        .then_text("web reply")
        .then_text("external reply");
    let runtime = host(MemoryStore::new(), &model).await?;
    let thread = ThreadId::from("mixed");
    let owner = Author::user("sam");
    // The web uses "k" for its stable request as well as its user message. Its history
    // echo may change the display text; external updates with the same source key may not.
    let web_request = |text: &str| {
        let mut input = support::request(
            &thread,
            json!([{"id":"k","role":"user","content":text}]),
            json!([]),
            json!([]),
        );
        input.run_id = "k".into();
        input
    };
    for text in ["web event", "displayed web history"] {
        let mut subscription =
            agui::respond_run(&runtime, &thread, "assistant", &web_request(text), &owner).await?;
        within("web admission or replay", async {
            while let Some(frame) = subscription.next().await {
                if let stonetread::agui::Event::RunError(error) = frame?.known_event() {
                    anyhow::bail!("web replay failed: {error:?}");
                }
            }
            anyhow::Ok(())
        })
        .await?;
    }
    let receipt = runtime
        .accept_message(
            &thread,
            "assistant",
            &owner,
            ExternalMessage::new("http", "k", "external event"),
        )
        .await?;
    assert!(!receipt.replayed);
    within("external answer", receipt.run.wait()).await?;
    let inputs: Vec<_> = runtime
        .stored_messages(&thread)
        .await?
        .into_iter()
        .filter(|row| row.role == Role::User)
        .map(|row| row.message.content)
        .collect();
    assert_eq!(inputs, ["web event", "external event"]);
    assert_eq!(model.requests().len(), 2);
    runtime.shutdown().await;
    Ok(())
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_receipt_write_failure_rolls_back_message_and_reserved_run() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_intake_rollback").await else {
        return Ok(());
    };
    let store = db.store();
    let model = ScriptedProvider::new().then_text("committed");
    let runtime = host(store.clone(), &model).await?;
    let thread = ThreadId::from("rollback");
    let owner = Author::user("sam");
    let event = || ExternalMessage::new("chat", "msg-1", "hello");

    // Fail at the receipt insert, after both the input message and the run are reserved.
    sqlx::raw_sql(
        "CREATE TRIGGER reject_receipt BEFORE INSERT ON st_response_receipts
        FOR EACH ROW SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'fixture receipt failure'",
    )
    .execute(store.pool())
    .await?;
    let failed = runtime
        .accept_message(&thread, "assistant", &owner, event())
        .await;
    assert!(failed.is_err());
    assert_eq!(runtime.stored_messages(&thread).await?.len(), 0);
    assert_eq!(
        runtime
            .run_summaries(RunSummaryQuery::new().threads([thread.clone()]))
            .await?
            .len(),
        0
    );
    assert_eq!(model.requests().len(), 0);
    sqlx::raw_sql("DROP TRIGGER reject_receipt")
        .execute(store.pool())
        .await?;

    let retry = runtime
        .accept_message(&thread, "assistant", &owner, event())
        .await?;
    assert!(!retry.replayed);
    assert_eq!(retry.message_seq, 1);
    within("rolled-back event can be admitted again", retry.run.wait()).await?;
    let replay = runtime
        .accept_message(&thread, "assistant", &owner, event())
        .await?;
    assert!(replay.replayed);
    assert_eq!(retry.run.run_ref(), replay.run.run_ref());
    assert_eq!(model.requests().len(), 1);
    runtime.shutdown().await;
    Ok(())
}
