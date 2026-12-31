//! Connection, owner and fixed-target revalidation through real tool invocation.
use super::{action, builder, collection, host, local, order, owner, pending, requester};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::{
    AllowedBy, Answer, GrantQuery, MemoryStore, PermissionDecision, Remember, Runtime, Store,
    ToolConnection, ToolTarget,
};
use stonetread_store::testing::TestDatabase;

async fn open(
    store: Arc<dyn Store>,
    count: &Arc<AtomicUsize>,
    connection: &ToolConnection,
    target: &ToolTarget,
) -> Runtime {
    let book = action(count.clone())
        .with_connection(connection.clone())
        .with_target(target.clone())
        .gate(|_, cx| {
            assert!(cx.target().is_some());
            assert!(cx.connection().is_some());
            PermissionDecision::approval("Inspect?")
                .remember("inspect")
                .upto(Remember::Always)
        });
    builder(store, book).build().await.unwrap()
}

async fn answer(
    rt: &Runtime,
    run: &stonetread::RunHandle,
    answer: Answer,
    by: &stonetread::Author,
) {
    rt.run_handle(&run.run_ref())
        .await
        .unwrap()
        .answer([answer], by)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
}

// Both the service account and the archive building are fixed by the host.
// Selecting a second building or rotating the connection requires a new grant.
async fn destinations(store: Arc<dyn Store>, peer: Arc<dyn Store>) {
    let north = ToolTarget::new("archive", "north").unwrap();
    let south = ToolTarget::new("archive", "south").unwrap();
    let connection = ToolConnection::new("card-1", owner()).unwrap();
    let other_card = ToolConnection::new("card-2", owner()).unwrap();
    let new_owner = ToolConnection::new("card-1", requester()).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let first = open(store.clone(), &count, &connection, &north).await;
    let input = local("admit").target(&north).with_connection(&connection);
    let run = first.invoke_tool(input.clone()).await.unwrap();
    let card = pending(&first, &run, &owner()).await;
    assert_eq!(card.connection(), Some(connection.clone()));
    assert_eq!(card.target.as_ref(), Some(&north));
    assert_eq!(card.requested_by, Some(requester()));
    assert!(
        first
            .invoke_tool(input.clone().target(&south))
            .await
            .is_err()
    );
    assert!(
        first
            .invoke_tool(input.clone().with_connection(&other_card))
            .await
            .is_err()
    );
    first.shutdown().await;
    let second = open(peer.clone(), &count, &connection, &north).await;
    let approval = Answer::approve(&card.id).remember(Remember::Always);
    answer(&second, &run, approval, &owner()).await;
    let first_receipt = second
        .tool_invocation(input.root_id(), &owner())
        .await
        .unwrap();
    assert_eq!(first_receipt.approved_by, Some(owner()));
    assert!(first_receipt.result.is_some());
    let grants = second.grants(GrantQuery::new()).await.unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].target.as_ref(), Some(&north));
    assert_eq!(grants[0].connection(), Some(connection.clone()));
    assert_eq!(grants[0].granted_by, owner());
    let replay = local("replay").with_connection(&connection).target(&north);
    second
        .invoke_tool(replay.clone())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let state = second
        .tool_invocation(replay.root_id(), &owner())
        .await
        .unwrap();
    assert_eq!(state.grant_id, Some(grants[0].id));
    assert_eq!(state.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(count.load(Ordering::SeqCst), 2);
    second.shutdown().await;

    for (case, selected, target) in [
        ("target", &connection, &south),
        ("connection", &other_card, &north),
        ("owner", &new_owner, &north),
    ] {
        let third = open(store.clone(), &count, selected, target).await;
        let by = selected.owner().unwrap();
        let request = local(case).with_connection(selected).target(target);
        let run = third.invoke_tool(request.clone()).await.unwrap();
        let card = pending(&third, &run, by).await;
        assert_eq!(card.connection().as_ref(), Some(selected));
        assert_eq!(card.target.as_ref(), Some(target));
        third.shutdown().await;
        let rebound = open(peer.clone(), &count, &connection, &north).await;
        answer(&rebound, &run, Answer::approve(card.id), by).await;
        let state = rebound
            .tool_invocation(request.root_id(), by)
            .await
            .unwrap();
        assert!(state.result.is_none());
        assert_eq!(count.load(Ordering::SeqCst), 2, "{case}");
        rebound.shutdown().await;
    }

    let last = open(store, &count, &connection, &north).await;
    last.revoke_grant(grants[0].id, &owner()).await.unwrap();
    let request = local("after-revocation")
        .target(&north)
        .with_connection(&connection);
    let run = last.invoke_tool(request).await.unwrap();
    let card = pending(&last, &run, &owner()).await;
    answer(&last, &run, Answer::reject(card.id), &owner()).await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    last.shutdown().await;
}

#[tokio::test]
async fn connection_and_destination_survive_restart() {
    let store = Arc::new(MemoryStore::new());
    tokio::time::timeout(
        Duration::from_secs(40),
        Box::pin(destinations(store.clone(), store)),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn connection_and_destination_survive_mysql_restart() {
    let Some(db) = TestDatabase::create("st_archive_targets").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(90),
        Box::pin(destinations(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
        )),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_bound_remote_toolset_rejects_a_changed_destination() {
    let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
    let north = ToolTarget::new("archive", "north").unwrap();
    let south = ToolTarget::new("archive", "south").unwrap();
    for (case, after) in [
        ("removed", None),
        ("changed", Some(south)),
        ("same", Some(north.clone())),
    ] {
        let first = host(store.clone(), collection().target(north.clone()), "folio-7")
            .build()
            .await
            .unwrap();
        let input = order(case).target(&north);
        let run = first.invoke_tool(input.clone()).await.unwrap();
        let card = pending(&first, &run, &owner()).await;
        assert_eq!(card.account.as_deref(), Some("catalogue"));
        assert_eq!(card.target.as_ref(), Some(&north));
        first.shutdown().await;
        let next = after.map_or_else(collection, |t| collection().target(t));
        let second = host(store.clone(), next.clone(), "folio-7")
            .build()
            .await
            .unwrap();
        answer(&second, &run, Answer::approve(card.id), &owner()).await;
        assert_eq!(next.calls().len(), usize::from(case == "same"), "{case}");
        second.shutdown().await;
    }
}

#[tokio::test]
async fn a_local_group_and_an_mcp_provider_cannot_substitute_for_one_another() {
    use stonetread::{Agent, ToolGroup, ToolInvocation, testing::ScriptedToolset};
    let seen = Arc::new(AtomicUsize::new(0));
    let card = ToolConnection::new("card-1", owner()).unwrap();
    let north = ToolTarget::new("archive", "north").unwrap();
    let group = ToolGroup::new("shelf", "Shelf", vec![action(seen.clone()).approval()])
        .with_connection(card.clone())
        .with_target(north.clone());
    let input = ToolInvocation::new(
        "take",
        "worker",
        requester(),
        "shelf__inspect",
        serde_json::json!({"value":7}),
    )
    .unwrap()
    .with_connection(&card)
    .target(&north);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("worker")
                .tool_only()
                .tool_group(group.clone())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let run = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &run, &owner()).await;
    assert_eq!(q.target, Some(north.clone()));
    assert_eq!(q.account_owner, Some(owner()));
    answer(&rt, &run, Answer::approve(q.id), &owner()).await;
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    rt.shutdown().await;

    let remote = ScriptedToolset::new("shelf")
        .tool("inspect", "Inspect")
        .account(card.id())
        .account_owner(owner())
        .target(north);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("worker")
                .tool_only()
                .tool_group(group)
                .toolset(remote.clone())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let run = rt.invoke_tool(input).await.unwrap();
    assert!(matches!(
        run.wait().await.unwrap().outcome,
        stonetread::Outcome::Failed(_)
    ));
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    assert_eq!(remote.calls(), Vec::<stonetread::ToolsetCall>::new());
    rt.shutdown().await;
}
