//! Delivery and replay can inspect committed data but cannot write to the store.
//! Reuse the same signatures as store wrappers, keeping the inner handle private.
use std::sync::Arc;
use stonetread_core::{Author, Store, StoreFuture, ThreadId, ThreadUsage, forward_store_methods};

#[derive(Clone)]
pub(crate) struct SubscriptionReads {
    inner: Arc<dyn Store>,
}

impl SubscriptionReads {
    pub(crate) fn new(inner: Arc<dyn Store>) -> Self {
        Self { inner }
    }

    pub(crate) fn thread_usage<'a>(
        &'a self,
        thread: &'a ThreadId,
        by: &'a Author,
    ) -> StoreFuture<'a, ThreadUsage> {
        self.inner.thread_usage(thread, by)
    }

    forward_store_methods!((pub(crate) inner); subscription_reads, event_pages);
}
