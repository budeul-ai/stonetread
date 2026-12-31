//! An existing store with opaque revisions and short history pages.
use super::{AgentRead, AgentRevision, AgentSource, AgentStore, CheckedAgent, StoredAgent};
use crate::{AgentKey, Author, ErrorCode, Result, StoreFuture};
use futures::executor::block_on;

struct Archive;

impl AgentSource for Archive {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            Ok((key != "retired").then(|| StoredAgent {
                spec: edition(key, "new"),
                revision: "new".into(),
            }))
        })
    }
}

fn edition(key: &AgentKey, title: &str) -> super::AgentSpec {
    super::AgentSpec::from_yaml(format!("key: {key}\nmodel: local\ninstructions: {title}"))
        .expect("fixture")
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
                spec: Some(edition(key, revision)),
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

#[test]
fn active_pins_in_an_existing_store() -> Result<()> {
    let key = AgentKey::from("guide");
    let pins = [
        (key.clone(), "original".into()),
        ("retired".into(), "original".into()),
        (key.clone(), "Original".into()),
        (key, "new".into()),
    ];
    let rows = block_on(Archive.active_revisions(&pins))?;
    let titles = rows
        .iter()
        .map(|r| r.as_ref().map(|r| r.spec.instructions.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(titles, [Some("original"), None, None, Some("new")]);
    let err = block_on(Archive.active_revisions(&[("mismatch".into(), "original".into())]))
        .expect_err("bad history");
    assert_eq!(err.code(), ErrorCode::StoreFailed);
    Ok(())
}

#[test]
fn installing_in_an_existing_store_reuses_the_opaque_revision_and_refuses_retired_keys()
-> Result<()> {
    let catalog = super::AgentCatalog::builder()
        .model("local", "scripted", "guide")
        .build()?;
    let draft = |id: &str| -> Result<CheckedAgent> {
        let spec = edition(&id.into(), "new");
        let tools = catalog.tool_requirements(&spec)?;
        Ok(CheckedAgent::from_validated(spec, tools))
    };
    let actor = Author::user("publisher");
    let store: &dyn AgentStore = &Archive;
    let stored = block_on(store.install(vec![draft("guide")?], &actor))?;
    assert_eq!(stored[0].revision, "new");
    let err = block_on(store.install(vec![draft("retired")?], &actor)).expect_err("retired");
    assert_eq!(err.code(), ErrorCode::AgentAlreadyExists);
    Ok(())
}
