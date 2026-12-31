//! A server can expose both retriable lookups and one-shot writes.
use super::*;
use stonetread_core::{ToolEffect, Toolset, store::ToolObservation};
use stonetread_engine::{TaskRequest, TaskStatus};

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

async fn mixed_endpoint(rpc_error: bool) -> support::raw::RawServer {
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
        "tools/call" if rpc_error && r.body["params"]["name"] == "create" => {
            Raw::rpc_error(200, &r.id, -32603, "could not read confirmation")
        }
        "tools/call" => status(502),
        _ => Raw::accepted(),
    })
    .await
}

#[tokio::test]
async fn one_member_is_observed_after_restart_and_another_still_retries() {
    for rpc_error in [false, true] {
        Box::pin(recovery_after_restart(rpc_error)).await;
    }
}

fn reservation_script() -> ScriptedProvider {
    ScriptedProvider::new()
        .then(Reply::call("ext__create", json!({})))
        .then_text("reserved")
        .then(Reply::call("ext__lookup", json!({})))
        .then_text("checked")
}

async fn recovery_after_restart(rpc_error: bool) {
    let server = mixed_endpoint(rpc_error).await;
    let url = server.url.clone();
    let model = reservation_script();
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
    let request = TaskRequest::new(&thread, "a", &owner, "one", "reserve");
    let task = pods.a().start_task(request).await.unwrap();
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
    let request = TaskRequest::new(&thread, "a", &owner, "two", "check");
    let regular = pods.b().start_task(request).await.unwrap();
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

#[tokio::test]
async fn a_delegated_observation_cannot_follow_a_rebound_mcp_tool() -> stonetread_core::Result<()> {
    use stonetread_core::{ToolConnection, ToolTarget};
    use stonetread_engine::RetryAccess;
    use stonetread_mcp::McpCheckPhase::{BeforeResult, BeforeSend};

    let server = mixed_endpoint(false).await;
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then(Reply::call("ext__create", json!({})))
        .then_text("Ask the calendar owner.");
    let north = ToolTarget::new("venue", "north")?;
    let venue = north.clone();
    let checks = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = checks.clone();
    let pods = Pods::start_workers(
        2,
        &model,
        move || {
            let log = log.clone();
            let expected = ToolConnection::new("calendar", Author::user("sam")).unwrap();
            let actual = venue.clone();
            agent_with(
                toolset(&url)
                    .for_account("calendar", Author::user("sam"), |_| async {
                        Ok(Some("sample".into()))
                    })
                    .target(venue.clone())
                    .tools(["create"])
                    .effect("create", ToolEffect::ExternalChange)
                    .observe_only_on_unknown(["create"])
                    .recheck(move |phase, _, cx| {
                        log.lock().unwrap().push(phase);
                        std::future::ready(
                            cx.requested_by() == Some(&Author::user("visitor"))
                                && cx.approved_by() == Some(&Author::user("sam"))
                                && cx.connection() == Some(&expected)
                                && cx.target() == Some(&actual),
                        )
                    })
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
    let reader = Author::user("visitor");
    let owner = Author::user("sam");
    let other = Author::user("kim");
    let south = ToolTarget::new("venue", "south")?;
    let task = pods
        .a()
        .start_task(TaskRequest::new(&thread, "a", &reader, "one", "reserve"))
        .await?;
    let approval = task.wait_for_questions(&owner).await?.unwrap().remove(0);
    assert_eq!(approval.target.as_ref(), Some(&north));
    pods.a()
        .answer(&scope, vec![Answer::approve(&approval.id)], &owner)
        .await?;
    let retry = task.wait_for_questions(&owner).await?.unwrap().remove(0);
    assert!(retry.is_observation_only());
    assert_eq!(*checks.lock().unwrap(), [BeforeSend, BeforeResult]);
    pods.a().shutdown().await;
    let task = pods.b().task_handle(&thread, task.id()).await?;

    let access = RetryAccess::delegated(&reader, &owner, "calendar");
    let original = access.target(&north);
    let wrong = [
        access,
        access.target(&south),
        RetryAccess::delegated(&reader, &other, "calendar").target(&north),
        RetryAccess::delegated(&reader, &owner, "second").target(&north),
    ];
    let target = task.retry_target(original, &retry).await?.unwrap();
    let fact = ToolObservation::new("r-1", "booking found")?;
    for denied in wrong {
        assert!(task.retry_target(denied, &retry).await?.is_none());
        assert!(!task.reconcile_retry(denied, &target, &fact).await?);
    }
    assert!(
        pods.b()
            .answer(&scope, vec![Answer::approve(&retry.id)], &owner)
            .await
            .is_err()
    );
    assert!(task.reconcile_retry(original, &target, &fact).await?);
    assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    let outcome = task.tool_outcomes(&reader).await?.remove(0);
    for denied in wrong {
        assert!(task.tool_observation(denied, &outcome).await?.is_none());
    }
    assert!(task.tool_observation(original, &outcome).await?.is_some());
    assert_eq!(server.count("tools/call"), 1);
    pods.assert_script_used();
    Ok(())
}

#[tokio::test]
async fn ambiguous_rpc_errors_are_unknown_only_for_observation_members() {
    use stonetread_core::ToolsetCallError;

    for (code, uncertain) in [
        (-32603, true),
        (-32000, true),
        (-32602, false),
        (-32601, false),
        (-32020, false),
        (0, false),
    ] {
        let server = answering(move |_, r| {
            if code == 0 {
                return Raw::result(&r.id, &json!({"content":[],"isError":true}));
            }
            Raw::rpc_error(200, &r.id, code, "private diagnostic")
        })
        .await;
        let set = toolset(&server.url)
            .tools(["echo"])
            .observe_only_on_unknown(["echo"])
            .for_account("booking", Author::user("sam"), |_| async {
                Ok(Some("sample".into()))
            })
            .build()
            .unwrap();
        let result = set
            .call(support::call("echo", json!({})), &support::cx("sam"))
            .await;
        if uncertain {
            let Err(ToolsetCallError::Unknown(reason)) = result else {
                panic!("expected an unknown outcome for {code}")
            };
            assert!(!reason.contains("private diagnostic"));
        } else {
            assert!(result.unwrap().is_error, "{code}");
        }
        assert_eq!(server.count("tools/call"), 1, "{code}");
    }
}
