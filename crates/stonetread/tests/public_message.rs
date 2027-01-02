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
    fn run<'a>(
        &'a self,
        run: &'a stonetread_core::RunRef,
    ) -> StoreFuture<'a, Option<stonetread_core::RunRecord>> {
        if run.run_id.as_str() == "filtered" {
            return Box::pin(async { Err(stonetread::Error::store("filtered run")) });
        }
        self.store.run(run)
    }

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
                let mut rows = self.store.messages(query).await?;
                rows.retain(|row| row.id != "projected-out");
                if rows.iter().any(|row| row.id == "delete-after-tail") {
                    self.store.delete_thread(&query.scope, &|_| vec![]).await?;
                }
                return Ok(rows);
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

async fn check_tail_projection(first: &Runtime) -> anyhow::Result<()> {
    let tail = ThreadId::from("tail");
    let by = Author::user("editor");
    first
        .append(
            &tail,
            [
                Message::user("previous"),
                Message::user("hidden").id("projected-out"),
            ],
        )
        .await?;
    let pages = first
        .latest_message_pages(std::slice::from_ref(&tail), &by)
        .await?;
    assert!(pages[0].messages.is_empty() && pages[0].next.is_some());
    first
        .append(&tail, [Message::user("stop").id("delete-after-tail")])
        .await?;
    assert_eq!(
        first
            .latest_message_pages(&[tail], &by)
            .await
            .expect_err("concurrent deletion")
            .code(),
        ErrorCode::ThreadDeleted
    );
    Ok(())
}

async fn verify(store: Arc<dyn Store>, legacy: bool) -> anyhow::Result<()> {
    let reads = Arc::new(AtomicUsize::new(0));
    let thread = ThreadId::parse("bulletin")?;
    let other = ThreadId::parse("other")?;
    let first = host(store.clone(), legacy, &reads).await?;
    check_tail_projection(&first).await?;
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
    check_projection(&runtime, &thread, &other).await?;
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

async fn check_projection(
    runtime: &Runtime,
    thread: &ThreadId,
    other: &ThreadId,
) -> anyhow::Result<()> {
    let projected = runtime
        .public_messages(&[
            (thread.clone(), "restricted".into()),
            (other.clone(), "notice".into()),
            (thread.clone(), "redacted".into()),
            (thread.clone(), "hidden".into()),
            (thread.clone(), "personal".into()),
            (thread.clone(), "restricted".into()),
        ])
        .await?;
    assert_eq!(
        projected[0].as_ref().expect("projected message").content,
        "projected"
    );
    assert_eq!(
        projected[1].as_ref().expect("other thread").content,
        "different thread"
    );
    assert!(projected[2..5].iter().all(Option::is_none));
    assert_eq!(projected[5], projected[0]);
    assert_eq!(
        runtime
            .public_messages(&[
                (other.clone(), "notice".into()),
                (thread.clone(), "unavailable".into())
            ])
            .await
            .expect_err("a projection error cannot return a partial page")
            .code(),
        ErrorCode::StoreFailed
    );
    // A wrapper deletes the conversation after reading the row but before returning it.
    assert_eq!(
        runtime
            .public_messages(&[
                (other.clone(), "notice".into()),
                (thread.clone(), "delete".into())
            ])
            .await
            .expect_err("batch tombstone")
            .code(),
        ErrorCode::ThreadDeleted
    );
    Ok(())
}

async fn exact_batch(store: impl Store + 'static) -> anyhow::Result<()> {
    let rt = Runtime::builder()
        .store(store)
        .model_provider(ScriptedProvider::new())
        .agent(support::scripted_agent("guide", vec![]))
        .build()
        .await?;
    assert_eq!(rt.public_messages(&[]).await?, vec![]);
    let mut keys = Vec::new();
    for i in 0..100 {
        let thread = ThreadId::from(format!("archive-{i}"));
        let id = stonetread::MessageId::from(format!("record-{i}"));
        rt.append(&thread, [Message::user(format!("copy-{i}")).id(&id)])
            .await?;
        keys.push((thread, id));
    }
    keys.reverse();
    let rows = rt.public_messages(&keys).await?;
    let by = Author::user("viewer");
    let mut threads: Vec<_> = keys.iter().map(|(thread, _)| thread.clone()).collect();
    assert_eq!(rt.latest_message_pages(&[], &by).await?, vec![]);
    let pages = rt.latest_message_pages(&threads, &by).await?;
    assert_eq!(pages.len(), rows.len());
    for (page, row) in pages.iter().zip(&rows) {
        assert_eq!(page.messages.as_slice(), row.as_slice());
        assert!(page.next.is_none());
    }
    threads.push(threads[0].clone());
    assert_eq!(
        rt.latest_message_pages(&threads, &by)
            .await
            .expect_err("more than 100")
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        rt.latest_message_pages(&[ThreadId::from("bad id")], &by)
            .await
            .expect_err("invalid thread")
            .code(),
        ErrorCode::InvalidId
    );
    assert_eq!(rows.len(), 100);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row.as_ref().expect("entry").content,
            format!("copy-{}", 99 - i)
        );
    }
    let mut pairs = vec![
        keys[0].clone(),
        keys[1].clone(),
        keys[0].clone(),
        (keys[1].0.clone(), keys[0].1.clone()),
        (ThreadId::from("unknown"), keys[1].1.clone()),
    ];
    let batch = rt.public_messages(&pairs).await?;
    assert_eq!(batch[..2], rows[..2]);
    assert_eq!(batch[0], batch[2]);
    assert!(batch[3..].iter().all(Option::is_none));
    keys.push(pairs[1].clone());
    assert_eq!(
        rt.public_messages(&keys)
            .await
            .expect_err("too many pairs")
            .code(),
        ErrorCode::InvalidArgument
    );
    pairs.push((ThreadId::from("bad thread"), "record".into()));
    assert_eq!(
        rt.public_messages(&pairs)
            .await
            .expect_err("dirty key")
            .code(),
        ErrorCode::InvalidId
    );
    rt.shutdown().await;
    assert_eq!(
        rt.public_messages(&[]).await.expect_err("closed").code(),
        ErrorCode::ShutDown
    );
    Ok(())
}

#[tokio::test]
async fn public_message_on_memory() -> anyhow::Result<()> {
    exact_batch(MemoryStore::new()).await?;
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
    exact_batch(db.store()).await?;
    verify(Arc::new(db.store()), false).await
}

#[tokio::test]
async fn projections_do_not_bypass_a_wrappers_run_filter() -> anyhow::Result<()> {
    let wrapper = Wrapped {
        inner: Intercept {
            store: Arc::new(MemoryStore::new()),
            reads: Arc::default(),
            legacy: false,
        },
    };
    let runs = [stonetread_core::RunRef::threadless("filtered")];
    assert!(wrapper.progress_rows(&runs).await.is_err());
    let by = Author::user("1");
    let run = RunRef::new("room", "filtered");
    let input = ThreadInput::new(&run.scope)
        .by(&by)
        .messages([Message::user("hello").author(&by)]);
    wrapper.record_input(input, &|_| vec![]).await?;
    let error = wrapper
        .run_event_range(&run, &by)
        .await
        .expect_err("filtered");
    assert_eq!(error.message(), "filtered run");
    Ok(())
}
