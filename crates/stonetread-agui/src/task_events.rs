//! Conversation events report task status. The private journal carries deltas and tools.
//! Completion requires both a terminal task and delivery through its last committed turn.
use std::collections::HashSet;

use ag_ui::Event;
use stonetread_core::{
    Author, Error, ErrorCode, ExecutionScope, Result, RunId, StoredEvent, Subscribe,
    SubscribeStart, ThreadId,
};

use super::{Closing, Frame, Subscription, Subscriptions, read_position, retrying};
use crate::reads::SubscriptionReads;
use crate::tail::{Follow, Logged};
use crate::{IDLE_POLL, PAGE, PAGE_BYTES, wire};

/// Reuse the store's requester, team, instance and run ownership checks. A follow-up can
/// reuse an instance, so neither the journal name nor a run ID on its own is sufficient.
struct Turns {
    scope: ExecutionScope,
    ids: HashSet<RunId>,
    terminal: bool,
    settling: bool,
}

impl Turns {
    async fn load(
        store: &SubscriptionReads,
        thread: &ThreadId,
        task_id: &str,
        by: &Author,
    ) -> Result<Self> {
        let report = store.thread_usage(thread, by).await?;
        let Some(task) = report.tasks.into_iter().find(|t| t.task_id == task_id) else {
            // Usage deliberately hides deleted threads. The subscription reports deletion.
            read_position(store, &ExecutionScope::from(thread)).await?;
            return Err(Error::invalid_argument("unknown task"));
        };
        let terminal = task.status.is_terminal();
        // Cancellation and expiry can commit before the worker has closed its last turn.
        let settling = terminal
            && report
                .runs
                .iter()
                .any(|r| r.task_id.as_deref() == Some(task_id) && !r.status.is_finished());
        Ok(Self {
            scope: ExecutionScope::standalone(&RunId::from(task.instance_id)),
            ids: task.run_ids.into_iter().collect(),
            terminal,
            settling,
        })
    }

    fn finished(&self) -> bool {
        self.terminal && !self.settling
    }
}

impl Subscriptions {
    /// Read just this requester's private turn events, without projecting a conversation.
    /// The host authenticates the requester and checks access to the thread.
    pub async fn subscribe_task(
        &self,
        thread: &ThreadId,
        task_id: &str,
        by: &Author,
        at: Subscribe,
    ) -> Result<Subscription> {
        thread.validate()?;
        by.validate()?;
        if self.closed.is_cancelled() || !self.tailer.is_ready() {
            return Err(Error::shut_down());
        }
        // Register each watch before taking its initial snapshot. The shared tailer
        // reads only heads. Read the private log with run IDs intact, one page at a time.
        let conversation = self
            .tailer
            .follow(&ExecutionScope::from(thread), false)
            .await?;
        let turns = Turns::load(&self.store, thread, task_id, by).await?;
        let journal = self.tailer.follow(&turns.scope, false).await?;
        let position = read_position(&self.store, &turns.scope).await?;
        let cursor = match at.start() {
            SubscribeStart::Beginning | SubscribeStart::Join => position.pruned,
            SubscribeStart::After(n) if (position.pruned..=position.head).contains(&n) => n,
            SubscribeStart::After(_) => return Err(Error::invalid_argument("invalid task cursor")),
        };
        let mut feed = TaskFeed {
            store: self.store.clone(),
            thread: thread.clone(),
            task_id: task_id.to_owned(),
            by: by.clone(),
            conversation,
            journal,
            turns,
            cursor,
            through: position.head,
        };
        let closed = self.closed.clone();
        let frames = async_stream::stream! {
            loop {
                let batch = tokio::select! {
                    biased;
                    () = closed.cancelled() => Err(Error::shut_down()),
                    result = feed.next_page() => result,
                };
                let rows = match batch {
                    Ok(Some(rows)) => rows,
                    Ok(None) => return,
                    Err(error) => {
                        let reason = match error.code() {
                            ErrorCode::ThreadDeleted => Closing::ThreadDeleted,
                            ErrorCode::ShutDown => Closing::Shutdown,
                            _ => {
                                yield Err(error);
                                return;
                            }
                        };
                        yield Ok(feed.closing(reason));
                        return;
                    }
                };
                for row in rows {
                    if closed.is_cancelled() || feed.conversation.head().deleted {
                        yield Ok(feed.closing(if closed.is_cancelled() { Closing::Shutdown } else { Closing::ThreadDeleted }));
                        return;
                    }
                    feed.cursor = row.seq;
                    if row.run_id.as_ref().is_some_and(|run| feed.turns.ids.contains(run)) {
                        let (logged, _) = Logged::read(&feed.turns.scope, &row);
                        let Some(kind) = logged.kind else {
                            yield Err(Error::store(format!("invalid stored task event at {}", row.seq)));
                            return;
                        };
                        yield Ok(Frame { seq: Some(row.seq), kind, payload: logged.text });
                    }
                }
            }
        };
        Ok(Subscription {
            thread_id: thread.clone(),
            frames: Box::pin(frames),
        })
    }
}

struct TaskFeed {
    store: SubscriptionReads,
    thread: ThreadId,
    task_id: String,
    by: Author,
    conversation: Follow,
    journal: Follow,
    turns: Turns,
    cursor: u64,
    through: u64,
}

impl TaskFeed {
    fn closing(&self, why: Closing) -> Frame {
        Frame::generated(
            Some(self.cursor),
            &Event::custom(
                wire::CLOSING,
                serde_json::json!({ "reason": why.reason(), "lastEventSeq": self.cursor }),
            ),
        )
    }

    async fn refresh(&mut self) -> Result<()> {
        let next = Turns::load(&self.store, &self.thread, &self.task_id, &self.by).await?;
        if next.scope != self.turns.scope {
            return Err(Error::store("task journal changed"));
        }
        self.turns = next;
        if self.turns.finished() {
            // The last private commit can be ahead of the tailer's last poll. A
            // terminal task cannot start new turns, so read its final position now.
            self.through = read_position(&self.store, &self.turns.scope).await?.head;
        }
        Ok(())
    }

    async fn next_page(&mut self) -> Result<Option<Vec<StoredEvent>>> {
        loop {
            if self.conversation.head().deleted || self.journal.head().deleted {
                return Err(super::deleted(&ExecutionScope::from(&self.thread)));
            }
            if self.cursor < self.through {
                let page = retrying(|| {
                    self.store.event_page(
                        &self.turns.scope,
                        self.cursor,
                        Some(self.through),
                        PAGE,
                        PAGE_BYTES,
                    )
                })
                .await?;
                if page.is_empty()
                    || page
                        .iter()
                        .zip(self.cursor + 1..)
                        .any(|(row, seq)| row.seq != seq)
                {
                    read_position(&self.store, &ExecutionScope::from(&self.thread)).await?;
                    return Err(Error::store("missing or pruned task event"));
                }
                // The first events of a new turn can arrive before the parent wake.
                if !self.turns.finished()
                    && page
                        .iter()
                        .filter_map(|row| row.run_id.as_ref())
                        .any(|id| !self.turns.ids.contains(id))
                {
                    self.refresh().await?;
                }
                return Ok(Some(page));
            }
            if self.turns.finished() {
                return Ok(None);
            }
            tokio::select! {
                changed = self.conversation.changed() => {
                    changed.ok_or_else(Error::shut_down)?;
                    self.refresh().await?;
                }
                changed = self.journal.changed() => {
                    let head = changed.ok_or_else(Error::shut_down)?;
                    self.through = self.through.max(head.last_event_seq);
                    if self.turns.settling {
                        self.refresh().await?;
                    }
                }
                // A queued turn may be cancelled without writing another event.
                () = tokio::time::sleep(IDLE_POLL), if self.turns.settling => self.refresh().await?,
            }
        }
    }
}
