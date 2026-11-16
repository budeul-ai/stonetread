//! What tests drive the engine with (feature `testing`): the write cycle, the lease and the
//! sweep by hand, and a process that dies or freezes.

use std::sync::Arc;

use stonetread_core::RunRef;

use crate::engine::{Engine, Inner};
use crate::queue;

impl Engine {
    /// The test's handle on this engine.
    #[must_use]
    pub fn test_control(&self) -> TestControl {
        TestControl {
            inner: self.inner.clone(),
        }
    }
}

/// Drives an engine built with `manual_ticks()`, and lets a test kill or freeze it.
#[derive(Clone)]
pub struct TestControl {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TestControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestControl")
            .field("worker_name", &self.inner.settings.worker_name)
            .finish_non_exhaustive()
    }
}

impl TestControl {
    /// One write cycle, as if `flush_interval` had passed, with the look for stop requests the
    /// lease loop makes every cycle (runtime.md "중지": "run을 돌리는 pod가 다음 쓰기 주기에 본다").
    pub async fn tick_flush(&self) {
        if !self.inner.queue.is_killed() {
            self.inner.lease.check_cancels().await;
        }
        self.inner.cycle().await;
    }

    /// One renewal of every held run and one look for stop requests.
    pub async fn tick_lease(&self) {
        if self.inner.queue.is_killed() {
            return;
        }
        self.inner.lease.renew_now().await;
        self.inner.lease.check_cancels().await;
    }

    /// One sweep (startable runs, takeovers, expiry, pruning) and one observer
    /// round, whose deliveries it waits for.
    pub async fn tick_sweep(&self) {
        if self.inner.queue.is_killed() {
            return;
        }
        let _sweeping = self.inner.sweeping.lock().await;
        // Boxed: a takeover is a large future, and tests await this in their own.
        Box::pin(queue::sweep(&self.inner)).await;
        for delivery in self.inner.observers.round().await {
            let _ = delivery.await;
        }
    }

    /// The process dies: every task stops where it is; nothing is flushed or released. The
    /// handles this engine gave keep working by reading the store.
    pub fn kill(&self) {
        self.inner.queue.mark_killed();
        self.inner.abort_background();
        self.inner.queue.abort_all();
        self.inner.observers.abort_all();
        self.inner.jobs.abort();
    }

    /// The process freezes: no store call of the writer, the lease or the sweep starts until
    /// [`resume`](Self::resume). Starting a run waits too: an `Engine::run` (or `answer`,
    /// `receive`, ..) made while suspended returns only after `resume`, since its start is such
    /// a store call.
    pub fn suspend(&self) {
        self.inner.freeze.set(true);
    }

    /// The process goes on.
    pub fn resume(&self) {
        self.inner.freeze.set(false);
    }

    /// The store calls of the writer, the lease and the sweep that wait for [`resume`](Self::resume).
    #[must_use]
    pub fn waiting_calls(&self) -> usize {
        self.inner.freeze.waiting()
    }

    /// The runs this engine holds now.
    #[must_use]
    pub fn held(&self) -> Vec<RunRef> {
        self.inner.lease.runs()
    }
}
