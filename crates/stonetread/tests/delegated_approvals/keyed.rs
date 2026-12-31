//! Key reuse must be checked under the owning conversation's lock.
use super::*;
use stonetread::ErrorCode;
use stonetread::task::TaskInputKey;

async fn one_key_under_two_roots(app: App) {
    app.script(
        "mail",
        [send("first"), send("second"), Reply::text("Sent once.")],
    );
    let left = app.builder(&app.store).build().await.unwrap();
    let right = app.builder(&app.peer).build().await.unwrap();
    let first = app.task(&left, "one", TaskOptions::new()).await;
    let a = app.question(&first).await;
    let second = app.task(&left, "two", TaskOptions::new()).await;
    let b = app.question(&second).await;
    let approve_a = Answer::approve(&a.id);
    let approve_b = Answer::approve(&b.id);
    let (one, two) = tokio::join!(
        left.answer_once(&app.thread, "k", [approve_a.clone()], &app.user),
        right.answer_once(&app.thread, "k", [approve_b.clone()], &app.user)
    );
    let (accepted, other, remaining, decision, collision) = if one.is_ok() {
        (&first, &second, b, approve_a, two)
    } else {
        two.unwrap();
        (&second, &first, a, approve_b, one)
    };
    assert_eq!(collision.unwrap_err().code(), ErrorCode::InvalidArgument);
    completed(accepted).await;
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.question(other).await, remaining);
    left.shutdown().await;
    right.shutdown().await;
    let resumed = app.builder(&app.peer).build().await.unwrap();
    resumed
        .answer_once(&app.thread, "k", [decision.clone()], &app.user)
        .await
        .unwrap();
    for changed in [
        Answer::reject(&decision.question_id),
        decision.clone().remember(Remember::Thread),
        Answer::approve(&remaining.id),
    ] {
        assert_eq!(
            resumed
                .answer_once(&app.thread, "k", [changed], &app.user)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(
        resumed
            .answer_once(&app.thread, "other", [decision], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    let pending = resumed.task_handle(&app.thread, other.id()).await.unwrap();
    assert!(
        pending
            .steer_once(&app.user, "k", "Use the other address.")
            .await
            .is_err()
    );
    assert_eq!(app.question(&pending).await, remaining);
    pending.cancel().await.unwrap();
    assert_eq!(app.sent().len(), 1);
    app.finish(resumed).await;
}

async fn steering_and_answers_share_the_key(app: App) {
    app.script("mail", [send("first"), send("second")]);
    let first = app.builder(&app.store).build().await.unwrap();
    let other = app.builder(&app.peer).build().await.unwrap();
    let one = app.task(&first, "one", TaskOptions::new()).await;
    let a = app.question(&one).await;
    let two = app.task(&other, "two", TaskOptions::new()).await;
    let b = app.question(&two).await;
    let author = &app.user;
    let (x, y) = tokio::join!(
        one.steer_once(author, "edit", "revise"),
        two.steer_once(author, "edit", "revise")
    );
    let (winner, loser, rejected) = if x.is_ok() {
        (&one, &two, y)
    } else {
        y.unwrap();
        (&two, &one, x)
    };
    assert_eq!(rejected.unwrap_err().code(), ErrorCode::InvalidArgument);
    let receipt = winner
        .input_receipt(author, TaskInputKey::steer("edit"))
        .await
        .unwrap()
        .unwrap();
    assert!(
        loser
            .input_receipt(author, TaskInputKey::steer("edit"))
            .await
            .unwrap()
            .is_none()
    );
    first.shutdown().await;
    let handle = other.task_handle(&app.thread, winner.id()).await.unwrap();
    handle.steer_once(author, "edit", "revise").await.unwrap();
    assert_eq!(
        handle
            .input_receipt(author, TaskInputKey::steer("edit"))
            .await
            .unwrap(),
        Some(receipt)
    );
    assert!(handle.steer_once(author, "edit", "changed").await.is_err());
    for question in [&a, &b] {
        assert_eq!(
            other
                .answer_once(&app.thread, "edit", [Answer::approve(&question.id)], author)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(app.questions(&other).await.len(), 2);
    for id in [one.id(), two.id()] {
        other
            .task_handle(&app.thread, id)
            .await
            .unwrap()
            .cancel()
            .await
            .unwrap();
    }
    assert!(app.sent().is_empty());
    app.finish(other).await;
}

async fn unauthorized_and_invalid_offers_leave_the_key_free(app: App) {
    app.script("mail", [send("input"), Reply::text("done")]);
    let first = app
        .builder(&app.store)
        .may_answer(|_, _, _| std::future::ready(false))
        .build()
        .await
        .unwrap();
    let task = app.task(&first, "one", TaskOptions::new()).await;
    let question = app.question(&task).await;
    let invalid = Answer::reply(&question.id, json!("old"));
    assert_eq!(
        first
            .answer_once(&app.thread, "answer", [invalid], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::AnswerNotAllowed
    );
    first.shutdown().await;
    let rt = app.builder(&app.peer).build().await.unwrap();
    assert!(
        rt.answer_once(
            &app.thread,
            "answer",
            [Answer::reply(&question.id, json!(17))],
            &app.user
        )
        .await
        .is_err()
    );
    let valid = Answer::reply(&question.id, json!("new"));
    let (x, y) = tokio::join!(
        rt.answer_once(&app.thread, "answer", [valid.clone()], &app.user),
        rt.answer_once(&app.thread, "answer", [valid], &app.user)
    );
    x.unwrap();
    y.unwrap();
    completed(&rt.task_handle(&app.thread, task.id()).await.unwrap()).await;
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.sent()[0].input, Some(json!("new")));
    assert!(
        rt.answer_once(
            &app.thread,
            "answer",
            [Answer::reply(&question.id, json!("later"))],
            &app.user
        )
        .await
        .is_err()
    );
    app.finish(rt).await;
}

async fn keyed_decisions_are_private_to_the_answerer(app: App) {
    let rt = app.builder(&app.store).build().await.unwrap();
    for (by, other, address) in [
        (app.user.clone(), Author::user("lee"), "one"),
        (Author::user("lee"), app.user.clone(), "two"),
    ] {
        app.script("mail", [send(address), Reply::text("Sent")]);
        let task = rt
            .start_task(stonetread::TaskRequest::new(
                &app.thread,
                "mail",
                &by,
                address,
                "Send a notice",
            ))
            .await
            .unwrap();
        let pending = task.wait_for_questions(&by).await.unwrap().unwrap();
        let answer = Answer::approve(&pending[0].id);
        let submit = |who| rt.answer_once(&app.thread, "same", [answer.clone()], who);
        assert_eq!(
            submit(&other).await.unwrap_err().code(),
            ErrorCode::AnswerNotAllowed
        );
        assert_eq!(
            task.wait_for_questions(&by).await.unwrap().unwrap(),
            pending
        );
        submit(&by).await.unwrap();
        submit(&by).await.unwrap();
        completed(&task).await;
    }
    let sent = app.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].approved_by, Some(app.user.clone()));
    assert_eq!(sent[1].approved_by, Some(Author::user("lee")));
    app.finish(rt).await;
}

both!("st_keyed"; one_key_under_two_roots, steering_and_answers_share_the_key, unauthorized_and_invalid_offers_leave_the_key_free, keyed_decisions_are_private_to_the_answerer);

async fn keyed_conversation_and_standalone_runs_have_distinct_namespaces(app: App) {
    let publish = || Reply::call("publish", json!({}));
    app.script(
        "press",
        [
            publish(),
            Reply::text("public"),
            publish(),
            Reply::text("private"),
        ],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("press")
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let public = rt
        .run(RunRequest::new(&app.thread, "press").requested_by(&app.user))
        .await
        .unwrap();
    let q = public.wait().await.unwrap().pending_questions.remove(0);
    let decision = Answer::approve(&q.id);
    rt.answer_once(&app.thread, "same", [decision.clone()], &app.user)
        .await
        .unwrap();
    public
        .answer_once("same", [decision], &app.user)
        .await
        .unwrap();
    let result = public
        .progress(&app.user)
        .await
        .unwrap()
        .current
        .wait()
        .await
        .unwrap();
    assert_eq!(result.text(), "public");
    let private = rt
        .run(
            RunRequest::threadless("press")
                .run_id(app.thread.as_str())
                .requested_by(&app.user),
        )
        .await
        .unwrap();
    let ask = private.wait().await.unwrap().pending_questions.remove(0);
    let run = private.run_ref();
    drop(private);
    let private = rt.run_handle(&run).await.unwrap();
    assert!(
        private
            .answer_once("same", [Answer::approve(&q.id)], &app.user)
            .await
            .is_err()
    );
    private
        .answer_once("same", [Answer::approve(&ask.id)], &app.user)
        .await
        .unwrap();
    let done = private
        .progress(&app.user)
        .await
        .unwrap()
        .current
        .wait()
        .await
        .unwrap();
    assert_eq!(done.text(), "private");
    drop(private);
    rt.shutdown().await;
    let rt = app.builder(&app.peer).build().await.unwrap();
    let private = rt.run_handle(&run).await.unwrap();
    private
        .answer_once("same", [Answer::approve(&ask.id)], &app.user)
        .await
        .unwrap();
    assert_eq!(
        private
            .answer_once("same", [Answer::reject(&ask.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(app.model.requests_for("press").len(), 4);
    app.finish(rt).await;
}

async fn keyed_child_answers_are_checked_across_both_entry_points(app: App) {
    use stonetread::RunRef;
    app.script(
        "lead",
        [
            Reply::call(
                "spawn_agent",
                json!({"agent":"mail","task":"Prepare the notice."}),
            ),
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":25_000}),
            ),
            Reply::text("reported"),
        ],
    );
    app.script(
        "mail",
        [send("child"), send("followup"), Reply::text("sent once")],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("mail").description("prepare the notice"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let tree = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "lead",
            &app.user,
            "lead",
            "Prepare once.",
        ))
        .await
        .unwrap();
    let first = app.question(&tree).await;
    let child_id = first.origin.task.as_ref().unwrap();
    assert_ne!(child_id, tree.id());
    let child = rt
        .task_handle(&app.thread, child_id)
        .await
        .unwrap()
        .snapshot()
        .await
        .unwrap();
    let source = RunRef::standalone_child(&child.instance_id, &first.run_id);
    rt.run_handle(&source)
        .await
        .unwrap()
        .answer_once("review", [Answer::approve(&first.id)], &app.user)
        .await
        .unwrap();
    let next = app.question(&tree).await;
    assert_ne!(next.id, first.id);
    assert_eq!(
        rt.answer_once(
            &app.thread,
            "review",
            [Answer::approve(&next.id)],
            &app.user
        )
        .await
        .unwrap_err()
        .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(app.question(&tree).await, next);
    rt.answer_once(
        &app.thread,
        "review",
        [Answer::approve(&first.id)],
        &app.user,
    )
    .await
    .unwrap();
    assert_eq!(app.question(&tree).await, next);
    rt.answer_once(&app.thread, "second", [Answer::reject(&next.id)], &app.user)
        .await
        .unwrap();
    completed(&tree).await;
    assert_eq!(app.sent().len(), 1);
    app.finish(rt).await;
}

both!("st_keyed"; keyed_conversation_and_standalone_runs_have_distinct_namespaces, keyed_child_answers_are_checked_across_both_entry_points);
