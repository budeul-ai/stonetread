//! Approval lists combine visible conversations and private work without
//! turning an ordinary `ask_user` prompt into permission to act.

use super::*;
use stonetread::ErrorCode;

async fn separate_private_and_public_questions(app: App) {
    app.script("mail", [send("private")]);
    app.script(
        "desk",
        [
            Reply::call("ask_user", json!({"question":"Which date?"}))
                .and_call("publish", json!({})),
        ],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("desk")
                .tool(stonetread::tools::ask_user())
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("private")).await.unwrap();
    let private = app.question(&task).await;
    let desk = rt
        .run(
            RunRequest::new(&app.thread, "desk")
                .message(Message::user("Publish").author(&app.user)),
        )
        .await
        .unwrap();
    let done = desk.wait().await.unwrap();
    assert_eq!(done.pending_questions.len(), 2);
    let public = done
        .pending_questions
        .iter()
        .find(|q| q.gates_call)
        .unwrap();
    let visible = app.questions(&rt).await;
    assert_eq!(visible, [private.clone(), public.clone()]);
    assert_eq!(public.origin.thread.as_ref(), Some(&app.thread));
    assert!(!public.origin.is_delegated());
    assert_eq!(app.question(&task).await, private);
    let answer = Answer::approve(&private.id);
    for (other, expected) in [
        (Answer::reject(&public.id), ErrorCode::InvalidArgument),
        (Answer::reject(&private.id), ErrorCode::InvalidArgument),
        (
            Answer::reject("unknown-question"),
            ErrorCode::QuestionNotPending,
        ),
    ] {
        let error = rt
            .answer(&app.thread, [answer.clone(), other], &app.user)
            .await
            .unwrap_err();
        assert_eq!(error.code(), expected);
        assert_eq!(app.questions(&rt).await, visible);
    }
    assert!(app.sent().is_empty());
    task.cancel().await.unwrap();
    desk.cancel().await.unwrap();
    app.finish(rt).await;
}

async fn visibility_timeout_and_exact_run(app: App) {
    app.script("mail", [send("first"), Reply::text("Done")]);
    let rt = app
        .builder(&app.store)
        .limits(stonetread::ExecutionLimits {
            hook_timeout: Some(Duration::from_millis(50)),
            ..stonetread::ExecutionLimits::default()
        })
        .may_view_question(|q, by| async move {
            if by == Author::user("slow") {
                std::future::pending::<bool>().await
            } else {
                q.default_may_answer(&by)
            }
        })
        .may_answer(|_, _, _| std::future::ready(true))
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("policies")).await.unwrap();
    let q = app.question(&task).await;
    let slow = Author::user("slow");
    assert_eq!(
        rt.questions_for(&slow)
            .thread(&app.thread)
            .await
            .unwrap()
            .items,
        []
    );
    let run = q.run_ref();
    assert_eq!(
        run,
        RunRef::standalone_child(task.snapshot().await.unwrap().instance_id, &q.run_id)
    );
    assert!(rt.questions_for(&app.user).await.is_err());
    let error = rt
        .run_handle(&run)
        .answer([Answer::approve(&q.id)], &slow)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::AnswerNotAllowed);
    assert!(app.sent().is_empty());
    assert_eq!(app.question(&task).await, q);
    // An existing question remains resolvable by another worker after new
    // delegated prompts have been turned off.
    let peer = app
        .builder(&app.peer)
        .delegated_approvals(false)
        .build()
        .await
        .unwrap();
    assert_eq!(app.questions(&peer).await, std::slice::from_ref(&q));
    let continuation = peer
        .run_handle(&run)
        .answer([Answer::approve(&q.id)], &app.user)
        .await
        .unwrap();
    assert_eq!(continuation.scope, run.scope);
    assert_ne!(continuation.run_id, run.run_id);
    completed(&task).await;
    assert_eq!(app.sent().len(), 1);
    assert_eq!(
        app.peer
            .delegated_questions(&app.thread, &[])
            .await
            .unwrap(),
        []
    );
    let recorded = app
        .peer
        .delegated_questions(&app.thread, std::slice::from_ref(&q.id))
        .await
        .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].question_id, q.id);
    assert_eq!(recorded[0].answered_by.as_ref(), Some(&app.user));
    peer.shutdown().await;
    app.finish(rt).await;
}

both!(
    separate_private_and_public_questions,
    visibility_timeout_and_exact_run
);

async fn inbox_scopes_and_keyset_pages(app: App) {
    use stonetread::{AgentInstanceId, QuestionKind};
    let owner = &app.user;
    let other = Author::user("not-sam");
    let alice = AgentInstanceId::from("alice");
    let bob = AgentInstanceId::from("bob");
    app.script(
        "desk",
        [
            Reply::call("publish", json!({})),
            Reply::call("publish", json!({})),
            Reply::text("Done"),
        ],
    );
    app.script("mail", [send("private")]);
    let rt = app
        .builder(&app.store)
        .agent(
            agent("desk")
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let ask = |request: RunRequest| {
        request
            .requested_by(owner)
            .run_id("same-id")
            .message(Message::user("publish?").author(owner))
    };
    let direct = rt
        .run(ask(RunRequest::new(&app.thread, "desk")).agent_instance(&alice))
        .await
        .unwrap();
    let a = direct.wait().await.unwrap().pending_questions.remove(0);
    let single = rt
        .run(ask(RunRequest::threadless("desk")).agent_instance(&bob))
        .await
        .unwrap();
    let b = single.wait().await.unwrap().pending_questions.remove(0);
    let task = rt
        .start_task(app.mail("t").agent_instance(&alice))
        .await
        .unwrap();
    let c = app.question(&task).await;
    assert_eq!(a.run_ref(), direct.run_ref());
    assert_eq!(b.run_ref(), single.run_ref());
    assert_ne!(a.run_ref(), b.run_ref());
    let page = || rt.questions_for(owner);
    assert_eq!(rt.questions_for(&other).await.unwrap().items, []);
    let mut all = page().await.unwrap();
    assert_eq!(all.items, [a.clone(), b.clone(), c.clone()]);
    check_scope(&mut all, &a, &b, &c, task.id());
    let first = page().limit(1).await.unwrap();
    assert_eq!(first.items, std::slice::from_ref(&a));
    let bookmark = first.next.unwrap();
    assert_eq!(Some(bookmark.as_str()), all.cursor_after(0));
    assert!(rt.questions_for(&other).after(&bookmark).await.is_err());
    assert!(page().thread(&app.thread).after(&bookmark).await.is_err());
    assert!(page().after("invalid").await.is_err());
    assert!(page().limit(0).await.is_err());
    assert!(page().limit(101).await.is_err());
    let developer = page().agent_instance(&alice).await.unwrap();
    assert_eq!(developer.items, [a.clone(), c.clone()]);
    let approvals = page()
        .agent_instance(&bob)
        .kind(QuestionKind::Approval)
        .await
        .unwrap();
    assert_eq!(approvals.items, std::slice::from_ref(&b));
    let inputs = page().kind(QuestionKind::Input).await.unwrap();
    assert_eq!(inputs.items, []);
    let by_task = page().task(task.id()).await.unwrap();
    let by_run = page().run(&c.run_ref()).await.unwrap();
    assert_eq!(by_task.items, std::slice::from_ref(&c));
    assert_eq!(by_run.items, by_task.items);
    let unrelated = page().thread(&app.thread).run(&b.run_ref()).await.unwrap();
    assert_eq!(unrelated.items, []);
    let handle = rt.run_handle(&a.run_ref());
    for _ in 0..2 {
        handle
            .answer_once("approval", [Answer::approve(&a.id)], owner)
            .await
            .unwrap();
    }
    let resumed = handle.progress(owner).await.unwrap().current;
    assert_eq!(resumed.wait().await.unwrap().text(), "Done");
    let rest = rt.questions_for(owner).after(&bookmark).await.unwrap();
    assert_eq!(rest.items, [b, c]);
    assert!(rest.next.is_none());
    single.cancel().await.unwrap();
    task.cancel().await.unwrap();
    assert_eq!(rt.questions_for(owner).await.unwrap().items, []);
    app.finish(rt).await;
}

both!(inbox_scopes_and_keyset_pages);

async fn active_task_revision_and_closure(app: App) {
    app.script("mail", [send("private")]);
    let rt = app.builder(&app.store).build().await.unwrap();
    let task = rt
        .start_task(TaskRequest::for_message(
            &app.thread,
            "mail",
            &app.user,
            Message::user("Send").id("notice-10"),
        ))
        .await
        .unwrap();
    let q = app.question(&task).await;
    let page = rt.questions_for(&app.user).await.unwrap();
    let ctx = page.task_context(&q).unwrap();
    assert_eq!(ctx.root_request_id.as_deref(), Some("notice-10"));
    assert_eq!(
        ctx.context_agents,
        task.context_agents(&app.user).await.unwrap()
    );
    let mut query = stonetread::store::QuestionSearch {
        responder: Some(app.user.clone()),
        thread: None,
        run: Some(q.run_ref()),
        task: None,
        agent_instance: None,
        kind: None,
        now: app.store.now().await.unwrap(),
        after: None,
        recheck: vec![],
        limit: 2,
    };
    let first = app.store.question_candidates(&query).await.unwrap();
    let row = &first.teams[0];
    query.recheck.push(first.items[0].0);
    let mut known = std::collections::BTreeMap::new();
    known.insert(row.root.clone(), (row.thread.clone(), row.version));
    let (same, confirmed) = app.peer.recheck_questions(&query, &known).await.unwrap();
    assert_eq!(confirmed, [task.id()]);
    assert_eq!(same.teams.len(), 0);
    for prior in [
        (row.thread.clone(), row.version - 1),
        (ThreadId::generate(), row.version),
    ] {
        known.insert(row.root.clone(), prior);
        let (fresh, confirmed) = app.peer.recheck_questions(&query, &known).await.unwrap();
        assert_eq!(fresh.teams.len(), 1);
        assert_eq!(fresh.teams[0].state, row.state);
        assert_eq!(confirmed, Vec::<String>::new());
    }
    known.insert(row.root.clone(), (row.thread.clone(), row.version));
    task.cancel().await.unwrap();
    let (closed, confirmed) = app.peer.recheck_questions(&query, &known).await.unwrap();
    assert_eq!(confirmed, Vec::<String>::new());
    assert_eq!(closed.teams.len(), 0);
    rt.delete_thread(&app.thread).await.unwrap();
    let gone = rt.questions_for(&app.user).await.unwrap();
    assert_eq!(gone.items, []);
    assert!(gone.task_context(&q).is_none());
    rt.shutdown().await;
    app.model.assert_done();
}

both!(active_task_revision_and_closure);

async fn followup_question_keeps_received_reports(app: App) {
    use stonetread::testing::Pause;
    let pause = Pause::new();
    let spawn = |name| Reply::call("spawn_agent", json!({"agent":name,"task":"Research"}));
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":30_000}),
        )
    };
    app.script("lead", [spawn("writer"), wait()]);
    app.script("catalog", [Reply::text("Archive reference.")]);
    app.script(
        "writer",
        [
            spawn("catalog"),
            wait(),
            Reply::text("Draft.").pause_after(0, pause.clone()),
            Reply::call("publish", json!({})),
            Reply::text("Published."),
        ],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .collaboration(Collaboration::new().max_depth(3))
                .subagent(Subagent::new("writer").description("Write notices"))
                .build()
                .unwrap(),
        )
        .agent(
            agent("writer")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("catalog").description("Find references"))
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .agent(agent("catalog").build().unwrap())
        .build()
        .await
        .unwrap();
    let root = rt
        .start_task(TaskRequest::new(
            &app.thread,
            "lead",
            &app.user,
            "notice",
            "Write",
        ))
        .await
        .unwrap();
    pause.entered().await;
    support::wait_until("lead waiting for a draft", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let previous = rt
        .tasks(&app.thread)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.agent == "writer")
        .unwrap();
    app.script(
        "lead",
        [
            Reply::call(
                "followup_task",
                json!({"instance_id":previous.instance_id,"task":"Publish"}),
            ),
            wait(),
            Reply::text("Done"),
        ],
    );
    pause.release();
    let q = app.question(&root).await;
    let id = q.origin.task.as_deref().unwrap();
    assert_ne!(previous.id, id);
    let page = rt.questions_for(&app.user).task(id).await.unwrap();
    let ctx = page.task_context(&q).unwrap();
    assert_eq!(ctx.root_id, root.id());
    assert_eq!(ctx.root_request_id.as_deref(), Some("notice"));
    assert_eq!(ctx.context_agents, ["catalog", "lead", "writer"]);
    let followup = rt.task_handle(&app.thread, id).await.unwrap();
    assert_eq!(
        ctx.context_agents,
        followup.context_agents(&app.user).await.unwrap()
    );
    app.answer(&rt, Answer::approve(&q.id)).await;
    completed(&root).await;
    app.finish(rt).await;
}

both!(followup_question_keeps_received_reports);

fn check_scope(
    all: &mut stonetread::QuestionPage,
    a: &stonetread::PendingQuestion,
    b: &stonetread::PendingQuestion,
    c: &stonetread::PendingQuestion,
    id: &str,
) {
    assert!(all.task_context(a).is_none());
    assert!(all.task_context(b).is_none());
    all.items.reverse();
    assert_eq!(all.task_context(c).unwrap().root_id, id);
    let mut forged = c.clone();
    forged.arguments = None;
    assert!(all.task_context(&forged).is_none());
    assert!(all.next.is_none());
    assert!(all.cursor_after(3).is_none());
}
