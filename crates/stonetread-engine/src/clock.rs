//! The process's own clock (runtime.md "run을 맡은 쪽도 자기 기한을 본다": "자기 시계는 프로세스의
//! 단조 시계에 저장소의 `ClockOffset`을 더한 것이라, 시험이 저장소의 시계를 움직이면 함께 움직인다").

use std::time::{Duration, Instant};

use stonetread_core::ClockOffset;

/// The monotonic clock plus the store's offset. Judges this process's view of its own leases
/// and its health; leases themselves are judged by the store's clock only.
#[derive(Debug, Clone, Default)]
pub(crate) struct LocalClock {
    offset: ClockOffset,
}

impl LocalClock {
    pub(crate) fn new(offset: ClockOffset) -> Self {
        Self { offset }
    }

    /// `Instant::now()` plus the offset. The offset only ever moves forward.
    pub(crate) fn now(&self) -> Instant {
        let micros = u64::try_from(self.offset.micros()).unwrap_or(0);
        Instant::now() + Duration::from_micros(micros)
    }
}

/// Whether the process is frozen (tests only: `TestControl::suspend`). While it is, the
/// writer, the lease and the sweep start no store call; each waits here first.
#[derive(Debug, Clone)]
pub(crate) struct Freeze {
    frozen: tokio::sync::watch::Sender<bool>,
}

impl Default for Freeze {
    fn default() -> Self {
        Self {
            frozen: tokio::sync::watch::Sender::new(false),
        }
    }
}

impl Freeze {
    /// Returns at once unless the process is frozen; then when it is thawed.
    pub(crate) async fn pass(&self) {
        let mut frozen = self.frozen.subscribe();
        // The sender lives as long as `self`, so `wait_for` cannot see it closed.
        let _ = frozen.wait_for(|frozen| !frozen).await;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn set(&self, frozen: bool) {
        self.frozen.send_replace(frozen);
    }

    /// How many calls wait in [`pass`](Self::pass) now (each holds a receiver while it waits).
    #[cfg(feature = "testing")]
    pub(crate) fn waiting(&self) -> usize {
        self.frozen.receiver_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advancing_the_offset_moves_the_local_clock() {
        let offset = ClockOffset::new();
        let clock = LocalClock::new(offset.clone());
        let before = clock.now();
        offset.advance(Duration::from_secs(17));
        assert!(clock.now().duration_since(before) >= Duration::from_secs(17));
    }
}
