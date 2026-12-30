//! An existing store with opaque revisions and short history pages.
use super::{AgentRead, AgentRevision, AgentSource, AgentStore, CheckedAgent, StoredAgent};
use crate::{AgentKey, Author, ErrorCode, Result, StoreFuture};
use futures::executor::block_on;

struct Archive;

impl AgentSource for Archive {
    fn get<'a>(&'a self, _: &'a AgentKey) -> AgentRead<'a> {
        unreachable!()
    }
}

impl AgentStore for Archive {
    fn create<'a>(&'a self, _: CheckedAgent, _: &'a Author) -> StoreFuture<'a, StoredAgent> {
        unreachable!()
    }
    fn update<'a>(
        &'a self,
        _: CheckedAgent,
        _: &'a str,
        _: &'a Author,
    ) -> StoreFuture<'a, StoredAgent> {
        unreachable!()
    }
    fn delete<'a>(&'a self, _: &'a AgentKey, _: &'a str, _: &'a Author) -> StoreFuture<'a, ()> {
        unreachable!()
    }
    fn list<'a>(&'a self, _: Option<&'a AgentKey>, _: u32) -> StoreFuture<'a, Vec<StoredAgent>> {
        unreachable!()
    }
    fn history<'a>(
        &'a self,
        key: &'a AgentKey,
        before: Option<&'a str>,
        _: u32,
    ) -> StoreFuture<'a, Vec<AgentRevision>> {
        Box::pin(async move {
            let revision = match before {
                None => "new",
                Some("new") => "original",
                Some("original") if key == "cycle" => "new",
                _ => return Ok(vec![]),
            };
            Ok(vec![AgentRevision {
                key: if key == "mismatch" {
                    "other".into()
                } else {
                    key.clone()
                },
                revision: revision.into(),
                spec: None,
                changed_by: "editor".into(),
                changed_at: time::UtcDateTime::now(),
            }])
        })
    }
}

#[test]
fn exact_revision_from_history() -> Result<()> {
    let store: &dyn AgentStore = &Archive;
    let key = AgentKey::from("guide");
    let found = block_on(store.get_revision(&key, "original"))?.expect("second page");
    assert_eq!(found.key, key);
    assert_eq!(found.revision, "original");
    assert!(block_on(store.get_revision(&key, "Original"))?.is_none());
    for (key, revision) in [("cycle", "missing"), ("mismatch", "new")] {
        let error = block_on(store.get_revision(&key.into(), revision)).expect_err("bad history");
        assert_eq!(error.code(), ErrorCode::StoreFailed);
    }
    Ok(())
}
