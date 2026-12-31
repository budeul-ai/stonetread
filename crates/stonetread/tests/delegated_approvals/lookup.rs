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
    let task = app.task(&rt, "private", TaskOptions::new()).await;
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
    let task = app.task(&rt, "policies", TaskOptions::new()).await;
    let q = app.question(&task).await;
    let slow = Author::user("slow");
    assert_eq!(rt.questions_for(&app.thread, &slow).await.unwrap(), []);
    let run = RunRef::standalone_child(task.snapshot().await.unwrap().instance_id, &q.run_id);
    let error = rt
        .run_handle(&run)
        .await
        .unwrap()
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
        .await
        .unwrap()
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
