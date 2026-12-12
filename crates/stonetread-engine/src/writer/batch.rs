//! Event batches never overlap. A failed cycle retries each run with the
//! original fence and drafts, without blocking unrelated slots.

use super::{Completion, Done, Failure, Key, RunWriter, Waiters};
use std::time::Duration;
use stonetread_core::{Error, ErrorCode, EventBatch, EventRange, Fenced, Result};
use tokio::sync::oneshot;

impl RunWriter {
    /// A tick: one write cycle now, or as soon as the one in flight is back (rule 2).
    pub(super) fn request_cycle(&mut self, elapsed: Duration, done: Option<oneshot::Sender<()>>) {
        if self.cycling {
            let owed = self.owed.get_or_insert((Duration::ZERO, Vec::new()));
            owed.0 += elapsed;
            owed.1.extend(done);
            return;
        }
        self.cycle(elapsed, done.into_iter().collect());
    }

    fn cycle(&mut self, elapsed: Duration, done: Vec<oneshot::Sender<()>>) {
        let tag = if done.is_empty() {
            None
        } else {
            self.next_tag += 1;
            self.waiters
                .insert(self.next_tag, Waiters { open: 1, done });
            Some(self.next_tag)
        };
        for key in self.order.clone() {
            if let Some(slot) = self.slots.get_mut(&key) {
                let outs = slot.throttle.tick(elapsed);
                self.release(&key, outs);
            }
        }
        let mut batches = Vec::new();
        for key in self.order.clone() {
            if self.advance(&key, tag) {
                continue;
            }
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            if slot.busy || slot.refused {
                continue;
            }
            // The batch is taken: a merge ends here.
            if let Some(event) = slot.merge.take() {
                slot.translate(&*self.jobs.translator, &key, &event);
            }
            let events = slot.take_drafts_ahead();
            if events.is_empty() {
                continue;
            }
            slot.busy = true;
            batches.push(EventBatch {
                run: key.0,
                fence: slot.fence,
                events,
            });
        }
        self.resolve_rooms();
        if batches.is_empty() {
            // A cycle with no batch makes no store call (core W6).
            self.close_tag(tag);
            return;
        }
        self.open_tag(tag);
        self.cycling = true;
        let jobs = self.jobs.clone();
        let done_tx = self.done_tx.clone();
        let call = batches.clone();
        self.jobs.tracker.spawn(async move {
            let store = jobs.store.clone();
            let result = tokio::select! {
                result = jobs.try_once(async move { store.flush_events(call).await }, false, None) => result,
                () = jobs.stop.cancelled() => Err(Error::store("the engine shut down")),
            };
            let _ = done_tx.send(Done::Cycle {
                tag,
                batches,
                result,
            });
        });
        self.close_tag(tag);
    }

    pub(super) fn finish_cycle(
        &mut self,
        tag: Option<u64>,
        batches: Vec<EventBatch>,
        result: Result<Vec<Fenced<EventRange>>>,
    ) {
        self.cycling = false;
        match result {
            Ok(results) if results.len() == batches.len() => {
                for (batch, result) in batches.into_iter().zip(results) {
                    self.settle_batch(&(batch.run, batch.fence.attempt), &result, tag);
                }
            }
            Ok(_) => {
                tracing::error!("flush_events gave a result per batch that does not match");
                for batch in batches {
                    self.lose(&(batch.run, batch.fence.attempt));
                }
            }
            Err(error) => {
                // storage.md "쓰기 주기": "오류가 나면 트랜잭션 전체를 되돌리고 thread별로
                // 다시 쓴다": each batch is its own run's job, side by side; the failed
                // call counts as each one's first try when it failed with STORE_FAILED.
                tracing::warn!(%error, "a write cycle failed; writing again run by run");
                let failure = (error.code() == ErrorCode::StoreFailed).then_some(error);
                for batch in batches {
                    self.retry_batch(batch, failure.clone(), tag);
                }
            }
        }
        self.resolve_rooms();
        self.close_tag(tag);
        if let Some((elapsed, done)) = self.owed.take() {
            self.cycle(elapsed, done);
        }
    }

    fn settle_batch<T>(&mut self, key: &Key, result: &Fenced<T>, tag: Option<u64>) {
        match result {
            Fenced::Applied(_) | Fenced::AlreadyApplied => {
                if let Some(slot) = self.slots.get_mut(key) {
                    slot.fence = slot.fence.next();
                    slot.busy = false;
                }
                self.advance(key, tag);
            }
            Fenced::Lost | Fenced::OutOfStep => self.lose(key),
        }
    }

    fn retry_batch(&mut self, batch: EventBatch, first_failure: Option<Error>, tag: Option<u64>) {
        self.open_tag(tag);
        let jobs = self.jobs.clone();
        let done = self.done_tx.clone();
        self.jobs.tracker.spawn(async move {
            let key = (batch.run.clone(), batch.fence.attempt);
            let call = jobs.with_retries(first_failure, batch, |batch| {
                jobs.store.flush_events(vec![batch])
            });
            let result = tokio::select! {
                result = call => result,
                () = jobs.stop.cancelled() => Err(Error::store("the engine shut down")),
            };
            let status = match result.map(|mut results| results.pop()) {
                Ok(Some(Fenced::Applied(_) | Fenced::AlreadyApplied)) => Ok(()),
                Ok(Some(Fenced::Lost | Fenced::OutOfStep) | None) => Err(Failure::Lost),
                Err(error) => Err(Failure::from(error)),
            };
            let _ = done.send(Done::Job {
                key,
                tag,
                finishing: false,
                completion: Completion {
                    status,
                    deliver: None,
                },
            });
        });
    }
}
