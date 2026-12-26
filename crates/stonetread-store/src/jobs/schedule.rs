//! A delay is part of admission, never part of the mutable retry deadline.
use super::{Claim, JobState, JobStore, Pending, Settlement, StoreFuture};
use sha2::{Digest, Sha256};
use std::time::Duration;
use stonetread_core::{Result, limits::check_duration};

/// A submission with a relative delay. An immediate submission has a zero delay.
#[derive(Clone)]
pub struct Scheduled {
    request: Pending,
    delay: Duration,
}

impl Scheduled {
    /// The store sets the first due time when accepting this request.
    pub fn new(request: Pending, delay: Duration) -> Result<Self> {
        check_duration("job delay", delay)?;
        Ok(Self { request, delay })
    }

    #[must_use]
    pub fn request(&self) -> &Pending {
        &self.request
    }

    #[must_use]
    pub fn into_request(self) -> Pending {
        self.request
    }

    #[must_use]
    pub fn delay(&self) -> Duration {
        self.delay
    }

    /// Includes the exact requested delay, independent of clock precision.
    /// Zero retains the original [`Pending::fingerprint`] for upgrades.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        if self.delay.is_zero() {
            return self.request.fingerprint();
        }
        // An ordinary JSON payload cannot start with a NUL byte.
        let mut hash = Sha256::new();
        hash.update(b"\0job-delay-v1");
        hash.update(self.delay.as_nanos().to_be_bytes());
        hash.update(&self.request.payload);
        hash.finalize().into()
    }
}

/// Optional [`super::JobBackend`] operations for relative delays.
/// Apply the usual batch and lease checks. Use [`Scheduled::fingerprint`] and
/// the storage clock plus [`Scheduled::delay`] only on the first insert.
/// Round up to storage precision. Replays must not move the due time.
pub trait DelayedJobs: Send + Sync {
    /// Atomically admit the batch and include it in the next poll's sleep hint.
    fn enqueue_after<'a>(&'a self, batch: &'a [Scheduled]) -> StoreFuture<'a, ()>;

    /// Commit the live parent's success with all immediate and delayed children.
    /// Delay starts at this write, not when the handler staged each child.
    fn settle_after<'a>(
        &'a self,
        claim: &'a Claim,
        children: &'a [Scheduled],
    ) -> StoreFuture<'a, bool>;
}

impl DelayedJobs for JobStore {
    fn enqueue_after<'a>(&'a self, batch: &'a [Scheduled]) -> StoreFuture<'a, ()> {
        Box::pin(self.insert(Batch::Scheduled(batch)))
    }

    fn settle_after<'a>(
        &'a self,
        claim: &'a Claim,
        children: &'a [Scheduled],
    ) -> StoreFuture<'a, bool> {
        Box::pin(self.commit(
            claim,
            Commit {
                state: JobState::Completed,
                reason: None,
                delay: None,
                children: Batch::Scheduled(children),
            },
        ))
    }
}

/// Both admission paths use the same transaction. Keep the original public
/// `Pending` and `Settlement::Success` literals source-compatible.
#[derive(Clone, Copy)]
pub(crate) enum Batch<'a> {
    Immediate(&'a [Pending]),
    Scheduled(&'a [Scheduled]),
}

impl<'a> Batch<'a> {
    pub(crate) fn entries(self) -> impl Iterator<Item = (&'a Pending, Duration, [u8; 32])> {
        let (now, scheduled): (&[_], &[_]) = match self {
            Self::Immediate(rows) => (rows, &[]),
            Self::Scheduled(rows) => (&[], rows),
        };
        now.iter()
            .map(|r| (r, Duration::ZERO, r.fingerprint()))
            .chain(
                scheduled
                    .iter()
                    .map(|r| (r.request(), r.delay(), r.fingerprint())),
            )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Commit<'a> {
    pub(crate) state: JobState,
    pub(crate) reason: Option<&'a str>,
    pub(crate) delay: Option<Duration>,
    pub(crate) children: Batch<'a>,
}

impl<'a> Commit<'a> {
    pub(super) fn new(claim: &Claim, settlement: &Settlement<'a>) -> Self {
        let (state, reason, delay) = settlement.decision(claim);
        let children = match settlement {
            Settlement::Success(batch) => Batch::Immediate(batch),
            _ => Batch::Immediate(&[]),
        };
        Self {
            state,
            reason,
            delay,
            children,
        }
    }
}
