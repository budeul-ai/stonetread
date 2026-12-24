//! Owner-bound credentials and one-shot calls.

use super::{
    Author, McpToolset, PermissionDecision, ToolContext, ToolContextParts, Toolset,
    ToolsetCallError, V2025_11_25, always, approved_by, auto_legacy, call, cx, json, legacy,
    modern, raw_server, ready, run_start, support, toolset,
};

#[tokio::test]
async fn account_shortcut_negotiates_and_registers_multiple_toolsets_on_one_agent() {
    use stonetread_core::Agent;

    let first = raw_server(auto_legacy).await;
    let second = raw_server(modern).await;
    let owner = Author::user("alice");
    let parcels = McpToolset::http("parcels", &first.url)
        .for_account("parcels-1", owner.clone(), always("one"))
        .build()
        .unwrap();
    let orders = McpToolset::http("orders", &second.url)
        .for_account("orders-1", owner.clone(), always("two"))
        .build()
        .unwrap();
    let agent = Agent::builder("assistant")
        .model("model")
        .toolsets([parcels, orders])
        .build()
        .unwrap();
    let sets = agent.toolsets();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].account(), Some("parcels-1"));
    assert_eq!(sets[1].account(), Some("orders-1"));
    for (set, version) in sets.iter().zip(["2025-11-25", "2026-07-28"]) {
        assert_eq!(set.account_owner(), Some(&owner));
        let listed = set.list_tools(&run_start("alice")).await.unwrap();
        assert_eq!(listed.revision.as_deref(), Some(version));
    }
    for (server, auth) in [(first, "Bearer one"), (second, "Bearer two")] {
        assert_eq!(server.count("server/discover"), 1);
        assert!(
            server
                .requests()
                .iter()
                .all(|r| r.header("authorization") == Some(auth))
        );
    }
}

#[tokio::test]
async fn account_shortcut_respects_fixed_revisions_and_refuses_overrides_in_either_order() {
    let server = raw_server(legacy).await;
    let owner = Author::user("alice");
    let bind = || toolset(&server.url).for_account("bound", owner.clone(), always("sample"));
    for invalid in [
        bind().account("other"),
        bind().account_owner(Author::user("other")),
        bind().credentials(always("other")),
        bind().for_account("other", owner.clone(), always("other")),
        toolset(&server.url)
            .account("other")
            .for_account("bound", owner.clone(), always("sample")),
        toolset(&server.url).credentials(always("sample")),
    ] {
        assert!(invalid.build().is_err());
    }
    for builder in [
        bind().protocol_revision(V2025_11_25),
        toolset(&server.url)
            .protocol_revision(V2025_11_25)
            .for_account("other", owner.clone(), always("sample")),
    ] {
        builder
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .unwrap();
    }
    assert_eq!(server.count("server/discover"), 0);
    assert_eq!(server.count("initialize"), 2);
}

#[tokio::test]
async fn one_shot_calls_use_the_owners_token_and_the_final_grant_check() {
    let server = raw_server(auto_legacy).await;
    let set = || toolset(&server.url).tools(["track"]);
    let owner = Author::user("requester");
    let approved = approved_by("requester");
    let result = set()
        .call_once(
            "delivery",
            owner.clone(),
            "first",
            call("track", json!({})),
            &approved,
            async {
                assert_eq!(server.count("tools/list"), 1);
                assert_eq!(server.count("tools/call"), 0);
                true
            },
        )
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], "delivered");
    let automatic = cx("requester");
    set()
        .call_once(
            "delivery",
            owner.clone(),
            "second",
            call("track", json!({})),
            &automatic,
            ready(true),
        )
        .await
        .unwrap();
    let refused = set()
        .call_once(
            "delivery",
            owner,
            "third",
            call("track", json!({})),
            &approved,
            ready(false),
        )
        .await
        .unwrap_err();
    assert!(matches!(refused, ToolsetCallError::NotSent(_)));
    assert_eq!(server.count("server/discover"), 3);
    assert_eq!(server.count("tools/call"), 2);
    let seen = server.requests();
    let used: Vec<_> = seen
        .iter()
        .filter(|r| r.rpc_method == "tools/call")
        .map(|r| r.header("authorization"))
        .collect();
    assert_eq!(used, [Some("Bearer first"), Some("Bearer second")]);
}

#[tokio::test]
async fn one_shot_requests_reject_mixed_authority_before_sending_any_credential() {
    use stonetread_core::ToolsetPolicy;
    use tokio_util::sync::CancellationToken;

    let server = raw_server(auto_legacy).await;
    let allowed = || toolset(&server.url).tools(["track"]);
    let owner = Author::user("requester");
    for builder in [
        toolset(&server.url),
        toolset(&server.url).tools(["other"]),
        allowed().account("existing"),
        allowed().account_owner(owner.clone()),
        allowed().credentials(always("existing")),
        allowed().for_account("bound", owner.clone(), always("existing")),
        allowed().gate(|_, _, _| PermissionDecision::Open),
        allowed().policy(ToolsetPolicy::ask()),
    ] {
        let error = builder
            .call_once(
                "delivery",
                owner.clone(),
                "sample",
                call("track", json!({})),
                &cx("requester"),
                ready(true),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
    }
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    for context in [
        cx("other"),
        approved_by("other"),
        support::cx_with_cancel("requester", cancelled),
        ToolContext::new(ToolContextParts::new(
            "t".into(),
            "r".into(),
            "agent".into(),
            "c".into(),
        )),
    ] {
        let error = allowed()
            .call_once(
                "delivery",
                owner.clone(),
                "sample",
                call("track", json!({})),
                &context,
                ready(true),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
    }
    assert!(server.requests().is_empty());
}
