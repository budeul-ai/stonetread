//! Public conversation messages by ID and committed assistant output by sequence.

use serde::{Deserialize, Serialize};
use stonetread_core::{
    Author, ContentPart, Error, ErrorCode, ExecutionScope, FileRef, MessageId, MessageQuery,
    Result, Role, Store, StoredMessage, ThreadId,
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

/// Committed assistant output for the trusted host. Check current reader access before
/// disclosing file references. Tool arguments, reasoning and metadata stay in the source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputMessage {
    /// Sequence number in the conversation.
    pub seq: u64,
    /// Stable message identity in the conversation.
    pub id: MessageId,
    /// The committed text, without trimming or reformatting.
    pub text: String,
    /// Ordered text and file references. Empty for plain text in `text`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<ContentPart>,
}

impl OutputMessage {
    /// Files in the order they appear in the answer.
    pub fn attachments(&self) -> impl Iterator<Item = &FileRef> {
        self.parts.iter().filter_map(ContentPart::as_file)
    }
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
    validate_limit(scan_limit)?;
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
    let messages = visible_records(store, &scope, after, end, [Role::Assistant])
        .await?
        .into_iter()
        .map(|row| OutputMessage {
            seq: row.seq,
            id: row.message.id,
            text: row.message.content,
            // A tool-call turn can contain visible progress text, but its files
            // have not been selected for the final answer.
            parts: if row.message.tool_calls.is_empty() {
                row.message.parts
            } else {
                Vec::new()
            },
        })
        .collect();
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

fn validate_limit(scan_limit: u32) -> Result<()> {
    if !(1..=MAX_OUTPUT_PAGE_SCAN).contains(&scan_limit) {
        return Err(Error::invalid_argument(format!(
            "output page scan limit must be between 1 and {MAX_OUTPUT_PAGE_SCAN}"
        )));
    }
    Ok(())
}

async fn visible_records(
    store: &dyn Store,
    scope: &ExecutionScope,
    after: u64,
    end: u64,
    roles: impl IntoIterator<Item = Role>,
) -> Result<Vec<StoredMessage>> {
    if after >= end {
        return Ok(Vec::new());
    }
    let query = MessageQuery::new(scope)
        .after_seq(after)
        .through_seq(end)
        .visible_only()
        .roles(roles);
    let mut records = store.messages(&query).await?;
    // Deletion can purge this range between the head read and the message read.
    // Losing the source must not look like a successfully scanned empty page.
    message_head(store, scope).await?;
    let mut previous = after;
    for row in &records {
        if row.seq <= previous || row.seq > end {
            return Err(Error::store("unexpected conversation message position"));
        }
        previous = row.seq;
    }
    records.retain(|row| {
        row.visible
            && row.for_agent.is_none()
            && query.roles.contains(&row.role)
            && !row.incomplete
            && (!row.content.trim().is_empty()
                || (row.tool_calls.is_empty() && row.attachments().next().is_some()))
    });
    Ok(records)
}

/// A forward or backward walk over one conversation. Persist only on the host.
/// Continuing a page checks the thread and reader and keeps the original upper bound.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MessageCursor {
    position: Position,
    snapshot: Option<Snapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Position {
    After(u64),
    Before(u64),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    thread: ThreadId,
    reader: String,
    head: u64,
}

impl MessageCursor {
    /// Walk toward newer messages, excluding `seq`. Start at zero for the oldest page.
    #[must_use]
    pub fn after(seq: u64) -> Self {
        Self {
            position: Position::After(seq),
            snapshot: None,
        }
    }

    /// Walk toward older messages, excluding `seq`. Use `u64::MAX` for the newest page.
    #[must_use]
    pub fn before(seq: u64) -> Self {
        Self {
            position: Position::Before(seq),
            snapshot: None,
        }
    }
}

/// A page of completed user and assistant messages for the trusted host.
/// Host metadata can be private. Project only authorized fields to a client.
#[derive(Clone, Debug, PartialEq)]
pub struct MessagePage {
    /// Ascending source order even when walking backward.
    pub messages: Vec<StoredMessage>,
    /// The next source range, including when this page contains no readable messages.
    pub next: Option<MessageCursor>,
}

pub(crate) async fn message_page(
    store: &dyn Store,
    thread: &ThreadId,
    by: &Author,
    cursor: MessageCursor,
    scan_limit: u32,
) -> Result<MessagePage> {
    thread.validate()?;
    by.validate()?;
    validate_limit(scan_limit)?;
    let scope = ExecutionScope::from(thread);
    let head = match message_head(store, &scope).await {
        Err(e) if e.code() == ErrorCode::ThreadNotFound && cursor.snapshot.is_none() => 0,
        result => result?,
    };
    let snapshot = cursor.snapshot.unwrap_or_else(|| Snapshot {
        thread: thread.clone(),
        reader: by.id().to_owned(),
        head,
    });
    if snapshot.thread != *thread || snapshot.reader != by.id() || snapshot.head > head {
        return Err(Error::invalid_argument("invalid conversation page cursor"));
    }
    let size = u64::from(scan_limit);
    let (after, end, next) = match cursor.position {
        Position::After(seq) if seq <= snapshot.head => {
            let end = seq.saturating_add(size).min(snapshot.head);
            (
                seq,
                end,
                (end < snapshot.head).then_some(Position::After(end)),
            )
        }
        Position::Before(seq) if seq > 0 => {
            let end = (seq - 1).min(snapshot.head);
            let after = end.saturating_sub(size);
            (
                after,
                end,
                (after > 0).then_some(Position::Before(after + 1)),
            )
        }
        _ => {
            return Err(Error::invalid_argument(
                "invalid conversation page boundary",
            ));
        }
    };
    let mut messages =
        visible_records(store, &scope, after, end, [Role::User, Role::Assistant]).await?;
    messages.retain(|row| row.tool_calls.is_empty());
    Ok(MessagePage {
        messages,
        next: next.map(|position| MessageCursor {
            position,
            snapshot: Some(snapshot),
        }),
    })
}
