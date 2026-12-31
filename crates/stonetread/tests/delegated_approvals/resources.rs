//! A host can offer a bounded resource approval without giving a task other
//! permissions already granted in the public thread.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use stonetread::testing::ScriptedToolset;
use stonetread::{Ask, RememberOffer};
use stonetread::{
    ErrorCode, Grant, GrantQuery, NewGrant, QuestionKind, ToolOutcomeReason, ToolTarget,
};

both!("stg_qa_resource"; lifecycle, scope, recheck, recovery, account_owner);

fn inspect(app: &App, id: &str) -> TaskRequest {
    TaskRequest::new(&app.thread, "records", &app.user, id, "Inspect")
}

fn approved_resource(app: &App, id: &str) -> TaskRequest {
    inspect(app, id).reuse_resource_grants(true)
}

#[derive(Clone)]
struct Policy {
    revision: &'static str,
    action: &'static str,
    seconds: u64,
    change_on_use: bool,
    unknown: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            revision: "record-5/version-1",
            action: "read",
            seconds: 60,
            change_on_use: false,
            unknown: false,
        }
    }
}

impl Policy {
    fn approval(&self, cx: &ToolContext) -> PermissionDecision {
        let resource = if self.change_on_use && cx.approved_by().is_some() {
            "record-5/version-2"
        } else {
            self.revision
        };
        let offer =
            RememberOffer::for_resource(self.action, resource, Duration::from_secs(self.seconds))
                .unwrap();
        PermissionDecision::Approval(Ask::new("Read this record?").remember(offer))
    }
}

#[derive(Default)]
struct Service {
    policy: Arc<Mutex<Policy>>,
    count: Arc<AtomicUsize>,
    joint: bool,
}

impl Service {
    fn tool(&self, name: &str, target: &str) -> Tool {
        let policy = self.policy.clone();
        let when_run = self.policy.clone();
        let count = self.count.clone();
        Tool::builder(name)
            .description("Read one record.")
            .input_schema(json!({"type":"object"}))
            .function(move |cx, _| {
                assert_eq!(cx.approved_by(), cx.requested_by());
                count.fetch_add(1, Ordering::SeqCst);
                let unknown = when_run.lock().unwrap().unknown;
                async move {
                    if unknown {
                        Err(ToolError::unknown("no response"))
                    } else {
                        Ok("read")
                    }
                }
            })
            .with_target(ToolTarget::new("docs", target).unwrap())
            .idempotent()
            .gate(move |_, cx| policy.lock().unwrap().approval(cx))
    }

    async fn runtime(&self, app: &App, store: &Arc<dyn Store>, target: &str) -> Runtime {
        let mut builder = app.builder(store);
        if self.joint {
            let policy = self.policy.clone();
            builder =
                builder.gate(move |_, cx| std::future::ready(policy.lock().unwrap().approval(&cx)));
        }
        for key in ["records", "other"] {
            builder = builder.agent(
                agent(key)
                    .collaboration(Collaboration::new())
                    .tool(self.tool("inspect", target))
                    .tool(self.tool("another", target))
                    .build()
                    .unwrap(),
            );
        }
        builder.build().await.unwrap()
    }

    fn calls(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

async fn task(app: &App, rt: &Runtime, request: TaskRequest) -> TaskHandle {
    app.script(
        "records",
        [Reply::call("inspect", json!({})), Reply::text("done")],
    );
    rt.start_task(request).await.unwrap()
}

async fn remember(app: &App, rt: &Runtime, id: &str) -> Grant {
    let first = task(app, rt, approved_resource(app, id)).await;
    let q = app.question(&first).await;
    assert!(q.remember.as_ref().is_some_and(RememberOffer::is_resource));
    app.answer(rt, Answer::approve(&q.id).remember(Remember::Thread))
        .await;
    completed(&first).await;
    rt.grants(GrantQuery::new().thread(&app.thread))
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.question_id.as_ref() == Some(&q.id))
        .unwrap()
}

async fn lifecycle(app: App) {
    let service = Service {
        joint: true,
        ..Service::default()
    };
    let first = service.runtime(&app, &app.store, "connection-1").await;
    let peer = service.runtime(&app, &app.peer, "connection-1").await;
    let active = task(&app, &first, approved_resource(&app, "first")).await;
    let q = app.question(&active).await;
    let offer = q.remember.as_ref().unwrap();
    assert!(offer.is_resource());
    assert_eq!(offer.upto, Remember::Thread);
    assert_eq!(offer.expires_in, Some(Duration::from_secs(60)));
    assert!(!offer.key.contains("record-5"));
    assert_eq!(app.questions(&peer).await, std::slice::from_ref(&q));
    let answer = |scope| Answer::approve(&q.id).remember(scope);
    assert_eq!(
        peer.answer(&app.thread, [answer(Remember::Always)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::RememberNotOffered
    );
    let (a, b) = tokio::join!(
        first.answer(&app.thread, [answer(Remember::Thread)], &app.user),
        peer.answer(&app.thread, [answer(Remember::Thread)], &app.user)
    );
    assert!(a.is_ok() ^ b.is_ok());
    assert_eq!(
        a.err().or_else(|| b.err()).unwrap().code(),
        ErrorCode::QuestionNotPending
    );
    completed(&active).await;
    assert_eq!(service.calls(), 1);
    first.shutdown().await;
    peer.shutdown().await;
    let rt = service.runtime(&app, &app.peer, "connection-1").await;
    let grants = rt
        .grants(GrantQuery::new().thread(&app.thread))
        .await
        .unwrap();
    let [grant] = grants.as_slice() else {
        panic!("expected a single grant")
    };
    assert!(grant.is_resource());
    assert_eq!(grant.key, offer.key);
    let expected =
        RememberOffer::for_resource("read", "record-5/version-1", Duration::from_secs(60))
            .unwrap()
            .bind_tool("inspect", None, None)
            .unwrap();
    assert_eq!(expected, *offer);
    assert_eq!(grant.granted_by, app.user);
    let unattended = |id: &str| approved_resource(&app, id).refuse_questions(true);
    completed(&task(&app, &rt, unattended("again")).await).await;
    assert_eq!(service.calls(), 2);
    app.clock.advance(Duration::from_secs(61));
    completed(&task(&app, &rt, unattended("expired")).await).await;
    assert_eq!(service.calls(), 2);
    let renewed = remember(&app, &rt, "renew").await;
    completed(&task(&app, &rt, unattended("renewed")).await).await;
    assert_eq!(service.calls(), 4);
    rt.revoke_grant(renewed.id, &app.user).await.unwrap();
    completed(&task(&app, &rt, unattended("revoked")).await).await;
    assert_eq!(service.calls(), 4);
    app.finish(rt).await;
}

async fn check_manual_grants(app: &App, rt: &Runtime, grant: &Grant) {
    assert_eq!(grant.account, None);
    let target = grant.target.as_ref().unwrap();
    for other in [
        NewGrant::new("records", &grant.key)
            .thread(&app.thread)
            .requested_by(&app.user),
        NewGrant::new("records", &grant.key)
            .every_thread()
            .any_requester(),
    ] {
        assert_eq!(
            rt.grant(other.target(target).granted_by(&app.user))
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    let other = rt
        .grant(
            NewGrant::new("records", "read")
                .every_thread()
                .any_requester()
                .target(target)
                .granted_by(&app.user),
        )
        .await
        .unwrap();
    assert!(!other.is_resource());
}

async fn scope(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "connection-1").await;
    let grant = remember(&app, &rt, "grant").await;
    check_manual_grants(&app, &rt, &grant).await;
    let unattended = |id: &str| approved_resource(&app, id).refuse_questions(true);
    for request in [
        inspect(&app, "default"),
        inspect(&app, "broad").reuse_thread_grants(true),
    ] {
        let q = task(&app, &rt, request).await;
        let ask = app.question(&q).await;
        assert!(ask.remember.is_none());
        app.answer(&rt, Answer::reject(&ask.id)).await;
        completed(&q).await;
    }
    for (id, agent, tool, thread, by) in [
        (
            "agent",
            "other",
            "inspect",
            app.thread.clone(),
            app.user.clone(),
        ),
        (
            "tool",
            "records",
            "another",
            app.thread.clone(),
            app.user.clone(),
        ),
        (
            "thread",
            "records",
            "inspect",
            ThreadId::generate(),
            app.user.clone(),
        ),
        (
            "user",
            "records",
            "inspect",
            app.thread.clone(),
            Author::user("other"),
        ),
    ] {
        app.script(agent, [Reply::call(tool, json!({})), Reply::text("done")]);
        let request = TaskRequest::new(thread, agent, &by, id, "Inspect")
            .reuse_resource_grants(true)
            .refuse_questions(true);
        let t = rt.start_task(request).await.unwrap();
        completed(&t).await;
        assert_eq!(
            t.tool_outcomes(&by).await.unwrap()[0].status,
            ToolCallStatus::Denied
        );
    }
    for (id, policy) in [
        (
            "action",
            Policy {
                action: "archive",
                ..Policy::default()
            },
        ),
        (
            "revision",
            Policy {
                revision: "record-5/version-2",
                ..Policy::default()
            },
        ),
        (
            "record",
            Policy {
                revision: "record-6/version-1",
                ..Policy::default()
            },
        ),
        (
            "lifetime",
            Policy {
                seconds: 120,
                ..Policy::default()
            },
        ),
    ] {
        *service.policy.lock().unwrap() = policy;
        completed(&task(&app, &rt, unattended(id)).await).await;
    }
    *service.policy.lock().unwrap() = Policy::default();
    rt.shutdown().await;
    let rt = service.runtime(&app, &app.peer, "connection-2").await;
    completed(&task(&app, &rt, unattended("connection")).await).await;
    assert_eq!(service.calls(), 1);
    app.finish(rt).await;
}

async fn recheck(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "connection").await;
    let q = task(&app, &rt, approved_resource(&app, "first")).await;
    let pending = app.question(&q).await;
    service.policy.lock().unwrap().revision = "new";
    app.answer(&rt, Answer::approve(pending.id)).await;
    completed(&q).await;
    assert_eq!(service.calls(), 0);
    remember(&app, &rt, "remember").await;
    service.policy.lock().unwrap().change_on_use = true;
    let t = task(&app, &rt, approved_resource(&app, "changed")).await;
    completed(&t).await;
    assert_eq!(
        t.tool_outcomes(&app.user).await.unwrap()[0].status,
        ToolCallStatus::Denied
    );
    assert_eq!(service.calls(), 1);
    // Resource mode cannot reuse an unrelated ordinary permission.
    let send = rt
        .grant(
            NewGrant::new("mail", "mail.send")
                .thread(&app.thread)
                .requested_by(&app.user)
                .granted_by(&app.user),
        )
        .await
        .unwrap();
    assert!(!send.is_resource());
    app.script("mail", [super::send("one"), Reply::text("done")]);
    let mail = rt
        .start_task(app.mail("mail").reuse_resource_grants(true))
        .await
        .unwrap();
    let ask = app.question(&mail).await;
    assert!(ask.remember.is_none());
    app.answer(&rt, Answer::reject(ask.id)).await;
    completed(&mail).await;
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn recovery(app: App) {
    let service = Service::default();
    let rt = service.runtime(&app, &app.store, "connection").await;
    remember(&app, &rt, "remember").await;
    service.policy.lock().unwrap().unknown = true;
    let t = task(&app, &rt, approved_resource(&app, "unknown")).await;
    let prompt = app.question(&t).await;
    assert_eq!(prompt.kind, QuestionKind::Retry);
    assert!(prompt.remember.is_none());
    assert_eq!(service.calls(), 2);
    app.answer(&rt, Answer::reject(&prompt.id)).await;
    completed(&t).await;
    assert_eq!(
        t.tool_outcomes(&app.user).await.unwrap()[0].reason,
        Some(ToolOutcomeReason::ResultUnknown)
    );
    assert_eq!(service.calls(), 2);
    app.finish(rt).await;
}

async fn account_owner(app: App) {
    let setup = |name: &str| {
        let owner = Author::user(name);
        let tool = ScriptedToolset::new("docs")
            .tool("get", "Get")
            .account("shared-label")
            .account_owner(owner.clone())
            .gate(|_, _, cx| Policy::default().approval(cx));
        let rt = app.builder(&app.store).agent(
            agent("reader")
                .collaboration(Collaboration::new())
                .toolset(tool.clone())
                .build()
                .unwrap(),
        );
        (rt, tool, owner)
    };
    for (id, by) in [
        ("original", "owner"),
        ("repeat", "owner"),
        ("transfer", "other-owner"),
    ] {
        let (builder, tool, owner) = setup(by);
        let rt = builder.build().await.unwrap();
        app.script(
            "reader",
            [Reply::call("docs__get", json!({})), Reply::text("done")],
        );
        let task = rt
            .start_task(
                stonetread::TaskRequest::new(&app.thread, "reader", &app.user, id, "Read")
                    .reuse_resource_grants(true),
            )
            .await
            .unwrap();
        if id != "repeat" {
            let q = task
                .wait_for_questions(&owner)
                .await
                .unwrap()
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(app.questions(&rt).await, []);
            let expected =
                RememberOffer::for_resource("read", "record-5/version-1", Duration::from_secs(60))
                    .unwrap()
                    .bind_tool("docs__get", Some("docs"), Some(&owner))
                    .unwrap();
            assert_eq!(q.remember.as_ref(), Some(&expected));
            let answer = if id == "original" {
                Answer::approve(&q.id).remember(Remember::Thread)
            } else {
                Answer::reject(&q.id)
            };
            rt.answer(&app.thread, [answer], &owner).await.unwrap();
        }
        completed(&task).await;
        assert_eq!(tool.calls().len(), usize::from(id != "transfer"));
        rt.shutdown().await;
    }
    app.model.assert_done();
}

#[path = "resource_batches.rs"]
mod batches;

#[path = "resource_timing.rs"]
mod timing;
