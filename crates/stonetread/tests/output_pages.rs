//! Public output paging on the built-in conversation stores.
#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use serde_json::json;
use stonetread::{
    ErrorCode, ToolCall,
    output::{MAX_OUTPUT_PAGE_SCAN, MessageCursor, OutputCursor, OutputPage},
};
use stonetread::{RuntimeBuilder, prelude::*, testing::ScriptedProvider};

fn rejected(result: stonetread::Result<OutputPage>) -> ErrorCode {
    result.unwrap_err().code()
}

async fn page_conversation(builder: RuntimeBuilder) -> anyhow::Result<()> {
    let runtime = builder
        .model_provider(ScriptedProvider::new())
        .agent(support::scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::from("output-1");
    let other = ThreadId::from("output-2");
    runtime
        .append(&other, [Message::assistant("other thread")])
        .await?;
    assert_eq!(
        rejected(runtime.read_output_page(&thread, None, 10).await),
        ErrorCode::ThreadNotFound
    );
    runtime
        .append(
            &thread,
            [
                Message::user("question"),
                Message::assistant("hidden").visible(false),
                Message::assistant("partial").incomplete(true),
                Message::reasoning("thought"),
                Message::assistant("").tool_calls([ToolCall::new(
                    "call",
                    "search",
                    "secret argument",
                )]),
                Message::tool("call", "secret tool output"),
                Message::activity("plan", serde_json::Map::new()),
                Message::assistant("  first\n")
                    .id("first")
                    .metadata("private", "internal"),
                Message::assistant("second")
                    .id("second")
                    .tool_calls([ToolCall::new("call2", "search", "secret argument")]),
            ],
        )
        .await?;

    let first = runtime.read_output_page(&thread, None, 7).await?;
    assert!(first.messages.is_empty());
    assert!(first.cursor.has_more());
    assert_eq!((first.cursor.after_seq, first.cursor.through_seq), (7, 9));
    let saved: OutputCursor = serde_json::from_str(&serde_json::to_string(&first.cursor)?)?;
    runtime
        .append(&thread, [Message::assistant("later").id("later")])
        .await?;
    assert_eq!(
        rejected(runtime.read_output_page(&other, Some(&saved), 10).await),
        ErrorCode::InvalidArgument
    );
    let page = runtime.read_output_page(&thread, Some(&saved), 10).await?;
    assert_eq!(
        serde_json::to_value(&page.messages)?,
        json!([
            {"seq": 8, "id": "first", "text": "  first\n"},
            {"seq": 9, "id": "second", "text": "second"},
        ])
    );
    assert_eq!(page.cursor.through_seq, 9);
    assert!(!page.cursor.has_more());
    let next = runtime
        .read_output_page(&thread, Some(&page.cursor), 1)
        .await?;
    assert_eq!(next.messages[0].seq, 10);
    assert_eq!(next.messages[0].text, "later");
    assert!(!next.cursor.has_more());
    let idle = runtime
        .read_output_page(&thread, Some(&next.cursor), 10)
        .await?;
    assert!(idle.messages.is_empty());
    assert_eq!(idle.cursor, next.cursor);
    for bad_limit in [0, MAX_OUTPUT_PAGE_SCAN + 1] {
        assert_eq!(
            rejected(runtime.read_output_page(&thread, None, bad_limit).await),
            ErrorCode::InvalidArgument
        );
    }
    for (after_seq, through_seq) in [(9, 8), (0, 11)] {
        let bad = OutputCursor {
            thread_id: thread.clone(),
            after_seq,
            through_seq,
        };
        assert_eq!(
            rejected(runtime.read_output_page(&thread, Some(&bad), 10).await),
            ErrorCode::InvalidArgument
        );
    }
    runtime.delete_thread(&thread).await?;
    assert_eq!(
        rejected(runtime.read_output_page(&thread, Some(&saved), 10).await),
        ErrorCode::ThreadDeleted
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn durable_output_cursor_on_memory() -> anyhow::Result<()> {
    page_conversation(Runtime::builder().store(MemoryStore::new())).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn durable_output_cursor_on_mysql() -> anyhow::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_output_paging").await else {
        return Ok(());
    };
    page_conversation(Runtime::builder().store(db.store())).await
}

async fn conversation_walk(builder: RuntimeBuilder) -> anyhow::Result<()> {
    let runtime = builder
        .model_provider(ScriptedProvider::new().then(
            stonetread::testing::Reply::text("internal progress").and_call("lookup", json!({})),
        ))
        .agent(support::scripted_agent(
            "guide",
            vec![support::approval_tool("lookup")],
        ))
        .build()
        .await?;
    let by = Author::user("reader");
    Box::pin(check_pages(&runtime, &by)).await?;
    check_latest(&runtime, &by).await?;
    check_hidden_call(&runtime, &by).await?;
    runtime.shutdown().await;
    Ok(())
}

async fn check_pages(runtime: &Runtime, by: &Author) -> anyhow::Result<()> {
    let thread = ThreadId::from("walk");
    let first = runtime
        .read_message_page(&thread, by, MessageCursor::after(0), 2)
        .await?;
    assert!(first.next.is_none() && first.messages.is_empty());
    runtime
        .append(
            &thread,
            [
                Message::user("Q")
                    .id("question")
                    .metadata("ref", "map")
                    .author("user:author"),
                Message::assistant("A").in_context(false),
                Message::user("private").for_agent("guide"),
                Message::assistant("hidden").visible(false),
                Message::assistant("partial").incomplete(true),
                Message::reasoning("secret"),
                Message::tool("id", "secret"),
                Message::assistant("Z"),
            ],
        )
        .await?;
    let read = |cursor| runtime.read_message_page(&thread, by, cursor, 2);
    let first = read(MessageCursor::after(0)).await?;
    assert_eq!(first.messages.len(), 2);
    assert_eq!(first.messages[0].metadata["ref"], "map");
    assert_eq!(first.messages[0].seq, 1);
    assert_eq!(first.messages[1].content, "A");
    let latest = read(MessageCursor::before(u64::MAX)).await?;
    assert_eq!(latest.messages.len(), 1);
    assert_eq!(latest.messages[0].seq, 8);
    let saved = serde_json::to_string(&latest.next.unwrap())?;
    let cursor: MessageCursor = serde_json::from_str(&saved)?;
    runtime.append(&thread, [Message::user("newer")]).await?;
    for (tid, reader) in [
        (ThreadId::from("other"), by.clone()),
        (thread.clone(), Author::user("other")),
    ] {
        runtime.append(&tid, []).await?;
        assert_eq!(
            runtime
                .read_message_page(&tid, &reader, cursor.clone(), 2)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    let mut older = read(cursor.clone()).await?;
    for _ in 0..2 {
        assert!(older.messages.is_empty());
        older = read(older.next.unwrap()).await?;
    }
    assert_eq!(older.messages, first.messages);
    assert!(older.next.is_none());
    let mut newer = read(first.next.unwrap()).await?;
    for _ in 0..2 {
        assert!(newer.messages.is_empty());
        newer = read(newer.next.unwrap()).await?;
    }
    assert_eq!(newer.messages, latest.messages);
    assert!(newer.next.is_none());
    assert_eq!(read(MessageCursor::before(2)).await?.messages.len(), 1);
    assert_eq!(
        read(MessageCursor::after(8)).await?.messages[0].content,
        "newer"
    );
    for bad in [MessageCursor::after(10), MessageCursor::before(0)] {
        assert_eq!(
            read(bad).await.unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
    }
    for limit in [0, MAX_OUTPUT_PAGE_SCAN + 1] {
        assert_eq!(
            runtime
                .read_message_page(&thread, by, cursor.clone(), limit)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    runtime.delete_thread(&thread).await?;
    assert_eq!(
        read(cursor).await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    Ok(())
}

#[tokio::test]
async fn reader_bound_conversation_pages_on_memory() -> anyhow::Result<()> {
    conversation_walk(Runtime::builder().store(MemoryStore::new())).await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn reader_bound_conversation_pages_on_mysql() -> anyhow::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_msg_paging").await else {
        return Ok(());
    };
    conversation_walk(Runtime::builder().store(db.store())).await
}

async fn check_latest(runtime: &Runtime, by: &Author) -> anyhow::Result<()> {
    let first = ThreadId::from("first");
    let hidden = ThreadId::from("hidden");
    runtime
        .append(
            &first,
            [Message::user("start"), Message::assistant("latest")],
        )
        .await?;
    runtime
        .append(
            &hidden,
            [
                Message::user("before"),
                Message::assistant("private").for_agent("guide"),
            ],
        )
        .await?;
    let threads = [
        hidden.clone(),
        ThreadId::from("unknown"),
        first.clone(),
        hidden.clone(),
    ];
    let pages = runtime.latest_message_pages(&threads, by).await?;
    assert_eq!(pages.len(), threads.len());
    for (thread, page) in threads.iter().zip(&pages) {
        assert_eq!(
            page,
            &runtime
                .read_message_page(thread, by, MessageCursor::before(u64::MAX), 1)
                .await?
        );
    }
    assert_eq!(pages[2].messages[0].content, "latest");
    assert!(pages[0].messages.is_empty());
    let older = pages[0].next.clone().unwrap();
    runtime.append(&hidden, [Message::user("newer")]).await?;
    assert_eq!(
        runtime
            .read_message_page(&hidden, by, older.clone(), 1)
            .await?
            .messages[0]
            .content,
        "before"
    );
    assert_eq!(
        runtime
            .read_message_page(&first, by, older, 1)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    runtime.delete_thread(&hidden).await?;
    assert_eq!(
        runtime
            .latest_message_pages(&threads, by)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted
    );
    Ok(())
}

async fn check_hidden_call(runtime: &Runtime, by: &Author) -> anyhow::Result<()> {
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "guide")
        .requested_by(by)
        .message(Message::user("help"));
    let paused = runtime.run(request).await?.wait().await?;
    assert_eq!(paused.pending_questions.len(), 1);
    assert!(
        runtime
            .stored_messages(&thread)
            .await?
            .iter()
            .any(|row| !row.tool_calls.is_empty())
    );
    let turns = runtime
        .read_message_page(&thread, by, MessageCursor::after(0), 100)
        .await?;
    assert_eq!(turns.messages.len(), 1);
    assert_eq!(turns.messages[0].content, "help");
    let tail = runtime
        .latest_message_pages(std::slice::from_ref(&thread), by)
        .await?;
    assert!(tail[0].messages.is_empty());
    assert_eq!(
        tail[0],
        runtime
            .read_message_page(&thread, by, MessageCursor::before(u64::MAX), 1)
            .await?
    );
    Ok(())
}
