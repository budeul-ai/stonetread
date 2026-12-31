//! Immutable, deployment-qualified keys can be installed by multiple workers.
#[path = "definition_install/lost_receipt.rs"]
mod lost_receipt;

use stonetread::{
    AgentCatalog, AgentSpec, Author, ErrorCode, Runtime, definition::AgentStore,
    definition::MemoryAgents, testing::ScriptedProvider,
};
use stonetread_store::testing::TestDatabase;

async fn check_install(store: impl AgentStore) -> anyhow::Result<()> {
    let validator = Runtime::builder()
        .model_provider(ScriptedProvider::new())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "desk")
                .build()?,
        )
        .build_validator()
        .await?;
    let check = async |name: &str, text: &str| {
        let spec = AgentSpec::from_yaml(format!("key: {name}\nmodel: local\ninstructions: {text}"))
            .expect("valid fixture");
        validator.check(spec).await.expect("valid definition")
    };
    let actor = Author::user("publisher");
    assert_eq!(
        store.install(Vec::new(), &actor).await?,
        [] as [stonetread::definition::StoredAgent; 0]
    );
    let original = check("Guide", "first").await;
    let key = &original.spec().key;
    let (a, b) = tokio::join!(
        store.install(vec![original.clone()], &actor),
        store.install(vec![original.clone()], &actor)
    );
    let saved = a?;
    assert_eq!(b?, saved);
    assert_eq!(store.history(key, None, 10).await?.len(), 1);

    let pending = check("guide", "different key").await;
    let changed = check("Guide", "changed").await;
    for (last, code) in [
        (pending.clone(), ErrorCode::InvalidArgument),
        (changed, ErrorCode::AgentAlreadyExists),
    ] {
        let error = store
            .install(vec![pending.clone(), last], &actor)
            .await
            .expect_err("duplicate or conflicting draft");
        assert_eq!(error.code(), code);
        assert!(
            store
                .get(&pending.spec().key)
                .await
                .map_err(stonetread::Error::from)?
                .is_none()
        );
    }

    // Cross the 64-key MySQL read boundary, with an existing key after a missing one.
    let mut batch = vec![pending, original.clone()];
    for i in (0..63).rev() {
        batch.push(check(&format!("desk-{i}"), "issue tickets").await);
    }
    let rows = store.install(batch.clone(), &actor).await?;
    assert_eq!(rows.len(), batch.len());
    assert!(
        rows.iter()
            .zip(&batch)
            .all(|(row, draft)| &row.spec == draft.spec())
    );
    assert_eq!(store.install(batch.clone(), &actor).await?, rows);

    store.delete(key, &saved[0].revision, &actor).await?;
    let new = check("A", "first key in sort order").await;
    batch.swap_remove(1);
    batch.push(new.clone());
    batch.push(original.clone());
    assert_eq!(
        store
            .install(batch, &actor)
            .await
            .expect_err("retired key")
            .code(),
        ErrorCode::AgentAlreadyExists
    );
    assert!(
        store
            .get(&new.spec().key)
            .await
            .map_err(stonetread::Error::from)?
            .is_none()
    );
    assert!(
        store
            .get(key)
            .await
            .map_err(stonetread::Error::from)?
            .is_none()
    );
    assert_eq!(store.history(key, None, 10).await?.len(), 2);
    lost_receipt::retry(
        store,
        vec![
            check("airport", "check in").await,
            check("theatre", "show tickets").await,
        ],
        &actor,
    )
    .await
}

#[tokio::test]
async fn memory_install() -> anyhow::Result<()> {
    Box::pin(check_install(MemoryAgents::new())).await
}

#[tokio::test]
async fn mysql_install() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("install").await else {
        return Ok(());
    };
    Box::pin(check_install(db.store().agents())).await
}
