//! A server can expose both retriable lookups and one-shot writes.
use super::*;
use stonetread_core::{ToolEffect, Toolset, store::ToolObservation};
use stonetread_engine::TaskStatus;

#[test]
fn observation_requires_a_selected_non_idempotent_member() {
    let build = || toolset("https://example.test/mcp").observe_only_on_unknown(["create"]);
    assert!(build().build().is_err());
    assert!(build().tools(["lookup"]).build().is_err());
    assert!(
        build()
            .tools(["create"])
            .idempotent(["create"])
            .build()
            .is_err()
    );
    let set = build().tools(["lookup", "create"]).build().unwrap();
    assert!(set.allows_unknown_retry_for("lookup"));
    assert!(!set.allows_unknown_retry_for("create"));
    let plain = toolset("https://example.test/mcp")
        .tools(["lookup", "create"])
        .build()
        .unwrap();
    assert_ne!(
        set.policy_fingerprint().unwrap(),
        plain.policy_fingerprint().unwrap()
    );
}

async fn mixed_endpoint() -> support::raw::RawServer {
    let reads = AtomicUsize::new(0);
    raw_server(move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({"tools": [
            {"name": "create", "inputSchema": {"type": "object"}},
            {"name": "lookup", "inputSchema": {"type": "object"}}
        ], "ttlMs": 0, "cacheScope": "private"}),
        ),
        "tools/call"
            if r.body["params"]["name"] == "lookup" && reads.fetch_add(1, Ordering::SeqCst) > 0 =>
        {
            Raw::tool_text(&r.id, "available")
        }
        "tools/call" => status(502),
        _ => Raw::accepted(),
    })
    .await
}

#[tokio::test]
async fn one_member_is_observed_after_restart_and_another_still_retries() {
    let server = mixed_endpoint().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then(Reply::call("ext__create", json!({})))
        .then_text("reserved")
        .then(Reply::call("ext__lookup", json!({})))
        .then_text("checked");
    let owner = Author::user("sam");
    let pods = Pods::start_workers(
        2,
        &model,
        move || {
            agent_with(
                toolset(&url)
                    .for_account("booking", Author::user("sam"), |_| async {
                        Ok(Some("synthetic".into()))
                    })
                    .tools(["create", "lookup"])
                    .idempotent(["lookup"])
                    .effect("create", ToolEffect::ExternalChange)
                    .observe_only_on_unknown(["create"])
                    .policy(stonetread_core::ToolsetPolicy::ask().open(["lookup"]))
                    .build()
                    .unwrap(),
            )
        },
        None,
        true,
    )
    .await;
    let thread = stonetread_core::ThreadId::generate();
    let scope = ExecutionScope::from(&thread);
    let task = pods
        .a()
        .start_task(&thread, "a".into(), &owner, "one", "reserve")
        .await
        .unwrap();
    let approval = task
        .wait_for_questions(&owner)
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    assert_eq!(approval.kind, QuestionKind::Approval);
    pods.a()
        .answer(&scope, vec![Answer::approve(&approval.id)], &owner)
        .await
        .unwrap();
    let retry = task
        .wait_for_questions(&owner)
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    assert!(retry.is_observation_only());
    assert_eq!(server.count("tools/call"), 1);
    pods.a().shutdown().await;
    let resumed = pods.b().task_handle(&thread, task.id()).await.unwrap();
    let check = resumed
        .wait_for_questions(&owner)
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    assert_eq!(retry.id, check.id);
    assert!(
        pods.b()
            .answer(&scope, vec![Answer::approve(&check.id)], &owner)
            .await
            .is_err()
    );
    let target = resumed.retry_target(&owner, &check).await.unwrap().unwrap();
    let fact = ToolObservation::new("r-1", "desk confirmed one reservation").unwrap();
    assert!(
        resumed
            .reconcile_retry(&owner, &target, &fact)
            .await
            .unwrap()
    );
    assert_eq!(resumed.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(server.count("tools/call"), 1);
    let outcome = resumed.tool_outcomes(&owner).await.unwrap().remove(0);
    assert_eq!(outcome.status, ToolCallStatus::Unknown);
    assert!(
        resumed
            .tool_observation(&owner, &outcome)
            .await
            .unwrap()
            .is_some()
    );
    let regular = pods
        .b()
        .start_task(&thread, "a".into(), &owner, "two", "check")
        .await
        .unwrap();
    assert_eq!(regular.wait().await.unwrap().status, TaskStatus::Completed);
    let lookup = regular.tool_outcomes(&owner).await.unwrap().remove(0);
    assert_eq!(lookup.status, ToolCallStatus::Succeeded);
    assert_eq!(server.count("tools/call"), 3);
    pods.assert_script_used();
}

#[tokio::test]
async fn an_observation_member_never_replays_a_refusal_or_redirect() {
    for code in [401, 307] {
        let server = answering(move |_, _| {
            Raw::Respond(code, vec![("location", "/other".to_owned())], String::new())
        })
        .await;
        let set = toolset(&server.url)
            .tools(["echo"])
            .observe_only_on_unknown(["echo"])
            .for_account("booking", Author::user("sam"), |requested| async move {
                Ok(Some(
                    if requested.refused() {
                        "fresh"
                    } else {
                        "initial"
                    }
                    .into(),
                ))
            })
            .build()
            .unwrap();
        let _result = set
            .call(support::call("echo", json!({})), &support::cx("sam"))
            .await;
        assert_eq!(server.count("tools/call"), 1, "{code}");
    }
}

#[tokio::test]
async fn an_unknown_observation_member_is_rejected_at_the_listing() {
    let server = answering(|_, _| panic!("the request must not be sent")).await;
    let set = toolset(&server.url)
        .tools(["create"])
        .observe_only_on_unknown(["create"])
        .build()
        .unwrap();
    assert!(set.list_tools(&support::run_start("sam")).await.is_err());
    assert_eq!(server.count("tools/call"), 0);
}
