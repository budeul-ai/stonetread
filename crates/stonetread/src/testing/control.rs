//! `TestControl` (feature `testing`): a Runtime built with `.manual_ticks()` driven by hand, and
//! a process that dies or freezes (api.md "테스트용"; phase 3 2.12).

use stonetread_agui::{EventTailer, Subscriptions};

/// The test's handle on a Runtime: [`Runtime::test_control`](crate::Runtime::test_control).
#[derive(Clone)]
pub struct TestControl {
    engine: stonetread_engine::TestControl,
    tailer: EventTailer,
    subscriptions: Subscriptions,
}

impl std::fmt::Debug for TestControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestControl")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

impl TestControl {
    pub(crate) fn new(
        engine: stonetread_engine::TestControl,
        tailer: EventTailer,
        subscriptions: Subscriptions,
    ) -> Self {
        Self {
            engine,
            tailer,
            subscriptions,
        }
    }

    /// One write cycle, as if `flush_interval` had passed, with the look for stop requests.
    pub async fn tick_flush(&self) {
        self.engine.tick_flush().await;
    }

    /// One renewal of every held run and one look for stop requests.
    pub async fn tick_lease(&self) {
        self.engine.tick_lease().await;
    }

    /// One sweep (startable runs, takeovers, runs owed, expiry, pruning) and one observer
    /// round, whose deliveries it waits for.
    pub async fn tick_sweep(&self) {
        self.engine.tick_sweep().await;
    }

    /// One poll of the event tailer, as one cycle of its loop.
    pub async fn tick_tail(&self) {
        self.tailer.tick().await;
    }

    /// The process dies: the engine's tasks stop where they are, nothing is flushed or
    /// released; this process's subscriptions and tailer end. Handles keep working by reading
    /// the store.
    pub async fn kill(&self) {
        self.engine.kill();
        self.subscriptions.close();
        self.tailer.close().await;
    }

    /// The process freezes: no store call of the writer, the lease, the sweep or the start of a
    /// run begins until [`resume`](Self::resume). A `Runtime::run` made while frozen waits too,
    /// since it starts the run here.
    pub fn suspend(&self) {
        self.engine.suspend();
    }

    /// The process goes on.
    pub fn resume(&self) {
        self.engine.resume();
    }
}
