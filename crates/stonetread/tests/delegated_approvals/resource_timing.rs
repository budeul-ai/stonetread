//! Resource permissions never extend a task or inherit its longer lifetime.
use super::*;
use stonetread::{GrantQuery, QuestionKind};

both!("stg_qa_clock"; expired_approval, revoked_on_reconnect, grant_ttl);

fn limited(seconds: u64) -> TaskOptions {
    options().task_timeout(Duration::from_secs(seconds))
}

async fn expired_approval(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "account").await;
    app.script("records", [Reply::call("inspect", json!({}))]);
    let t = rt
        .start_task(
            stonetread::TaskRequest::new(&app.thread, "records", &app.user, "before", "Inspect")
                .options(limited(60)),
        )
        .await
        .unwrap();
    let q = app.question(&t).await;
    rt.test_control().kill().await;
    drop(rt);
    app.clock.advance(Duration::from_secs(61));
    let next = service.runtime(&app, &app.peer, "account").await;
    let t2 = next
        .start_task(
            stonetread::TaskRequest::new(&app.thread, "records", &app.user, "before", "Inspect")
                .options(limited(60)),
        )
        .await
        .unwrap();
    assert_eq!(t.id(), t2.id());
    let answer = Answer::approve(&q.id).remember(Remember::Thread);
    assert!(next.answer(&app.thread, [answer], &app.user).await.is_err());
    assert_eq!(t2.wait().await.unwrap().status, TaskStatus::Expired);
    assert_eq!(
        next.grants(GrantQuery::new().thread(&app.thread))
            .await
            .unwrap(),
        []
    );
    assert_eq!(service.calls(), 0);
    app.finish(next).await;
}

async fn revoked_on_reconnect(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "account").await;
    let grant = remember(&app, &rt, "first").await;
    rt.shutdown().await;
    let next = service.runtime(&app, &app.peer, "account").await;
    next.revoke_grant(grant.id, &app.user).await.unwrap();
    let later = task(&app, &next, "next", limited(7_200)).await;
    let q = app.question(&later).await;
    assert_eq!(q.kind, QuestionKind::Approval);
    assert_eq!(service.calls(), 1);
    app.answer(&next, Answer::reject(q.id)).await;
    completed(&later).await;
    assert_eq!(service.calls(), 1);
    app.finish(next).await;
}

async fn grant_ttl(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "account").await;
    let first = task(&app, &rt, "first", limited(7_200)).await;
    let q = app.question(&first).await;
    app.answer(&rt, Answer::approve(&q.id).remember(Remember::Thread))
        .await;
    completed(&first).await;
    app.clock.advance(Duration::from_secs(30));
    completed(&task(&app, &rt, "within", limited(7_200)).await).await;
    assert_eq!(service.calls(), 2);
    app.clock.advance(Duration::from_secs(31));
    let after = task(&app, &rt, "after", limited(7_200)).await;
    let q2 = app.question(&after).await;
    assert_ne!(q.id, q2.id);
    app.answer(&rt, Answer::reject(q2.id)).await;
    completed(&after).await;
    assert_eq!(service.calls(), 2);
    app.finish(rt).await;
}
