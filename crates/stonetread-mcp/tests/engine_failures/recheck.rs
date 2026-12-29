//! Exercise the application gate and the original grant through a real HTTP POST.
use std::sync::{Mutex, atomic::AtomicBool};

use stonetread_core::{NewGrant, ToolConnection, ToolTarget, ToolsetPolicy};
use stonetread_mcp::McpCheckPhase::{BeforeResult, BeforeSend};
use tokio::sync::Notify;

use super::*;

const MARKER: &str = "private-marker";
fn owner() -> Author {
    Author::user("reader")
}

#[tokio::test]
async fn an_open_gate_or_single_approval_cannot_outlive_the_bound_account() {
    for approve in [false, true] {
        for after in [false, true] {
            let live = Arc::new(AtomicBool::new(true));
            let service = live.clone();
            let server = answering(move |_, r| {
                assert!(after);
                service.store(false, Ordering::Release);
                Raw::tool_text(&r.id, MARKER)
            })
            .await;
            let url = server.url.clone();
            let pods = Pods::start(1, &script(), move || {
                let granted = live.clone();
                let prepare = live.clone();
                agent_with(
                    toolset(&url)
                        .for_account("room", owner(), move |r| {
                            if !after && matches!(r.purpose(), CredentialPurpose::Call { .. }) {
                                prepare.store(false, Ordering::Release);
                            }
                            std::future::ready(Ok(Some("sample".into())))
                        })
                        .gate(move |_, _, _| {
                            if !granted.load(Ordering::Acquire) {
                                PermissionDecision::deny("access ended")
                            } else if approve {
                                PermissionDecision::approval("Share the reading?")
                            } else {
                                PermissionDecision::Open
                            }
                        })
                        .idempotent(["echo"])
                        .build()
                        .unwrap(),
                )
            })
            .await;
            let t = ExecutionScope::from("reading");
            let mut end = pods.run_to_end(&t, "reader").await;
            if approve {
                let approval = interrupts(&end).remove(0);
                end = pods
                    .a()
                    .answer(&t, vec![Answer::approve(approval.id)], &owner())
                    .await
                    .unwrap()
                    .wait()
                    .await
                    .unwrap();
            }
            assert_eq!(end.outcome, Outcome::Succeeded);
            let row = pods.call_of(&t, "ext__echo").await;
            assert_eq!(
                row.status,
                if after {
                    ToolCallStatus::Unknown
                } else {
                    ToolCallStatus::Failed
                }
            );
            assert_eq!(row.retries, 0);
            assert_eq!(server.count("tools/call"), usize::from(after));
            assert!(!result_in(&pods.request(1), &row.tool_call_id).contains(MARKER));
            assert_eq!(pods.questions(&t).await.len(), usize::from(approve));
            pods.assert_script_used();
        }
    }
}

#[tokio::test]
async fn the_async_host_check_can_refuse_an_open_gate_or_withhold_an_rpc_error() {
    for denied in [BeforeSend, BeforeResult] {
        let server = answering(move |_, r| Raw::rpc_error(200, &r.id, -32003, MARKER)).await;
        let url = server.url.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let pods = Pods::start(1, &script(), move || {
            let seen = seen.clone();
            agent_with(
                toolset(&url)
                    .policy(ToolsetPolicy::ask().open(["echo"]))
                    .recheck(move |phase, call, cx| {
                        let seen = seen.clone();
                        async move {
                            tokio::task::yield_now().await;
                            assert_eq!(cx.requested_by(), Some(&owner()));
                            assert_eq!(call.tool, "echo");
                            assert_eq!(call.arguments, json!({"text":"hi"}));
                            seen.lock().unwrap().push(phase);
                            phase != denied
                        }
                    })
                    .build()
                    .unwrap(),
            )
        })
        .await;
        let t = ExecutionScope::from("reading");
        let end = pods.run_to_end(&t, "reader").await;
        assert_eq!(end.outcome, Outcome::Succeeded);
        let row = pods.call_of(&t, "ext__echo").await;
        let sent = denied == BeforeResult;
        assert_eq!(
            row.status,
            if sent {
                ToolCallStatus::Unknown
            } else {
                ToolCallStatus::Failed
            }
        );
        assert_eq!(server.count("tools/call"), usize::from(sent));
        assert_eq!(
            *events.lock().unwrap(),
            if sent {
                vec![BeforeSend, BeforeResult]
            } else {
                vec![BeforeSend]
            }
        );
        assert!(!result_in(&pods.request(1), &row.tool_call_id).contains(MARKER));
        pods.assert_script_used();
    }
}

#[tokio::test]
async fn remember_checks_the_original_row_after_preparation_and_after_the_post() {
    for after in [false, true] {
        let location = ToolTarget::new("room", "north").unwrap();
        let fixed = location.clone();
        let release = Arc::new(Notify::new());
        let hold = release.clone();
        let server = answering(move |_, r| {
            Raw::After(hold.clone(), Box::new(Raw::tool_text(&r.id, MARKER)))
        })
        .await;
        let url = server.url.clone();
        let entered = Arc::new(Notify::new());
        let notify = entered.clone();
        let start = release.clone();
        let pods = Pods::start(1, &script(), move || {
            let start = start.clone();
            let notify = notify.clone();
            agent_with(
                toolset(&url)
                    .target(fixed.clone())
                    .for_account("room", owner(), move |r| {
                        let start = start.clone();
                        let notify = notify.clone();
                        async move {
                            if !after && matches!(r.purpose(), CredentialPurpose::Call { .. }) {
                                notify.notify_one();
                                start.notified().await;
                            }
                            Ok(Some("sample".into()))
                        }
                    })
                    .gate(|_, _, _| PermissionDecision::approval("Read?").remember("room.read"))
                    .build()
                    .unwrap(),
            )
        })
        .await;
        let id = pods
            .a()
            .grant(
                NewGrant::new("a", "room.read")
                    .with_connection(&ToolConnection::new("room", owner()).unwrap())
                    .target(&location)
                    .every_thread()
                    .requested_by(owner())
                    .granted_by(owner()),
            )
            .await
            .unwrap()
            .id;
        let t = ExecutionScope::from("reading");
        let handle = pods.run(&t, "reader").await;
        if after {
            wait_until("accepted", || async { server.count("tools/call") == 1 }).await;
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
        }
        pods.a().revoke_grant(id, &owner()).await.unwrap();
        release.notify_one();
        assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Succeeded);
        let row = pods.call_of(&t, "ext__echo").await;
        assert_eq!(row.allowed_by, Some(AllowedBy::Grant));
        assert_eq!(row.grant_id, Some(id));
        assert_eq!(
            row.status,
            if after {
                ToolCallStatus::Unknown
            } else {
                ToolCallStatus::Failed
            }
        );
        assert_eq!(server.count("tools/call"), usize::from(after));
        assert!(!result_in(&pods.request(1), &row.tool_call_id).contains(MARKER));
        pods.assert_script_used();
    }
}
