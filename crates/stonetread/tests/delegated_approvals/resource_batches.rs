//! Earlier ordered tools can invalidate a resource after the batch has resumed.
use super::*;
use stonetread::{GrantQuery, QuestionKind, ToolOutcomeReason};

both!("stg_qa_resource"; first_approval, explicit_retry, expires_in_batch, revoked_in_batch);

async fn first_approval(app: App) {
    changed_version(app, false).await;
}

async fn explicit_retry(app: App) {
    changed_version(app, true).await;
}

async fn pair(app: &App, rt: &Runtime) -> TaskHandle {
    app.script(
        "records",
        [
            Reply::call("rotate", json!({})).and_call("inspect", json!({})),
            Reply::text("Done"),
        ],
    );
    rt.start_task(
        stonetread::TaskRequest::new(&app.thread, "records", &app.user, "batch", "Inspect")
            .reuse_resource_grants(true),
    )
    .await
    .unwrap()
}

async fn approve_pair(app: &App, rt: &Runtime, active: &TaskHandle, kind: QuestionKind) {
    let pending = active.wait_for_questions(&app.user).await.unwrap().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().all(|q| q.kind == kind));
    let answers = pending
        .iter()
        .map(|q| Answer::approve(&q.id))
        .collect::<Vec<_>>();
    rt.answer(&app.thread, answers, &app.user).await.unwrap();
}

async fn changed_version(app: App, retry: bool) {
    let service = Service::default();
    service.policy.lock().unwrap().unknown = retry;
    let execution = service.policy.clone();
    let gate = service.policy.clone();
    let rotate = Tool::builder("rotate")
        .description("Rotate the active version.")
        .input_schema(json!({"type":"object"}))
        .function(move |_, _| {
            let mut policy = execution.lock().unwrap();
            if !policy.unknown {
                policy.revision = "record-5/version-2";
            }
            std::future::ready(if policy.unknown {
                Err(ToolError::unknown("no response"))
            } else {
                Ok("rotated")
            })
        })
        .ordered()
        .gate(move |_, cx| gate.lock().unwrap().approval(cx));
    let rt = app
        .builder(&app.store)
        .agent(
            agent("records")
                .collaboration(Collaboration::new())
                .tool(rotate)
                .tool(service.tool("inspect", "connection").ordered())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let active = pair(&app, &rt).await;
    approve_pair(&app, &rt, &active, QuestionKind::Approval).await;
    if retry {
        let questions = active.wait_for_questions(&app.user).await.unwrap().unwrap();
        assert!(
            questions
                .iter()
                .all(|q| q.kind == QuestionKind::Retry && q.remember.is_none())
        );
        service.policy.lock().unwrap().unknown = false;
        approve_pair(&app, &rt, &active, QuestionKind::Retry).await;
    }
    completed(&active).await;
    let results = active.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(results[0].status, ToolCallStatus::Succeeded);
    assert_eq!(results[1].tool, "inspect");
    let (status, reason) = if retry {
        (ToolCallStatus::Unknown, ToolOutcomeReason::ResultUnknown)
    } else {
        (ToolCallStatus::Denied, ToolOutcomeReason::RecheckFailed)
    };
    assert_eq!(
        (results[1].status, results[1].reason),
        (status, Some(reason))
    );
    assert_eq!(service.calls(), usize::from(retry));
    app.finish(rt).await;
}

async fn expires_in_batch(app: App) {
    grant_lost(app, false).await;
}

async fn revoked_in_batch(app: App) {
    grant_lost(app, true).await;
}

async fn grant_lost(app: App, revoke: bool) {
    let service = Service::default();
    let clock = app.clock.clone();
    let store = app.peer.clone();
    let by = app.user.clone();
    let thread = app.thread.clone();
    let rotate = Tool::builder("rotate")
        .description("End the active permission.")
        .input_schema(json!({"type":"object"}))
        .function(move |_, _| {
            let (clock, store, by, thread) =
                (clock.clone(), store.clone(), by.clone(), thread.clone());
            async move {
                if revoke {
                    let grants = store
                        .grants(&GrantQuery::new().thread(&thread))
                        .await
                        .unwrap();
                    assert!(store.revoke_grant(grants[0].id, &by).await.unwrap());
                } else {
                    clock.advance(Duration::from_secs(61));
                }
                Ok::<_, ToolError>("done")
            }
        })
        .ordered()
        .open();
    let rt = app
        .builder(&app.store)
        .worker(stonetread::WorkerSettings {
            lease_duration: Duration::from_secs(180),
            ..crate::support::test_worker()
        })
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(300)),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(
            agent("records")
                .collaboration(Collaboration::new())
                .tool(rotate)
                .tool(service.tool("inspect", "connection").ordered())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    remember(&app, &rt, "initial").await;
    let active = pair(&app, &rt).await;
    completed(&active).await;
    let results = active.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(results[0].status, ToolCallStatus::Succeeded);
    assert_eq!(results[1].status, ToolCallStatus::Denied);
    // A revoked or expired grant does not produce a result. Even a stale
    // local copy marked successful must be checked against the stored call.
    assert!(
        active
            .tool_result(&app.user, &results[1])
            .await
            .unwrap()
            .is_none()
    );
    let mut stale = results[1].clone();
    stale.status = ToolCallStatus::Succeeded;
    stale.reason = None;
    assert!(
        active
            .tool_result(&app.user, &stale)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(service.calls(), 1);
    let fresh = task(&app, &rt, approved_resource(&app, "fresh")).await;
    let ask = app.question(&fresh).await;
    assert_eq!(ask.kind, QuestionKind::Approval);
    app.answer(&rt, Answer::reject(ask.id)).await;
    completed(&fresh).await;
    app.finish(rt).await;
}
