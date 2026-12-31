//! Confirm a committed conversation row without bypassing a store's projection.
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::{ErrorCode, StoredMessage, output::MAX_OUTPUT_PAGE_SCAN};
use stonetread::{
    Store,
    event::EventPlan,
    prelude::*,
    store::{InputOutcome, MessageQuery, StoreFuture, ThreadInput},
    testing::ScriptedProvider,
};

struct Wrapped {
    inner: Intercept,
}

struct Intercept {
    store: Arc<dyn Store>,
    reads: Arc<AtomicUsize>,
    legacy: bool,
}

impl std::ops::Deref for Intercept {
    type Target = dyn Store;
    fn deref(&self) -> &Self::Target {
        self.store.as_ref()
    }
}

impl Store for Wrapped {
    stonetread::forward_store_methods!((inner);
        event_writes, run_state, sweeps, observers, grants, thread_admin, reads,
        maintenance, event_pages
    );

    fn supports_public_id_hint(&self) -> bool {
        !self.inner.legacy && self.inner.supports_public_id_hint()
    }
}

impl Intercept {
    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async move {
            let lose_reply = input.messages.iter().any(|m| m.content == "original");
            let stored = self.store.record_input(input, events).await?;
            if lose_reply {
                return Err(stonetread::Error::store("lost acknowledgement"));
            }
            Ok(stored)
        })
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            let Some(id) = &query.public_id_hint else {
                return self.store.messages(query).await;
            };
            assert!(query.visible_only && query.limit == Some(MAX_OUTPUT_PAGE_SCAN));
            self.reads.fetch_add(1, Ordering::Relaxed);
            if id == "unavailable" {
                return Err(stonetread::Error::store("projection unavailable"));
            }
            let mut request = query.clone();
            if self.legacy {
                // This backend only implements the original sequence and visibility filters.
                request.public_id_hint = None;
            }
            let mut rows = self.store.messages(&request).await?;
            if !self.legacy {
                assert!(rows.len() <= 1);
                assert!(
                    rows.iter()
                        .all(|r| &r.id == id && r.visible && r.for_agent.is_none())
                );
            }
            // Like an application wrapper, apply the projection after the backend's LIMIT.
            rows.retain(|r| r.id != "redacted" && r.content != "omit");
            for row in &mut rows {
                if row.id == "restricted" {
                    row.message.content = "projected".into();
                }
            }
            if id == "delete" && rows.iter().any(|row| row.id == "delete") {
                self.store.delete_thread(&query.scope, &|_| vec![]).await?;
            }
            Ok(rows)
        })
    }
}

async fn host(
    store: Arc<dyn Store>,
    legacy: bool,
    reads: &Arc<AtomicUsize>,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(Wrapped {
            inner: Intercept {
                store,
                reads: reads.clone(),
                legacy,
            },
        })
        .model_provider(ScriptedProvider::new())
        .agent(support::scripted_agent("guide", vec![]))
        .build()
        .await
}

async fn lost_reply(
    first: &Runtime,
    thread: &ThreadId,
    other: &ThreadId,
) -> anyhow::Result<Message> {
    assert!(first.public_message(thread, "notice").await?.is_none());
    first
        .append(other, [Message::user("different thread").id("notice")])
        .await?;
    first
        .append(
            thread,
            [
                Message::user("private").id("notice").for_agent("guide"),
                Message::user("targeted").id("personal").for_agent("guide"),
                Message::user("hidden").id("hidden").visible(false),
            ],
        )
        .await?;
    assert!(first.public_message(thread, "notice").await?.is_none());
    // Include both an entire hidden page and more than one visible page before the key.
    for visible in [false, true, true] {
        first
            .append(
                thread,
                (0..MAX_OUTPUT_PAGE_SCAN).map(|_| Message::user("earlier").visible(visible)),
            )
            .await?;
    }
    let note = Message::user("original")
        .id("notice")
        .author("user:editor")
        .metadata("edition", 7)
        .in_context(false);
    let error = first
        .append(thread, [note.clone()])
        .await
        .expect_err("the response was lost");
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    Ok(note)
}

async fn verify(store: Arc<dyn Store>, legacy: bool) -> anyhow::Result<()> {
    let reads = Arc::new(AtomicUsize::new(0));
    let thread = ThreadId::parse("bulletin")?;
    let other = ThreadId::parse("other")?;
    let first = host(store.clone(), legacy, &reads).await?;
    let note = lost_reply(&first, &thread, &other).await?;
    first.shutdown().await;

    let runtime = host(store, legacy, &reads).await?;
    let head = runtime
        .append(
            &thread,
            [
                Message::user("suppressed").id("redacted"),
                Message::user("private detail").id("restricted"),
                Message::assistant("last").id("delete"),
            ],
        )
        .await?;
    let collision = Message::user("changed")
        .id("notice")
        .author("user:guest")
        .metadata("edition", 8);
    assert_eq!(runtime.append(&thread, [collision]).await?, head);
    reads.store(0, Ordering::Relaxed);
    let saved = runtime
        .public_message(&thread, &note.id)
        .await?
        .expect("committed note");
    assert_eq!(reads.load(Ordering::Relaxed), if legacy { 4 } else { 1 });
    assert_eq!(saved.seq, head - 3);
    assert_eq!(saved.run_id, None);
    assert_eq!(saved.message, note);
    assert_eq!(
        runtime
            .public_message(&other, "notice")
            .await?
            .expect("other row")
            .content,
        "different thread"
    );
    for id in ["personal", "hidden", "redacted", "absent", "Notice"] {
        reads.store(0, Ordering::Relaxed);
        assert!(runtime.public_message(&thread, id).await?.is_none(), "{id}");
        assert_eq!(reads.load(Ordering::Relaxed), if legacy { 4 } else { 1 });
    }
    let redacted = runtime
        .public_message(&thread, "restricted")
        .await?
        .expect("projected row");
    assert_eq!(redacted.content, "projected");
    assert_eq!(
        runtime
            .public_message(&thread, "unavailable")
            .await
            .expect_err("read failed")
            .code(),
        ErrorCode::StoreFailed
    );
    assert_eq!(
        runtime
            .public_message(&ThreadId::from("bad thread"), "notice")
            .await
            .expect_err("bad thread")
            .code(),
        ErrorCode::InvalidId
    );
    assert_eq!(
        runtime
            .public_message(&thread, "bad id")
            .await
            .expect_err("bad key")
            .code(),
        ErrorCode::InvalidId
    );
    runtime.archive_thread(&thread).await?;
    assert_eq!(
        runtime.public_message(&thread, &note.id).await?,
        Some(saved)
    );
    // A wrapper deletes the conversation after reading the row but before returning it.
    assert_eq!(
        runtime
            .public_message(&thread, "delete")
            .await
            .expect_err("tombstone")
            .code(),
        ErrorCode::ThreadDeleted
    );
    runtime.shutdown().await;
    assert_eq!(
        runtime
            .public_message(&other, "notice")
            .await
            .expect_err("closed runtime")
            .code(),
        ErrorCode::ShutDown
    );
    Ok(())
}

#[tokio::test]
async fn public_message_on_memory() -> anyhow::Result<()> {
    verify(Arc::new(MemoryStore::new()), false).await
}

#[tokio::test]
async fn public_message_on_a_store_without_key_lookup() -> anyhow::Result<()> {
    verify(Arc::new(MemoryStore::new()), true).await
}

#[tokio::test]
async fn a_filtered_page_is_not_the_end_of_a_legacy_conversation() -> anyhow::Result<()> {
    let reads = Arc::new(AtomicUsize::new(0));
    let runtime = host(Arc::new(MemoryStore::new()), true, &reads).await?;
    let thread = ThreadId::parse("filtered")?;
    runtime
        .append(
            &thread,
            (0..MAX_OUTPUT_PAGE_SCAN).map(|_| Message::user("omit")),
        )
        .await?;
    runtime
        .append(&thread, [Message::user("kept").id("visible")])
        .await?;
    let row = runtime
        .public_message(&thread, "visible")
        .await?
        .expect("after an empty page");
    assert_eq!(row.seq, u64::from(MAX_OUTPUT_PAGE_SCAN) + 1);
    assert_eq!(reads.load(Ordering::Relaxed), 2);
    runtime.shutdown().await;
    Ok(())
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn public_message_on_mysql() -> anyhow::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_public_id").await else {
        return Ok(());
    };
    verify(Arc::new(db.store()), false).await
}
