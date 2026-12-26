//! Real engine operation, including resume with a freshly constructed toolset.
use super::*;
use crate::support::engine::{Pods, interrupts, offered, result_in, wait_until};
use std::sync::{Arc, atomic::AtomicBool};
use stonetread_core::{Agent, Answer, ExecutionScope, Outcome, ToolCallStatus};
use stonetread_model_provider::scripted::ScriptedProvider;

fn visitor(url: &str) -> McpToolsetBuilder {
    scoped(url)
        .for_account_without_bearer("reports", owner())
        .tools(["track"])
}

fn ask() -> ScriptedProvider {
    ScriptedProvider::new()
        .then_call("ext__track", json!({}))
        .then_text("done")
}

async fn setup(server: &RawServer) -> Pods {
    setup_workers(server, 1).await
}

async fn setup_workers(server: &RawServer, workers: usize) -> Pods {
    let url = server.url.clone();
    Pods::start(workers, &ask(), move || {
        let set = visitor(&url)
            .idempotent(["track"])
            .gate(|_, _, _| PermissionDecision::approval("Read my report?"))
            .build()
            .expect("owner-bound toolset");
        Agent::builder("a")
            .model("scripted")
            .toolset(Arc::new(set))
            .build()
            .expect("agent with an isolated session")
    })
    .await
}

#[tokio::test]
async fn session_runs_require_an_owner_an_explicit_selection_and_a_gate_before_io() {
    let server = raw_server(serve).await;
    let no_account = scoped(&server.url)
        .tools(["track"])
        .gate(|_, _, _| PermissionDecision::Open);
    let no_tools = scoped(&server.url)
        .for_account_without_bearer("reports", owner())
        .gate(|_, _, _| PermissionDecision::Open);
    let no_gate = visitor(&server.url);
    let empty = visitor(&server.url)
        .tools([""])
        .gate(|_, _, _| PermissionDecision::Open);
    for builder in [no_account, no_tools, no_gate, empty] {
        let set = builder.build().unwrap();
        assert!(set.list_tools(&run_start("alice")).await.is_err());
        assert!(
            Agent::builder("a")
                .model("scripted")
                .toolset(set)
                .build()
                .is_err()
        );
    }
    let set = visitor(&server.url)
        .gate(|_, _, _| PermissionDecision::Open)
        .build()
        .unwrap();
    assert!(set.list_tools(&run_start("bob")).await.is_err());
    assert!(
        set.call(call("track", json!({})), &cx("alice"))
            .await
            .is_err()
    );
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn an_approved_call_has_a_new_session_and_never_replays_an_ambiguous_result() {
    for (code, status) in [
        (200, ToolCallStatus::Succeeded),
        (401, ToolCallStatus::Failed),
        (404, ToolCallStatus::Unknown),
        (500, ToolCallStatus::Unknown),
    ] {
        let server = raw_server(move |r| {
            if code != 200 && r.rpc_method == "tools/call" {
                return Raw::Respond(code, vec![], PRIVATE.into());
            }
            serve(r)
        })
        .await;
        let pods = setup(&server).await;
        let thread = ExecutionScope::from("reports");
        let q = interrupts(&pods.run_to_end(&thread, "alice").await).remove(0);
        assert_eq!(q.requested_by, Some(owner()));
        assert_eq!(q.account_owner, Some(owner()));
        assert_eq!(q.account.as_deref(), Some("reports"));
        assert_eq!(server.count("tools/call"), 0);
        assert_eq!(server.count("initialize"), 1);
        deleted(&server, 1).await;
        let run = pods
            .a()
            .answer(&thread, vec![Answer::approve(q.id)], &owner())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(run.outcome, Outcome::Succeeded);
        let row = pods.call_of(&thread, "ext__track").await;
        assert_eq!((row.status, row.retries), (status, 0));
        assert_eq!(server.count("tools/call"), 1);
        assert_eq!(server.count("initialize"), 3);
        deleted(&server, 3 - usize::from(code == 404)).await;
        let body = result_in(&pods.request(1), &row.tool_call_id);
        assert_eq!(body.contains("delivered"), code == 200);
        assert!(!body.contains(PRIVATE));
        assert_eq!(pods.questions(&thread).await.len(), 1);
        pods.assert_script_used();
    }
}

#[tokio::test]
async fn a_foreign_run_never_lists_the_account_or_approves_another_visitors_question() {
    let server = raw_server(serve).await;
    let url = server.url.clone();
    let pods = Pods::start(
        1,
        &ScriptedProvider::new().then_text("no tools"),
        move || {
            Agent::builder("a")
                .model("scripted")
                .toolset(
                    visitor(&url)
                        .gate(|_, _, _| PermissionDecision::Open)
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap()
        },
    )
    .await;
    let thread = ExecutionScope::from("other");
    assert_eq!(
        pods.run_to_end(&thread, "bob").await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(offered(&pods.request(0), "ext"), Vec::<String>::new());
    assert!(server.requests().is_empty());
    let pods = setup(&server).await;
    let q = interrupts(&pods.run_to_end(&thread, "alice").await).remove(0);
    assert!(
        pods.a()
            .answer(&thread, vec![Answer::approve(&q.id)], &Author::user("bob"))
            .await
            .is_err()
    );
    let run = pods
        .a()
        .answer(&thread, vec![Answer::reject(q.id)], &owner())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(run.outcome, Outcome::Succeeded);
    assert_eq!(
        pods.call_of(&thread, "ext__track").await.status,
        ToolCallStatus::Rejected
    );
    assert_eq!(server.count("tools/call"), 0);
    deleted(&server, server.count("initialize")).await;
}

#[tokio::test]
async fn a_live_gate_and_the_whole_selected_definition_must_still_match_before_dispatch() {
    for change in ["schema", "description", "withdrawal", "unchanged"] {
        let withdrawn = Arc::new(AtomicBool::new(false));
        let flag = withdrawn.clone();
        let listed = AtomicUsize::new(0);
        let server = raw_server(move |r| {
            if r.rpc_method == "tools/list" && listed.fetch_add(1, Ordering::SeqCst) > 0 {
                let changed = |tool: Value| Raw::result(&r.id, &json!({"tools": [tool]}));
                match change {
                    "withdrawal" => flag.store(true, Ordering::SeqCst),
                    "schema" => return changed(json!({
                        "name": "track",
                        "inputSchema": {"type": "object", "properties": {"flag": {"type": "boolean"}}}
                    })),
                    "description" => return changed(json!({
                        "name": "track", "description": "changed", "inputSchema": {"type": "object"}
                    })),
                    _ => {}
                }
            }
            serve(r)
        })
        .await;
        let url = server.url.clone();
        let pods = Pods::start(1, &ask(), move || {
            let access = withdrawn.clone();
            let set = visitor(&url)
                .gate(move |_, _, _| {
                    if access.load(Ordering::SeqCst) {
                        PermissionDecision::deny("withdrawn")
                    } else {
                        PermissionDecision::Open
                    }
                })
                .build()
                .unwrap();
            crate::support::engine::agent_with(set)
        })
        .await;
        let thread = ExecutionScope::from(change);
        assert_eq!(
            pods.run_to_end(&thread, "alice").await.outcome,
            Outcome::Succeeded
        );
        let row = pods.call_of(&thread, "ext__track").await;
        assert_eq!(
            row.status == ToolCallStatus::Succeeded,
            change == "unchanged"
        );
        pods.assert_script_used();
        assert_eq!(
            server.count("tools/call"),
            usize::from(change == "unchanged")
        );
        deleted(&server, 2).await;
    }
}

#[tokio::test]
async fn cancellation_drops_the_call_session_even_when_the_server_does_not_reply() {
    let server = raw_server(|r| {
        if r.rpc_method == "tools/call" {
            Raw::Hang
        } else {
            serve(r)
        }
    })
    .await;
    let url = server.url.clone();
    let pods = Pods::start(1, &ask(), move || {
        Agent::builder("a")
            .model("scripted")
            .toolset(
                visitor(&url)
                    .gate(|_, _, _| PermissionDecision::Open)
                    .build()
                    .unwrap(),
            )
            .build()
            .unwrap()
    })
    .await;
    let thread = ExecutionScope::from("cancel");
    let handle = pods.run(&thread, "alice").await;
    wait_until("first call", || async { server.count("tools/call") == 1 }).await;
    pods.a().cancel(&handle.run_ref()).await.unwrap();
    let _ = handle.wait().await.unwrap();
    deleted(&server, 2).await;
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn modern_bearer_free_agent_calls_never_use_the_public_cache() {
    let server = raw_server(|r| {
        assert!(r.header("authorization").is_none());
        assert!(r.header(HEADER).is_none());
        match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/list" => Raw::result(
                &r.id,
                &json!({
                    "tools": [{"name": "track", "inputSchema": {"type": "object"}}],
                    "ttlMs": 60000,
                    "cacheScope": "public"
                }),
            ),
            "tools/call" => Raw::tool_text(&r.id, "delivered"),
            _ => panic!("unexpected operation"),
        }
    })
    .await;
    for user in ["alice", "bob"] {
        let url = server.url.clone();
        let pods = Pods::start(1, &ask(), move || {
            Agent::builder("a")
                .model("scripted")
                .toolset(
                    toolset(&url)
                        .for_account_without_bearer("public", Author::user(user))
                        .tools(["track"])
                        .gate(|_, _, _| PermissionDecision::Open)
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap()
        })
        .await;
        let t = ExecutionScope::from(user);
        assert_eq!(pods.run_to_end(&t, user).await.outcome, Outcome::Succeeded);
        assert_eq!(
            pods.call_of(&t, "ext__track").await.status,
            ToolCallStatus::Succeeded
        );
    }
    assert_eq!(server.count("server/discover"), 4);
    assert_eq!(server.count("tools/list"), 4);
    assert_eq!(server.count("tools/call"), 2);
}

#[tokio::test]
async fn bearer_accounts_do_not_share_an_initialization_a_listing_or_a_delete() {
    let next = AtomicUsize::new(0);
    let server = raw_server(move |r| {
        let prefix = match r.header("authorization") {
            Some("Bearer first-private-key") => "first-session-",
            Some("Bearer other-private-key") => "other-session-",
            _ => panic!("missing bound bearer"),
        };
        if r.rpc_method == "initialize" {
            assert!(r.header(HEADER).is_none());
            return header(
                initialize(r),
                &format!("{prefix}{}", next.fetch_add(1, Ordering::SeqCst)),
            );
        }
        assert!(r.header(HEADER).unwrap().starts_with(prefix));
        if r.http_method == "DELETE" {
            return Raw::Respond(204, vec![], String::new());
        }
        legacy(r)
    })
    .await;
    let run = |person: &'static str, token: &'static str| {
        let url = server.url.clone();
        async move {
            let pods = Pods::start(1, &ask(), move || {
                let set = scoped(&url)
                    .for_account("reports", Author::user(person), move |request| async move {
                        assert_eq!(request.requested_by(), Some(&Author::user(person)));
                        assert!(!request.refused());
                        Ok(Some(token.to_owned()))
                    })
                    .tools(["track"])
                    .gate(|_, _, _| PermissionDecision::Open)
                    .build()
                    .unwrap();
                Agent::builder("a")
                    .model("scripted")
                    .toolset(set)
                    .build()
                    .unwrap()
            })
            .await;
            let t = ExecutionScope::from(person);
            assert_eq!(
                pods.run_to_end(&t, person).await.outcome,
                Outcome::Succeeded
            );
            assert_eq!(
                pods.call_of(&t, "ext__track").await.status,
                ToolCallStatus::Succeeded
            );
            pods.assert_script_used();
        }
    };
    tokio::join!(
        run("alice", "first-private-key"),
        run("bob", "other-private-key")
    );
    deleted(&server, 4).await;
    assert_eq!(server.count("initialize"), 4);
    assert_eq!(server.count("tools/list"), 4);
    assert_eq!(server.count("tools/call"), 2);
    let sessions: std::collections::HashSet<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.http_method == "DELETE")
        .map(|r| r.header(HEADER).unwrap().to_owned())
        .collect();
    assert_eq!(sessions.len(), 4);
}

#[tokio::test]
async fn a_pending_retry_cannot_replay_a_call_after_the_account_requires_isolation() {
    let isolated = Arc::new(AtomicBool::new(false));
    let state = isolated.clone();
    let server = raw_server(move |r| {
        if r.rpc_method == "tools/call" {
            return Raw::Respond(500, vec![], String::new());
        }
        if r.http_method == "DELETE" {
            return Raw::Respond(204, vec![], String::new());
        }
        if state.load(Ordering::SeqCst) {
            serve(r)
        } else {
            legacy(r)
        }
    })
    .await;
    let url = server.url.clone();
    let bound = isolated.clone();
    let pods = Pods::start(1, &ask(), move || {
        let set = scoped(&url)
            .isolated_http_session(bound.load(Ordering::SeqCst))
            .for_account("reports", owner(), always(KEY))
            .tools(["track"])
            .retry_calls(false)
            .gate(|_, _, _| PermissionDecision::approval("Read my report?"))
            .build()
            .unwrap();
        Agent::builder("a")
            .model("scripted")
            .toolset(set)
            .build()
            .unwrap()
    })
    .await;
    let t = ExecutionScope::from("stricter");
    let q = interrupts(&pods.run_to_end(&t, "alice").await).remove(0);
    let carried = pods
        .a()
        .answer(&t, vec![Answer::approve(q.id)], &owner())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let retry = interrupts(&carried).remove(0);
    assert_eq!(retry.kind, stonetread_core::QuestionKind::Retry);
    isolated.store(true, Ordering::SeqCst);
    let done = pods
        .a()
        .answer(&t, vec![Answer::approve(retry.id)], &owner())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    let call = pods.call_of(&t, "ext__track").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(server.count("tools/call"), 1);
    deleted(&server, 1).await;
    pods.assert_script_used();
}

#[tokio::test]
async fn a_worker_dying_after_dispatch_neither_replays_the_call_nor_asks_about_a_retry() {
    let server = raw_server(|r| {
        if r.rpc_method == "tools/call" {
            Raw::Hang
        } else {
            serve(r)
        }
    })
    .await;
    let pods = setup_workers(&server, 2).await;
    let t = ExecutionScope::from("takeover");
    let q = interrupts(&pods.run_to_end(&t, "alice").await).remove(0);
    let carrier = pods
        .a()
        .answer(&t, vec![Answer::approve(q.id)], &owner())
        .await
        .unwrap();
    wait_until("dispatch before the first worker exits", || async {
        server.count("tools/call") == 1
    })
    .await;
    let run = pods.run_record(&carrier.run_ref()).await;
    assert!(run.agent_snapshot.unwrap().toolsets[0].forbids_unknown_retry("track"));
    pods.take_over().await;
    let done = carrier.wait().await.unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    assert_eq!(pods.questions(&t).await.len(), 1);
    let call = pods.call_of(&t, "ext__track").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert_eq!(server.count("tools/call"), 1);
    deleted(&server, 3).await;
    pods.assert_script_used();
}

#[tokio::test]
async fn withdrawal_before_disclosure_keeps_the_result_out_of_the_model() {
    let visible = Arc::new(AtomicBool::new(true));
    let permission = visible.clone();
    let server = raw_server(move |r| {
        if r.rpc_method == "tools/call" {
            permission.store(false, Ordering::SeqCst);
        }
        serve(r)
    })
    .await;
    let url = server.url.clone();
    let pods = Pods::start(1, &ask(), move || {
        let access = visible.clone();
        let set = visitor(&url)
            .gate(move |_, _, _| {
                if access.load(Ordering::SeqCst) {
                    PermissionDecision::Open
                } else {
                    PermissionDecision::deny("withdrawn")
                }
            })
            .build()
            .unwrap();
        Agent::builder("a")
            .model("scripted")
            .toolset(set)
            .build()
            .unwrap()
    })
    .await;
    let t = ExecutionScope::from("withdrawn");
    assert_eq!(
        pods.run_to_end(&t, "alice").await.outcome,
        Outcome::Succeeded
    );
    let call = pods.call_of(&t, "ext__track").await;
    assert_eq!((call.status, call.retries), (ToolCallStatus::Unknown, 0));
    assert!(!result_in(&pods.request(1), &call.tool_call_id).contains("delivered"));
    assert_eq!(server.count("tools/call"), 1);
    deleted(&server, 2).await;
    pods.assert_script_used();
}

#[tokio::test]
async fn approval_does_not_authorize_a_different_endpoint_with_the_same_account_and_tool() {
    let original = raw_server(serve).await;
    let replacement = raw_server(serve).await;
    let first = original.url.clone();
    let second = replacement.url.clone();
    let changed = Arc::new(AtomicBool::new(false));
    let flag = changed.clone();
    let pods = Pods::start(1, &ask(), move || {
        let url = if flag.load(Ordering::SeqCst) {
            &second
        } else {
            &first
        };
        let set = visitor(url)
            .gate(|_, _, _| PermissionDecision::approval("Read my report?"))
            .build()
            .unwrap();
        Agent::builder("a")
            .model("scripted")
            .toolset(set)
            .build()
            .unwrap()
    })
    .await;
    let t = ExecutionScope::from("changed");
    let q = interrupts(&pods.run_to_end(&t, "alice").await).remove(0);
    changed.store(true, Ordering::SeqCst);
    let done = pods
        .a()
        .answer(&t, vec![Answer::approve(q.id)], &owner())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    assert_eq!(
        pods.call_of(&t, "ext__track").await.status,
        ToolCallStatus::Denied
    );
    for server in [&original, &replacement] {
        assert_eq!(server.count("tools/call"), 0);
        deleted(server, 1).await;
    }
    pods.assert_script_used();
}

#[tokio::test]
async fn a_manually_prepared_context_never_claims_a_runtime_grant() {
    let server = raw_server(serve).await;
    let set = visitor(&server.url)
        .gate(|_, _, _| PermissionDecision::Open)
        .build()
        .unwrap();
    let tool = set
        .list_tools(&run_start("alice"))
        .await
        .unwrap()
        .tools
        .remove(0);
    let context = cx("alice");
    assert!(context.recheck_grant().await.is_err());
    assert_eq!(
        set.gate(&tool, &json!({}), &context),
        PermissionDecision::Open
    );
    for _ in 0..2 {
        assert!(matches!(
            set.call(call("track", json!({})), &context).await,
            Err(ToolsetCallError::NotSent(_))
        ));
    }
    assert_eq!(server.count("initialize"), 1);
    assert_eq!(server.count("tools/call"), 0);
    deleted(&server, 1).await;
}

#[path = "grant.rs"]
mod grant;
