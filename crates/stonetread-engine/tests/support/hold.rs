//! A gate a test opens: something waits at it until the test releases it, and the test can wait
//! until something is waiting.

use std::time::Duration;

use tokio::sync::watch;

/// How long a test waits for something to happen before it fails. Only a failing test waits
/// this long; it is generous because four suites on one MySQL server beside a build made a
/// ten-call run take more than 5 s to end (the timing audit's stress run).
pub const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Hold {
    entered: watch::Sender<u32>,
    released: watch::Sender<bool>,
}

impl std::fmt::Debug for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hold")
            .field("entered", &*self.entered.borrow())
            .field("released", &*self.released.borrow())
            .finish()
    }
}

impl Default for Hold {
    fn default() -> Self {
        Self::new()
    }
}

impl Hold {
    pub fn new() -> Self {
        Self {
            entered: watch::Sender::new(0),
            released: watch::Sender::new(false),
        }
    }

    /// Waits here until released.
    pub async fn wait(&self) {
        self.entered.send_modify(|count| *count += 1);
        let mut released = self.released.subscribe();
        let _ = released.wait_for(|released| *released).await;
    }

    /// Resolves once something waits here (or waited); fails the test after a while.
    pub async fn entered(&self) {
        let mut entered = self.entered.subscribe();
        tokio::time::timeout(PATIENCE, entered.wait_for(|count| *count > 0))
            .await
            .expect("nothing came to the hold in time")
            .expect("the hold is alive");
    }

    pub fn was_entered(&self) -> bool {
        *self.entered.borrow() > 0
    }

    pub fn release(&self) {
        self.released.send_replace(true);
    }
}
