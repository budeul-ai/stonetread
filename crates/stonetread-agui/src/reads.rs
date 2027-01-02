//! Delivery and replay can inspect committed data but cannot write to the store.
//! Reuse the same signatures as store wrappers, keeping the inner handle private.
use std::sync::Arc;
use stonetread_core::{Store, forward_store_methods};

#[derive(Clone)]
pub(crate) struct SubscriptionReads {
    inner: Arc<dyn Store>,
}

impl SubscriptionReads {
    pub(crate) fn new(inner: Arc<dyn Store>) -> Self {
        Self { inner }
    }

    pub(crate) async fn now(&self) -> stonetread_core::Result<time::UtcDateTime> {
        self.inner.now().await
    }

    forward_store_methods!((pub(crate) inner); subscription_reads, event_pages, run_event_range);
}
