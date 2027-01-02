//! Permission boundaries at task admission, question display and answer time.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use stonetread::AnswerKind;
use stonetread::agui;
use stonetread::testing::ScriptedToolset;
use stonetread::{ErrorCode, GrantQuery, NewGrant, ToolOutcomeReason};

async fn grant_options(app: App) {
    for ask in [false, true] {
        let rt = app
            .builder(&app.store)
            .delegated_approvals(ask)
            .build()
            .await
            .unwrap();
        rt.append(&app.thread, [Message::user("Mail").author(&app.user)])
            .await
            .unwrap();
        for grant in [false, true] {
            let existing = if grant {
                Some(
                    rt.grant(
                        NewGrant::new("mail", "mail.send")
                            .thread(&app.thread)
                            .requested_by(&app.user)
                            .granted_by(&app.user),
                    )
                    .await
                    .unwrap(),
                )
            } else {
                None
            };
            for reuse in [false, true] {
                let id = format!("ask-{ask}-grant-{grant}-reuse-{reuse}");
                let request = app.mail(&id).reuse_thread_grants(reuse);
                app.script("mail", [send(&id), Reply::text("Done")]);
                let before = app.sent().len();
                let task = rt.start_task(request).await.unwrap();
                if ask && !(reuse && grant) {
                    let q = app.question(&task).await;
                    assert_eq!(q.remember.is_some(), reuse);
                    assert_eq!(app.sent().len(), before);
                    app.answer(&rt, Answer::reject(q.id)).await;
                }
                completed(&task).await;
                let outcomes = task.tool_outcomes(&app.user).await.unwrap();
                assert_eq!(outcomes.len(), 1);
                let status = if reuse && grant {
                    ToolCallStatus::Succeeded
                } else if ask {
                    ToolCallStatus::Rejected
                } else {
                    ToolCallStatus::Denied
                };
                assert_eq!(outcomes[0].status, status, "{id}");
                assert_eq!(
                    app.sent().len(),
                    before + usize::from(grant && reuse),
                    "{id}"
                );
            }
            if let Some(existing) = existing {
                rt.revoke_grant(existing.id, &app.user).await.unwrap();
            }
        }
        rt.shutdown().await;
    }
    app.model.assert_done();
}

async fn remember_on_the_originating_thread(app: App) {
    let rt = app.builder(&app.store).build().await.unwrap();
    app.script("mail", [send("one"), Reply::text("Sent")]);
    let msg = Message::user("Make a delivery").id("user-request");
    let request = TaskRequest::for_message(&app.thread, "mail", &app.user, msg);
    let reuse = request.clone().reuse_thread_grants(true);
    let task = rt.start_task(reuse.clone()).await.unwrap();
    let q = app.question(&task).await;
    assert!(q.remember.is_some());
    for changed in [reuse.refuse_questions(true), request] {
        let retry = rt.start_task(changed).await;
        assert_eq!(retry.err().unwrap().code(), ErrorCode::InvalidArgument);
    }
    app.answer(&rt, Answer::approve(&q.id).remember(Remember::Thread))
        .await;
    completed(&task).await;
    let grants = rt
        .grants(GrantQuery::new().thread(&app.thread))
        .await
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].question_id.as_ref(), Some(&q.id));
    assert_eq!(grants[0].requested_by.as_ref(), Some(&app.user));

    // A worker allowed to reuse the requester's grant cannot use it for someone else.
    app.script("mail", [send("other"), Reply::text("Done")]);
    let other = rt
        .start_task(
            stonetread::TaskRequest::new(
                &app.thread,
                "mail",
                &Author::user("other"),
                "other",
                "Send",
            )
            .reuse_thread_grants(true)
            .refuse_questions(true),
        )
        .await
        .unwrap();
    completed(&other).await;
    assert_eq!(app.sent().len(), 1);
    app.script("mail", [send("two"), Reply::text("Done")]);
    let unattended = |id: &str| {
        app.mail(id)
            .reuse_thread_grants(true)
            .refuse_questions(true)
    };
    completed(&rt.start_task(unattended("second")).await.unwrap()).await;
    assert_eq!(app.sent().len(), 2);
    rt.revoke_grant(grants[0].id, &app.user).await.unwrap();
    app.script("mail", [send("three"), Reply::text("Done")]);
    let denied = rt.start_task(unattended("third")).await.unwrap();
    completed(&denied).await;
    assert_eq!(app.sent().len(), 2);
    assert_eq!(
        denied.tool_outcomes(&app.user).await.unwrap()[0].status,
        ToolCallStatus::Denied
    );
    app.finish(rt).await;
}

async fn view_before_answer(app: App) {
    let checks = Arc::new(AtomicUsize::new(0));
    let checked = checks.clone();
    let rt = app
        .builder(&app.store)
        .may_view_question(|q, by| async move {
            q.default_may_answer(&by) || by == Author::user("auditor")
        })
        .may_answer(move |q, answer, by| {
            checked.fetch_add(1, Ordering::SeqCst);
            std::future::ready(
                q.default_may_answer(&by) || matches!(answer.kind, AnswerKind::Reject { .. }),
            )
        })
        .build()
        .await
        .unwrap();
    app.script("mail", [send("private"), Reply::text("Done")]);
    let task = rt.start_task(app.mail("audit")).await.unwrap();
    let q = app.question(&task).await;
    let auditor = Author::user("auditor");
    let outsider = Author::user("outsider");
    let audit = rt
        .questions_for(&auditor)
        .thread(&app.thread)
        .await
        .unwrap();
    assert_eq!(audit.items, std::slice::from_ref(&q));
    assert!(audit.task_context(&q).is_none());
    assert_eq!(
        rt.questions_for(&outsider)
            .thread(&app.thread)
            .await
            .unwrap()
            .items,
        []
    );
    assert_eq!(
        checks.load(Ordering::SeqCst),
        0,
        "display must not simulate an answer"
    );
    assert_eq!(
        rt.answer(&app.thread, [Answer::reject(&q.id)], &outsider)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::AnswerNotAllowed
    );
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &auditor)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::AnswerNotAllowed
    );
    assert_eq!(app.questions(&rt).await, std::slice::from_ref(&q));
    rt.answer(&app.thread, [Answer::reject(q.id)], &auditor)
        .await
        .unwrap();
    completed(&task).await;
    assert!(app.sent().is_empty());
    assert!(task.tool_outcomes(&auditor).await.is_err());
    app.finish(rt).await;
}

async fn account_owner_gets_only_the_question(app: App) {
    let owner = Author::user("owner");
    let remote = ScriptedToolset::new("docs")
        .tool("publish", "Publish")
        .account("owner@example.org")
        .account_owner(owner.clone());
    app.script(
        "notes",
        [
            Reply::call("docs__publish", json!({"text":"private"})),
            Reply::text("Published"),
        ],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("notes")
                .collaboration(Collaboration::new())
                .toolset(remote.clone())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "notes",
            &app.user,
            "private-task",
            "Post notes",
        ))
        .await
        .unwrap();
    let questions = task.wait_for_questions(&owner).await.unwrap().unwrap();
    let q = &questions[0];
    assert_eq!(q.account_owner.as_ref(), Some(&owner));
    assert_eq!(q.requested_by.as_ref(), Some(&app.user));
    let page = rt.questions_for(&owner).await.unwrap();
    assert_eq!(page.items, questions);
    assert!(page.task_context(q).is_none());
    assert_eq!(app.questions(&rt).await, []);
    assert_eq!(
        agui::snapshot(&rt, &app.thread)
            .await
            .unwrap()
            .pending_questions,
        []
    );
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::AnswerNotAllowed
    );
    assert_eq!(remote.calls().len(), 0);
    rt.answer(&app.thread, [Answer::approve(&q.id)], &owner)
        .await
        .unwrap();
    let done = completed(&task).await;
    assert_eq!(done.requested_by.as_deref(), Some(app.user.id()));
    assert_eq!(remote.calls().len(), 1);
    assert_eq!(
        rt.questions_for(&owner)
            .thread(&app.thread)
            .await
            .unwrap()
            .items,
        []
    );
    assert!(task.tool_outcomes(&owner).await.is_err());
    app.finish(rt).await;
}

async fn approval_does_not_override_a_changed_gate(app: App) {
    let blocked = Arc::new(AtomicBool::new(false));
    let current = blocked.clone();
    let rt = app
        .builder(&app.store)
        .gate(move |_, _| {
            std::future::ready(if current.load(Ordering::SeqCst) {
                PermissionDecision::deny("Policy changed")
            } else {
                PermissionDecision::Open
            })
        })
        .build()
        .await
        .unwrap();
    app.script("mail", [send("review"), Reply::text("Blocked")]);
    let task = rt.start_task(app.mail("policy")).await.unwrap();
    let q = app.question(&task).await;
    blocked.store(true, Ordering::SeqCst);
    app.answer(&rt, Answer::approve(q.id)).await;
    completed(&task).await;
    assert!(app.sent().is_empty());
    let outcomes = task.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, ToolCallStatus::Denied);
    assert_eq!(outcomes[0].reason, Some(ToolOutcomeReason::RecheckFailed));
    app.finish(rt).await;
}

async fn closed_thread_declines_an_answer_without_running(app: App) {
    let rt = app.builder(&app.store).build().await.unwrap();
    app.script("mail", [send("private")]);
    let task = rt.start_task(app.mail("private")).await.unwrap();
    let q = app.question(&task).await;
    rt.archive_thread(&app.thread).await.unwrap();
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadArchived
    );
    rt.delete_thread(&app.thread).await.unwrap();
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted
    );
    rt.test_control().tick_sweep().await;
    assert!(app.sent().is_empty());
    rt.shutdown().await;
    app.model.assert_done();
}

// One unblocked sibling keeps the parent's clock running under wait(any).
// A pending child card must not create a grant after that parent expired.
async fn expired_parent_cannot_create_a_grant(app: App) {
    let rt = app
        .builder(&app.store)
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(60)),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(
            agent("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("mail").description("Send mail"))
                .subagent(Subagent::new("research").description("Research"))
                .build()
                .unwrap(),
        )
        .agent(agent("research").build().unwrap())
        .build()
        .await
        .unwrap();
    for id in ["by-thread", "by-run", "by-list", "by-wait"] {
        let spawn = |agent| Reply::call("spawn_agent", json!({"agent":agent, "task":"Work"}));
        let wait = || {
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"any","timeout_ms":300_000}),
            )
        };
        app.script("lead", [spawn("mail"), spawn("research"), wait()]);
        app.script("research", [wait()]);
        app.script("mail", [send("private")]);
        let root = rt
            .start_task(
                stonetread::TaskRequest::new(&app.thread, "lead", &app.user, id, "Work")
                    .reuse_thread_grants(true),
            )
            .await
            .unwrap();
        let q = app.question(&root).await;
        assert!(q.remember.is_some());
        support::wait_until("both children parked", || async {
            let tasks = rt.tasks(&app.thread).await.unwrap();
            tasks
                .iter()
                .filter(|t| t.root_id == root.id() && t.status == TaskStatus::Waiting)
                .count()
                == 2
        })
        .await;
        let child = q.origin.task.as_deref().unwrap();
        let scope = rt
            .task_handle(&app.thread, child)
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap()
            .instance_id;
        app.clock.advance(Duration::from_secs(120));
        // Each operation is the first one to observe this tree after its
        // deadline. A prior read must not mask a stale write.
        if id == "by-list" {
            assert_eq!(app.questions(&rt).await, []);
        } else if id == "by-wait" {
            assert!(root.wait_for_questions(&app.user).await.unwrap().is_none());
        } else {
            let approve = Answer::approve(&q.id).remember(Remember::Thread);
            let result = if id == "by-run" {
                rt.run_handle(&RunRef::standalone_child(scope, &q.run_id))
                    .answer([approve], &app.user)
                    .await
            } else {
                rt.answer(&app.thread, [approve], &app.user).await
            };
            let grants = rt
                .grants(GrantQuery::new().thread(&app.thread))
                .await
                .unwrap();
            assert_eq!(
                grants.len(),
                0,
                "an expired parent granted consent via {id}: {result:?}"
            );
            assert_eq!(result.unwrap_err().code(), ErrorCode::QuestionNotPending);
        }
        rt.test_control().tick_sweep().await;
        assert_eq!(root.wait().await.unwrap().status, TaskStatus::Expired);
        let usage = rt
            .task_handle(&app.thread, child)
            .await
            .unwrap()
            .usage(&app.user)
            .await
            .unwrap();
        assert_eq!(usage.run_ids, [q.run_id]);
        assert!(app.sent().is_empty());
    }
    app.finish(rt).await;
}

both!(
    expired_parent_cannot_create_a_grant,
    approval_does_not_override_a_changed_gate,
    closed_thread_declines_an_answer_without_running,
    grant_options,
    remember_on_the_originating_thread,
    view_before_answer,
    account_owner_gets_only_the_question,
);
