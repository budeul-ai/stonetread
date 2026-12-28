//! Public conversation messages by ID and committed assistant text by sequence.

use serde::{Deserialize, Serialize};
use stonetread_core::{
    Error, ErrorCode, ExecutionScope, MessageId, MessageQuery, Result, Role, Store, StoredMessage,
    ThreadId,
};

/// Maximum number of message sequence positions inspected in one output page.
pub const MAX_OUTPUT_PAGE_SCAN: u32 = 100;

pub(crate) async fn public_message(
    store: &dyn Store,
    thread: &ThreadId,
    id: MessageId,
) -> Result<Option<StoredMessage>> {
    thread.validate()?;
    id.validate()?;
    let mut query = MessageQuery::new(thread)
        .visible_only()
        .limit(MAX_OUTPUT_PAGE_SCAN);
    query.public_id_hint = Some(id.clone());
    // A projecting wrapper may filter an entire page after LIMIT. Without
    // exact lookups, bound the scan once and advance by source positions.
    let head = if store.supports_public_id_hint() {
        None
    } else {
        match message_head(store, &query.scope).await {
            Ok(head) => Some(head),
            Err(err) if err.code() == ErrorCode::ThreadNotFound => return Ok(None),
            Err(err) => return Err(err),
        }
    };
    let found = loop {
        if let Some(head) = head {
            if query.after_seq >= head {
                break None;
            }
            query.through_seq = Some(
                query
                    .after_seq
                    .saturating_add(u64::from(MAX_OUTPUT_PAGE_SCAN))
                    .min(head),
            );
        }
        let rows = store.messages(&query).await?;
        if rows.iter().any(|row| {
            row.seq <= query.after_seq || query.through_seq.is_some_and(|end| row.seq > end)
        }) {
            return Err(Error::store("unexpected conversation message position"));
        }
        if let Some(row) = rows
            .into_iter()
            .find(|row| row.id == id && row.visible && row.for_agent.is_none())
        {
            break Some(row);
        }
        let Some(end) = query.through_seq else {
            break None;
        };
        query.after_seq = end;
    };
    stonetread_engine::visibility::ensure_thread(store, thread).await?;
    Ok(found)
}

/// A durable position in a single conversation. Persist this after processing the page.
/// `through_seq` stays fixed until the scan of that snapshot is complete.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputCursor {
    /// The conversation the caller was authorized to read.
    pub thread_id: ThreadId,
    /// The last inspected message sequence, including positions filtered out.
    pub after_seq: u64,
    /// The last committed message sequence at the beginning of this scan.
    pub through_seq: u64,
}

impl OutputCursor {
    /// More positions remain in this snapshot, even if the last page had no output.
    #[must_use]
    pub fn has_more(&self) -> bool {
        self.after_seq < self.through_seq
    }
}

/// Human-visible assistant text. Tool arguments, reasoning and application metadata stay
/// in the source message.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputMessage {
    /// Sequence number in the conversation.
    pub seq: u64,
    /// Stable message identity in the conversation.
    pub id: MessageId,
    /// The committed text, without trimming or reformatting.
    pub text: String,
}

/// A bounded sequence range and its completed, visible assistant output.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputPage {
    /// The output messages, in sequence order.
    pub messages: Vec<OutputMessage>,
    /// Save this position when the messages have been processed.
    pub cursor: OutputCursor,
}

pub(crate) async fn read_page(
    store: &dyn Store,
    thread_id: &ThreadId,
    cursor: Option<&OutputCursor>,
    scan_limit: u32,
) -> Result<OutputPage> {
    thread_id.validate()?;
    if !(1..=MAX_OUTPUT_PAGE_SCAN).contains(&scan_limit) {
        return Err(Error::invalid_argument(format!(
            "output page scan limit must be between 1 and {MAX_OUTPUT_PAGE_SCAN}"
        )));
    }
    if let Some(cursor) = cursor
        && (&cursor.thread_id != thread_id || cursor.after_seq > cursor.through_seq)
    {
        return Err(Error::invalid_argument(
            "invalid cursor for this conversation",
        ));
    }
    let scope = ExecutionScope::from(thread_id);
    let head = message_head(store, &scope).await?;
    if cursor.is_some_and(|cursor| cursor.through_seq > head) {
        return Err(Error::invalid_argument(
            "output cursor is ahead of the stored conversation",
        ));
    }
    let after = cursor.map_or(0, |cursor| cursor.after_seq);
    let through = cursor
        .filter(|cursor| cursor.has_more())
        .map_or(head, |cursor| cursor.through_seq);
    // Conversation message sequences are gap-free and retained until thread deletion.
    // Restrict the source range before filtering, so a hidden-only page still advances.
    let end = after.saturating_add(u64::from(scan_limit)).min(through);
    let messages = if after == end {
        Vec::new()
    } else {
        let query = MessageQuery::new(&scope)
            .after_seq(after)
            .through_seq(end)
            .visible_only()
            .roles([Role::Assistant]);
        let records = store.messages(&query).await?;
        // Deletion can purge this range between the head read and the message read.
        // Losing the source must not look like a successfully scanned empty page.
        message_head(store, &scope).await?;
        records
            .into_iter()
            .filter(|row| !row.message.incomplete && !row.message.content.trim().is_empty())
            .map(|row| OutputMessage {
                seq: row.seq,
                id: row.message.id,
                text: row.message.content,
            })
            .collect()
    };
    Ok(OutputPage {
        messages,
        cursor: OutputCursor {
            thread_id: thread_id.clone(),
            after_seq: end,
            through_seq: through,
        },
    })
}

async fn message_head(store: &dyn Store, scope: &ExecutionScope) -> Result<u64> {
    let thread = store
        .thread(scope)
        .await?
        .ok_or_else(|| Error::thread_not_found(scope))?;
    if thread.deleted_at.is_some() {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            "the output conversation has been deleted",
        ));
    }
    Ok(thread.last_message_seq)
}
