//! Exercise the grant used by a real tool dispatch while HTTP is in flight.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use stonetread_core::{
    AllowedBy, ExecutionScope, NewGrant, Outcome, PermissionDecision, ToolCallStatus,
    ToolConnection,
};
use tokio::sync::Notify;

use super::{Pods, Raw, ask, deleted, owner, raw_server, result_in, serve, visitor, wait_until};
use crate::support::engine::agent_with;

fn grant() -> NewGrant {
    NewGrant::new("a", "reports.track")
        .with_connection(&ToolConnection::new("reports", owner()).expect("reports connection"))
        .every_thread()
        .requested_by(owner())
        .granted_by(owner())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Change {
    None,
    Expire,
    Revoke,
    Fallback,
    Reissue,
    Renew,
    SwitchApprover,
    Takeover,
}

async fn during_response(sent: bool, change: Change) {
    let release = Arc::new(Notify::new());
    let hold = release.clone();
    let lists = AtomicUsize::new(0);
    let server = raw_server(move |r| {
        let answer = serve(r);
        let pause = if sent {
            r.rpc_method == "tools/call"
        } else {
            r.rpc_method == "tools/list" && lists.fetch_add(1, Ordering::SeqCst) == 1
        };
        if pause {
            Raw::After(hold.clone(), Box::new(answer))
        } else {
            answer
        }
    })
    .await;
    let url = server.url.clone();
    let pods = Pods::start(2, &ask(), move || {
        agent_with(
            visitor(&url)
                .gate(|_, _, _| {
                    PermissionDecision::approval("Read my report?").remember("reports.track")
                })
                .build()
                .expect("toolset with remembered access"),
        )
    })
    .await;
    let t = ExecutionScope::from("reports");
    let original = pods
        .a()
        .grant(grant().expires_in(Duration::from_secs(5)))
        .await
        .expect("grant");
    let run = pods.run(&t, "alice").await;
    wait_until("the held response", || async {
        if sent {
            server.count("tools/call") == 1
        } else {
            server.count("tools/list") == 2
        }
    })
    .await;
    let row = pods.call_of(&t, "ext__track").await;
    assert_eq!(row.status, ToolCallStatus::Running);
    assert_eq!(row.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(row.grant_id, Some(original.id));
    update(&pods, change, original.id).await;
    release.notify_one();
    let result = run.wait().await.expect("carrier completes");
    assert_eq!(result.outcome, Outcome::Succeeded, "{change:?}");
    let row = pods.call_of(&t, "ext__track").await;
    let expected = match (sent, change) {
        (_, Change::None) => ToolCallStatus::Succeeded,
        (true, _) => ToolCallStatus::Unknown,
        (false, _) => ToolCallStatus::Failed,
    };
    assert_eq!((row.status, row.retries), (expected, 0), "{change:?}");
    assert_eq!(row.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(row.grant_id, Some(original.id));
    assert_eq!(
        result_in(&pods.request(1), &row.tool_call_id).contains("delivered"),
        change == Change::None
    );
    assert_eq!(
        server.count("tools/call"),
        usize::from(sent || change == Change::None)
    );
    assert_eq!(pods.questions(&t).await.len(), 0);
    deleted(&server, 2).await;
    pods.assert_script_used();
}

async fn update(pods: &Pods, change: Change, id: stonetread_core::GrantId) {
    match change {
        Change::None => {}
        Change::Expire => pods.clock.advance(Duration::from_secs(6)),
        Change::Revoke | Change::Reissue | Change::Fallback | Change::Takeover => {
            pods.a().revoke_grant(id, &owner()).await.expect("revoke");
            let replacement = match change {
                Change::Fallback => NewGrant::new("a", "reports.track")
                    .with_connection(
                        &ToolConnection::new("reports", owner()).expect("reports connection"),
                    )
                    .every_thread()
                    .any_requester()
                    .granted_by(owner()),
                Change::Reissue => grant(),
                Change::Takeover => return pods.take_over().await,
                _ => return,
            };
            let new = pods.a().grant(replacement).await.expect("replacement");
            assert_ne!(new.id, id);
        }
        Change::Renew | Change::SwitchApprover => {
            let updated = if change == Change::Renew {
                grant().expires_in(Duration::from_secs(120))
            } else {
                grant().granted_by(stonetread_core::Author::user("bob"))
            };
            let updated = pods.a().grant(updated).await.expect("updated grant");
            assert_eq!(updated.id, id);
        }
    }
}

#[tokio::test]
async fn a_grant_must_still_match_after_the_final_listing_and_before_disclosure() {
    for sent in [false, true] {
        for change in [
            Change::None,
            Change::Expire,
            Change::Revoke,
            Change::Fallback,
            Change::Reissue,
            Change::Renew,
            Change::SwitchApprover,
        ] {
            during_response(sent, change).await;
        }
    }
}

#[tokio::test]
async fn losing_the_worker_after_revocation_keeps_the_evidence_and_never_resends() {
    during_response(true, Change::Takeover).await;
}
