//! An external store may lose the response to the first committed create.
use std::sync::atomic::{AtomicBool, Ordering};
use stonetread::{
    AgentKey, Author, Error, ErrorCode,
    definition::{AgentRead, AgentRevision, AgentSource, AgentStore, CheckedAgent, StoredAgent},
    store::StoreFuture,
};

struct Unreliable<S> {
    inner: S,
    lose_next: AtomicBool,
}

impl<S: AgentStore> AgentSource for Unreliable<S> {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        self.inner.get(key)
    }
}

impl<S: AgentStore> AgentStore for Unreliable<S> {
    fn create<'a>(&'a self, agent: CheckedAgent, by: &'a Author) -> StoreFuture<'a, StoredAgent> {
        Box::pin(async move {
            let row = self.inner.create(agent, by).await?;
            if self.lose_next.swap(false, Ordering::SeqCst) {
                return Err(Error::store("lost create response"));
            }
            Ok(row)
        })
    }

    fn update<'a>(
        &'a self,
        agent: CheckedAgent,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, StoredAgent> {
        self.inner.update(agent, expected, by)
    }

    fn delete<'a>(
        &'a self,
        key: &'a AgentKey,
        expected: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, ()> {
        self.inner.delete(key, expected, by)
    }

    fn list<'a>(
        &'a self,
        after: Option<&'a AgentKey>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredAgent>> {
        self.inner.list(after, limit)
    }

    fn history<'a>(
        &'a self,
        key: &'a AgentKey,
        before: Option<&'a str>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<AgentRevision>> {
        self.inner.history(key, before, limit)
    }
}

pub(super) async fn retry(
    inner: impl AgentStore,
    batch: Vec<CheckedAgent>,
    by: &Author,
) -> anyhow::Result<()> {
    let store = Unreliable {
        inner,
        lose_next: AtomicBool::new(true),
    };
    let first = &batch[0].spec().key;
    let second = &batch[1].spec().key;

    // No batch is available to publish after a partial commit.
    let error = store
        .install(batch.clone(), by)
        .await
        .expect_err("lost response");
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    let committed = store
        .get(first)
        .await
        .map_err(Error::from)?
        .expect("first write persisted");
    assert!(store.get(second).await.map_err(Error::from)?.is_none());

    let ready = store.install(batch.clone(), by).await?;
    assert_eq!(ready.len(), 2);
    assert_eq!(ready[0], committed);
    assert_eq!(ready[1].spec, *batch[1].spec());
    for key in [first, second] {
        assert_eq!(store.history(key, None, 2).await?.len(), 1);
    }
    Ok(())
}
