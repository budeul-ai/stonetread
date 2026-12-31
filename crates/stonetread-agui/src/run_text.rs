//! Read one foreground run's own text from its committed event range.
//! A POST may follow merges and continuations. This reader never changes run IDs.
use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll},
};

use ag_ui::{Event, event::TextMessageRole};
use futures::{Stream, StreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use stonetread_core::{
    Author, Error, ExecutionScope, MessageId, Result, RunId, RunRef, RunStatus, StoredEvent,
};

use super::{Subscriptions, deleted, read_position, retrying};
use crate::{IDLE_POLL, PAGE, PAGE_BYTES, reads::SubscriptionReads, tail::Follow, wire};

/// Position of the last applied text event. Valid only for this scope and run.
/// Event sequence numbers can jump over non-text events. A cursor grants no access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTextCursor {
    pub scope: ExecutionScope,
    pub run_id: RunId,
    pub seq: u64,
}

/// Text produced by a single run. Drafts can precede tool use and can be incomplete.
/// The host remains responsible for deciding which text a viewer may see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunTextEvent {
    /// On resume, a synthetic Start reopens an existing message without moving the cursor.
    Start {
        message_id: MessageId,
        cursor: Option<RunTextCursor>,
    },
    /// Append this fragment to the message.
    Delta {
        message_id: MessageId,
        delta: String,
        cursor: RunTextCursor,
    },
    /// Close a text message. The run can still produce more messages.
    End {
        message_id: MessageId,
        incomplete: bool,
        cursor: RunTextCursor,
    },
    /// The requested run ended. A subsequent subscription can observe its status again.
    Finished { status: RunStatus },
}

impl RunTextEvent {
    /// Persist this position only after applying this event. Keep the previous position
    /// for a synthetic Start and for Finished.
    #[must_use]
    pub fn cursor(&self) -> Option<&RunTextCursor> {
        match self {
            Self::Start { cursor, .. } => cursor.as_ref(),
            Self::Delta { cursor, .. } | Self::End { cursor, .. } => Some(cursor),
            Self::Finished { .. } => None,
        }
    }
}

/// Read-only text subscription for one foreground run. Dropping it stops observation.
pub struct RunTextStream {
    events: BoxStream<'static, Result<RunTextEvent>>,
}

impl fmt::Debug for RunTextStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunTextStream").finish_non_exhaustive()
    }
}

impl RunTextStream {
    /// Cancel safe. Errors terminate the stream without synthesizing a run outcome.
    pub async fn next(&mut self) -> Option<Result<RunTextEvent>> {
        self.events.next().await
    }
}

impl Stream for RunTextStream {
    type Item = Result<RunTextEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events.poll_next_unpin(cx)
    }
}

struct Reader {
    store: SubscriptionReads,
    follow: Follow,
    owner: String,
    cursor: RunTextCursor,
    status: RunStatus,
    through: u64,
    open: Option<MessageId>,
}

impl Reader {
    /// Read the run after observing the head. A run that committed its last event
    /// in the meantime must drain up to that event even if the head is behind.
    async fn refresh(&mut self, head: u64) -> Result<()> {
        let reference = RunRef::new(&self.cursor.scope, &self.cursor.run_id);
        let run = retrying(|| self.store.run(&reference)).await?;
        let Some(run) = run.filter(|run| {
            run.scope == self.cursor.scope
                && run.run_id == self.cursor.run_id
                && run.requested_by.as_ref().map(Author::id) == Some(self.owner.as_str())
                && run.request.team.is_none()
                && run.request.subagent_parent.is_none()
        }) else {
            // Deleting a thread can also hide all its runs.
            read_position(&self.store, &self.cursor.scope).await?;
            return Err(Error::invalid_argument("unknown run"));
        };
        self.status = run.status;
        if let Some(first) = run.first_event_seq {
            // A queued run has no start yet. Never read the thread prefix while waiting.
            if self.cursor.seq == 0 {
                self.cursor.seq = first
                    .checked_sub(1)
                    .ok_or_else(|| Error::store("invalid run start"))?;
            }
            self.through = run.last_event_seq.unwrap_or(head);
        }
        Ok(())
    }

    fn live(&self) -> Result<()> {
        if self.follow.head().tombstoned {
            return Err(deleted(&self.cursor.scope));
        }
        Ok(())
    }

    async fn page(&self, end: u64) -> Result<Vec<StoredEvent>> {
        let rows = retrying(|| {
            self.store.event_page(
                &self.cursor.scope,
                self.cursor.seq,
                Some(end),
                PAGE,
                PAGE_BYTES,
            )
        })
        .await?;
        // Recheck after the page read: a different worker could have deleted
        // the conversation before the tailer's next observation.
        read_position(&self.store, &self.cursor.scope).await?;
        if rows.is_empty()
            || rows
                .iter()
                .zip(self.cursor.seq + 1..)
                .any(|(row, expected)| row.seq != expected || row.seq > end)
        {
            return Err(Error::store("missing or pruned run text event"));
        }
        Ok(rows)
    }

    /// A cursor must name a text event in this run. Rebuild the open-message
    /// boundary using only the requested run's prefix, including incomplete ends.
    async fn resume(&mut self, after: &RunTextCursor) -> Result<()> {
        if after.scope != self.cursor.scope
            || after.run_id != self.cursor.run_id
            || after.seq <= self.cursor.seq
            || after.seq > self.through
        {
            return Err(Error::invalid_argument("invalid run text cursor"));
        }
        while self.cursor.seq < after.seq {
            self.live()?;
            for row in self.page(after.seq).await? {
                let event = self.apply(&row)?;
                if self.cursor.seq == after.seq && event.is_none() {
                    return Err(Error::invalid_argument("cursor does not identify run text"));
                }
            }
        }
        Ok(())
    }

    /// A page can include news from other participants. Keep only the run's
    /// own text. Never relay a stored payload, including its metadata or raw fields.
    fn apply(&mut self, row: &StoredEvent) -> Result<Option<RunTextEvent>> {
        self.cursor.seq = row.seq;
        if row.run_id.as_ref() != Some(&self.cursor.run_id)
            || !matches!(
                row.event_type.as_str(),
                "TEXT_MESSAGE_START" | "TEXT_MESSAGE_CONTENT" | "TEXT_MESSAGE_END"
            )
        {
            return Ok(None);
        }
        let event =
            wire::decode(&row.payload).map_err(|_| Error::store("invalid run text event"))?;
        if event.event_type().as_str() != row.event_type {
            return Err(Error::store("mismatched run text event"));
        }
        let incomplete = wire::is_incomplete(&event);
        let text = match event {
            Event::TextMessageStart(e)
                if e.role == TextMessageRole::Assistant && e.subagent_run_id.is_none() =>
            {
                let id = MessageId::parse(e.message_id.as_str())
                    .map_err(|_| Error::store("invalid run text message ID"))?;
                self.open = Some(id.clone());
                RunTextEvent::Start {
                    message_id: id,
                    cursor: Some(self.cursor.clone()),
                }
            }
            Event::TextMessageContent(e) if e.subagent_run_id.is_none() => match &self.open {
                Some(id) if id.as_str() == e.message_id.as_str() => RunTextEvent::Delta {
                    message_id: id.clone(),
                    delta: e.delta,
                    cursor: self.cursor.clone(),
                },
                _ => return Ok(None),
            },
            Event::TextMessageEnd(e) if e.subagent_run_id.is_none() => {
                match self.open.take_if(|id| id.as_str() == e.message_id.as_str()) {
                    Some(message_id) => RunTextEvent::End {
                        message_id,
                        incomplete,
                        cursor: self.cursor.clone(),
                    },
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(text))
    }

    async fn next_page(&mut self) -> Result<Option<Vec<StoredEvent>>> {
        loop {
            self.live()?;
            if self.cursor.seq < self.through {
                return self.page(self.through).await.map(Some);
            }
            if self.status.is_finished() {
                return Ok(None);
            }
            tokio::select! {
                changed = self.follow.changed() => {
                    let head = changed.ok_or_else(Error::shut_down)?;
                    if head.tombstoned {
                        return Err(deleted(&self.cursor.scope));
                    }
                    if self.status == RunStatus::Running
                        && head.running_run.as_ref() == Some(&self.cursor.run_id)
                    {
                        self.through = self.through.max(head.last_event_seq);
                    } else {
                        self.refresh(head.last_event_seq).await?;
                    }
                }
                // A queued run can be merged or cancelled without emitting an event.
                () = tokio::time::sleep(IDLE_POLL), if self.status == RunStatus::Queued => {
                    self.refresh(self.follow.head().last_event_seq).await?;
                }
            }
        }
    }
}

impl Subscriptions {
    /// Open a read-only stream for one foreground run. The application
    /// authorizes the scope and authenticates `by` before calling.
    pub async fn subscribe_run_text(
        &self,
        run: &RunRef,
        by: &Author,
        after: Option<&RunTextCursor>,
    ) -> Result<RunTextStream> {
        run.scope.validate()?;
        run.run_id.validate()?;
        if run
            .scope
            .standalone_root()
            .is_some_and(stonetread_core::ToolInvocation::is_root)
        {
            return Err(Error::invalid_argument("unknown run"));
        }
        by.validate()?;
        if self.closed.is_cancelled() || !self.tailer.is_ready() {
            return Err(Error::shut_down());
        }
        let scope = &run.scope;
        let follow = self.tailer.follow(scope, false).await?;
        let at = read_position(&self.store, scope).await?;
        let mut feed = Reader {
            store: self.store.clone(),
            follow,
            owner: by.id().to_owned(),
            cursor: RunTextCursor {
                scope: run.scope.clone(),
                run_id: run.run_id.clone(),
                seq: 0,
            },
            status: RunStatus::Queued,
            through: 0,
            open: None,
        };
        feed.refresh(at.head).await?;
        if feed.through > 0 && feed.cursor.seq < at.pruned {
            return Err(Error::invalid_argument("run text history expired"));
        }
        if let Some(after) = after {
            feed.resume(after).await?;
        }
        let closed = self.closed.clone();
        let events = async_stream::try_stream! {
            if let Some(message_id) = feed.open.clone() {
                tokio::select! {
                    biased;
                    () = closed.cancelled() => Err(Error::shut_down()),
                    state = read_position(&feed.store, &feed.cursor.scope) => state,
                }?;
                feed.live()?;
                yield RunTextEvent::Start { message_id, cursor: None };
            }
            loop {
                let page = tokio::select! {
                    biased;
                    () = closed.cancelled() => Err(Error::shut_down()),
                    page = feed.next_page() => page,
                }?;
                let Some(rows) = page else {
                    yield RunTextEvent::Finished { status: feed.status };
                    break;
                };
                for row in rows {
                    if closed.is_cancelled() {
                        Err(Error::shut_down())?;
                    }
                    feed.live()?;
                    if let Some(text) = feed.apply(&row)? {
                        yield text;
                    }
                }
            }
        };
        Ok(RunTextStream {
            events: Box::pin(events),
        })
    }
}
