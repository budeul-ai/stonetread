//! Public output paging on the built-in conversation stores.
#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use serde_json::json;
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
