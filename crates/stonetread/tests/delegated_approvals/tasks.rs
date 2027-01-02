//! Human decisions can race each other, a cancellation or a change of worker.
use super::*;
use stonetread::Usage;
use stonetread::agui;
use stonetread::{
    ErrorCode, QuestionKind, ToolOutcomeReason,
    task::{TaskEvent, TaskInputKey, TaskInputStatus},
};

async fn mixed_decisions(app: App) {
    app.script(
        "mail",
        [
            send("first")
                .and_call("send", json!({"to":"second"}))
                .usage(Usage::new(11, 2)),
            Reply::text("One sent").usage(Usage::new(23, 4)),
        ],
    );
    let rt = app.builder(&app.store).build().await.unwrap();
    let task = rt.start_task(app.mail("both")).await.unwrap();
    let asks = task.wait_for_questions(&app.user).await.unwrap().unwrap();
    assert_eq!(asks.len(), 2);
    let approved = asks
        .iter()
        .find(|q| q.arguments.as_ref().unwrap().contains("first"))
        .unwrap();
    let refused = asks.iter().find(|q| q.id != approved.id).unwrap();
    assert_eq!(approved.run_id, refused.run_id);
    assert_eq!(approved.origin.task.as_deref(), Some(task.id()));
    assert_eq!(approved.origin.path, [AgentKey::from("mail")]);
    assert_eq!(approved.origin.thread.as_ref(), Some(&app.thread));
    assert!(approved.remember.is_none());
    assert!(app.sent().is_empty());
    assert_eq!(app.questions(&rt).await, asks);
    assert!(
        !serde_json::to_string(&agui::snapshot(&rt, &app.thread).await.unwrap())
            .unwrap()
            .contains("first")
    );
    assert_eq!(
        rt.answer(
            &app.thread,
            [
                Answer::reject(&refused.id),
                Answer::approve(&approved.id).remember(Remember::Always)
            ],
            &app.user
        )
        .await
        .unwrap_err()
        .code(),
        ErrorCode::RememberNotOffered
    );
    assert_eq!(
        app.questions(&rt).await,
        asks,
        "invalid batch must not partly commit"
    );

    let a = app.answer(&rt, Answer::approve(&approved.id)).await;
    assert!(a.conversation_id().is_none());
    assert_eq!(app.question(&task).await.id, refused.id);
    assert!(
        app.sent().is_empty(),
        "one question still blocks the continuation"
    );
    let b = app.answer(&rt, Answer::reject(&refused.id)).await;
    assert_eq!(a.run_ref(), b.run_ref());
    let done = completed(&task).await;
    assert_eq!((done.input_tokens, done.output_tokens), (34, 6));
    let usage = task.usage(&app.user).await.unwrap();
    assert_eq!(usage.run_ids, [approved.run_id.clone(), a.run_id]);
    assert_eq!(
        (usage.usage.input_tokens, usage.usage.output_tokens),
        (34, 6)
    );
    assert!(task.wait_for_questions(&app.user).await.unwrap().is_none());

    let sent = app.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, "first");
    assert_eq!(sent[0].origin, approved.origin);
    assert_eq!(Some(&sent[0].call), approved.tool_call_id.as_ref());
    assert_eq!(sent[0].requester.as_ref(), Some(&app.user));
    assert_eq!(sent[0].approved_by.as_ref(), Some(&app.user));
    let outcomes = task.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(outcomes.len(), 2);
    let yes = outcomes
        .iter()
        .find(|o| o.tool_call_id == sent[0].call)
        .unwrap();
    assert_eq!(yes.status, ToolCallStatus::Succeeded);
    assert_eq!(yes.origin, approved.origin);
    let no = outcomes
        .iter()
        .find(|o| Some(&o.tool_call_id) == refused.tool_call_id.as_ref())
        .unwrap();
    assert_eq!(no.status, ToolCallStatus::Rejected);
    assert_eq!(no.reason, Some(ToolOutcomeReason::UserRejected));
    app.finish(rt).await;
}

async fn answers_are_bound_to_one_task(app: App) {
    let rt = app.builder(&app.store).build().await.unwrap();
    app.script("mail", [send("one"), send("two")]);
    let first = rt.start_task(app.mail("one")).await.unwrap();
    let a = app.question(&first).await;
    let second = rt.start_task(app.mail("two")).await.unwrap();
    let b = app.question(&second).await;
    let other = ThreadId::generate();
    rt.append(&other, [Message::user("Hi").author(&app.user)])
        .await
        .unwrap();
    assert_eq!(
        rt.questions_for(&app.user)
            .thread(&other)
            .await
            .unwrap()
            .items,
        []
    );
    assert_eq!(
        rt.answer(&other, [Answer::approve(&a.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert_eq!(
        rt.answer(
            &app.thread,
            [Answer::approve(&a.id), Answer::approve(&b.id)],
            &app.user
        )
        .await
        .unwrap_err()
        .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(app.questions(&rt).await.len(), 2);
    assert!(app.sent().is_empty());
    first.cancel().await.unwrap();
    assert_eq!(first.wait().await.unwrap().status, TaskStatus::Cancelled);
    assert_eq!(app.questions(&rt).await, [b]);
    second.cancel().await.unwrap();
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn concurrent_answers_on_two_workers(app: App) {
    app.script("mail", [send("once"), Reply::text("Done")]);
    let a = app.builder(&app.store).build().await.unwrap();
    let b = app.builder(&app.peer).build().await.unwrap();
    let task = a.start_task(app.mail("once")).await.unwrap();
    let q = app.question(&task).await;
    let by = &app.user;
    let thread = &app.thread;
    let (left, right) = tokio::join!(
        a.answer(thread, [Answer::approve(&q.id)], by),
        b.answer(thread, [Answer::approve(&q.id)], by)
    );
    let (winner, loser) = if left.is_ok() {
        (left, right)
    } else {
        (right, left)
    };
    let continuation = winner.unwrap();
    assert_eq!(loser.unwrap_err().code(), ErrorCode::QuestionNotPending);
    completed(&task).await;
    assert_eq!(app.sent().len(), 1);
    let usage = b
        .task_handle(thread, task.id())
        .await
        .unwrap()
        .usage(by)
        .await
        .unwrap();
    assert_eq!(usage.run_ids, [q.run_id, continuation.run_id]);
    b.shutdown().await;
    app.finish(a).await;
}

async fn cancellation_closes_a_partly_answered_step(app: App) {
    app.script(
        "mail",
        [send("first").and_call("send", json!({"to":"second"}))],
    );
    let first = app.builder(&app.store).build().await.unwrap();
    let second = app.builder(&app.peer).build().await.unwrap();
    let task = first.start_task(app.mail("cancel")).await.unwrap();
    let asks = task.wait_for_questions(&app.user).await.unwrap().unwrap();
    let other = second.task_handle(&app.thread, task.id()).await.unwrap();
    // The first answer may win, but the remaining question must keep any reserved run from starting.
    let (answer, cancel) = tokio::join!(
        first.answer(&app.thread, [Answer::approve(&asks[0].id)], &app.user),
        other.cancel()
    );
    cancel.unwrap();
    if let Err(e) = answer {
        assert_eq!(e.code(), ErrorCode::QuestionNotPending);
    }
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Cancelled);
    assert_eq!(
        second
            .answer(&app.thread, [Answer::approve(&asks[1].id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    first.test_control().tick_sweep().await;
    assert!(app.sent().is_empty());
    let usage = second.thread_usage(&app.thread, &app.user).await.unwrap();
    assert!(
        usage.runs.iter().all(|r| r.status.is_finished()),
        "{usage:?}"
    );
    assert_eq!(app.questions(&second).await, []);
    second.shutdown().await;
    app.finish(first).await;
}

async fn another_worker_resumes_stored_input(app: App) {
    app.script("mail", [send("input"), Reply::text("Sent")]);
    let old = app
        .builder(&app.store)
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(120)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    let first = old.start_task(app.mail("recover")).await.unwrap();
    let q = app.question(&first).await;
    assert_eq!(q.kind, QuestionKind::Input);
    support::wait_until("durable human wait", || async {
        first.snapshot().await.unwrap().status == TaskStatus::WaitingInput
    })
    .await;
    old.test_control().kill().await;
    drop(old);
    app.clock.advance(Duration::from_secs(7200));
    let rt = app
        .builder(&app.peer)
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(120)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    rt.test_control().tick_sweep().await;
    let recovered = rt.task_handle(&app.thread, first.id()).await.unwrap();
    assert_eq!(app.question(&recovered).await, q);
    assert!(
        rt.answer(&app.thread, [Answer::reply(&q.id, json!(23))], &app.user)
            .await
            .is_err()
    );
    assert!(app.sent().is_empty());
    app.answer(&rt, Answer::reply(&q.id, json!("Subject")))
        .await;
    completed(&recovered).await;
    let deliveries = app.sent();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].input, Some(json!("Subject")));
    app.finish(rt).await;
}

async fn event_cannot_resolve_or_revive_an_approval(app: App) {
    app.script("mail", [send("do-not-send")]);
    let rt = app.builder(&app.store).build().await.unwrap();
    let task = rt.start_task(app.mail("question")).await.unwrap();
    let q = app.question(&task).await;
    let event = TaskEvent::new("server", "note", "approved").unwrap();
    let receipt = task.deliver_event(&app.user, event.clone()).await.unwrap();
    assert_eq!(receipt.status, TaskInputStatus::Queued);
    assert_eq!(q, app.question(&task).await);
    assert_eq!(
        task.snapshot().await.unwrap().status,
        TaskStatus::WaitingInput
    );
    task.cancel().await.unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Cancelled);
    assert_eq!(
        task.deliver_event(&app.user, event).await.unwrap().status,
        TaskInputStatus::ClosedUnused
    );
    assert!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &app.user)
            .await
            .is_err()
    );
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn steer_does_not_edit_the_approved_call(app: App) {
    app.script(
        "mail",
        [send("original"), Reply::text("Read the new request")],
    );
    let rt = app.builder(&app.store).build().await.unwrap();
    let task = rt.start_task(app.mail("steer")).await.unwrap();
    let q = app.question(&task).await;
    let e = TaskEvent::new("reports", "s1", "delayed_report").unwrap();
    assert_eq!(
        task.deliver_event(&app.user, e).await.unwrap().status,
        TaskInputStatus::Queued
    );
    task.steer(&app.user, "s1", "Follow up later")
        .await
        .unwrap();
    assert_eq!(app.question(&task).await, q);
    let resumed = app.answer(&rt, Answer::approve(&q.id)).await;
    let done = completed(&task).await;
    assert_eq!(done.result.as_deref(), Some("Read the new request"));
    // The continuation performs the approved call, then yields to the mailbox
    // before asking the model. The next turn sees both the result and the note.
    let usage = task.usage(&app.user).await.unwrap();
    assert_eq!(usage.run_ids.len(), 3);
    assert_eq!(usage.run_ids[0], q.run_id);
    assert_eq!(usage.run_ids[1], resumed.run_id);
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.sent()[0].to, "original");
    assert_eq!(app.model.requests_for("mail").len(), 2);
    let input = support::request_text(&app.model, 1);
    assert!(input.contains("delivered"));
    assert_eq!(input.matches("Follow up later").count(), 1);
    assert_eq!(input.matches("delayed_report").count(), 1);
    for key in [
        TaskInputKey::event("reports", "s1"),
        TaskInputKey::steer("s1"),
    ] {
        let receipt = task.input_receipt(&app.user, key).await.unwrap().unwrap();
        assert_eq!(receipt.status, TaskInputStatus::Scheduled);
        assert_eq!(receipt.run_id.as_ref(), usage.run_ids.get(2));
    }
    app.finish(rt).await;
}

async fn expiry_does_not_wait_for_the_sweeper(app: App) {
    app.script(
        "mail",
        [send("expired"), send("later"), Reply::text("No mail")],
    );
    let rt = app
        .builder(&app.store)
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            question_timeout: Some(Duration::from_secs(60)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("timeout")).await.unwrap();
    let q = app.question(&task).await;
    app.clock.advance(Duration::from_secs(61));
    assert_eq!(app.questions(&rt).await, []);
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    rt.test_control().tick_sweep().await;
    completed(&task).await;
    let calls = task.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].reason, Some(ToolOutcomeReason::QuestionExpired));
    assert_eq!(calls[1].reason, Some(ToolOutcomeReason::QuestionLimit));
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn waiting_parent_and_running_sibling_have_distinct_deadlines(app: App) {
    let spawn = |agent| {
        Reply::call(
            "spawn_agent",
            json!({"agent":agent, "task":"Collect evidence"}),
        )
    };
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
        )
    };
    app.script(
        "lead",
        [
            spawn("mail"),
            spawn("research"),
            wait(),
            Reply::text("Finished"),
        ],
    );
    app.script("mail", [send("child"), Reply::text("Sent")]);
    app.script("research", [wait()]);
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("mail").description("Send mail"))
                .subagent(
                    Subagent::new("research")
                        .description("Research")
                        .timeout(Duration::from_secs(60)),
                )
                .build()
                .unwrap(),
        )
        .agent(agent("research").build().unwrap())
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(120)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "lead",
            &app.user,
            "root",
            "Work",
        ))
        .await
        .unwrap();
    let q = app.question(&task).await;
    assert_eq!(
        q.origin.path,
        [AgentKey::from("lead"), AgentKey::from("mail")]
    );
    let page = rt.questions_for(&app.user).await.unwrap();
    let context = page.task_context(&q).unwrap();
    assert_eq!(context.root_id, task.id());
    assert_eq!(context.root_request_id.as_deref(), Some("root"));
    assert_eq!(context.context_agents, q.origin.path);
    support::wait_until("all tasks waiting", || async {
        let tasks = rt.tasks(&app.thread).await.unwrap();
        tasks.len() == 3
            && tasks.iter().all(|t| match t.agent.as_str() {
                "mail" => t.status == TaskStatus::WaitingInput,
                _ => t.status == TaskStatus::Waiting,
            })
    })
    .await;
    app.clock.advance(Duration::from_secs(3600));
    rt.test_control().tick_sweep().await;
    support::wait_until("sibling expires independently", || async {
        rt.tasks(&app.thread)
            .await
            .unwrap()
            .iter()
            .any(|t| t.agent == "research" && t.status == TaskStatus::Expired)
    })
    .await;
    assert_eq!(task.snapshot().await.unwrap().status, TaskStatus::Waiting);
    assert_eq!(app.question(&task).await, q);
    app.answer(&rt, Answer::approve(&q.id)).await;
    completed(&task).await;
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.sent()[0].origin, q.origin);
    app.finish(rt).await;
}

async fn lost_worker_does_not_repeat_a_private_side_effect(app: App) {
    lost_worker(app, false).await;
}

async fn cancelling_during_a_retry_preserves_the_unknown_result(app: App) {
    lost_worker(app, true).await;
}

async fn lost_worker(app: App, cancel: bool) {
    // The worker disappears after the tool has observed the call but before
    // the result commits. The replacement must ask about this exact call.
    let (tx, mut attempts) = tokio::sync::mpsc::unbounded_channel();
    let tool = Tool::builder("publish")
        .description("Publish a notice.")
        .function(move |cx, _| {
            tx.send(cx.tool_call_id().clone()).unwrap();
            std::future::pending::<ToolResult<String>>()
        })
        .approval();
    let publisher = agent("news")
        .collaboration(Collaboration::new())
        .tool(tool)
        .build()
        .unwrap();
    app.script("news", [Reply::call("publish", json!({}))]);
    if !cancel {
        app.script("news", [Reply::text("Unconfirmed")]);
    }
    let old = app
        .builder(&app.store)
        .agent(publisher.clone())
        .build()
        .await
        .unwrap();
    let original = old
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "news",
            &app.user,
            "publish",
            "Publish",
        ))
        .await
        .unwrap();
    let first = app.question(&original).await;
    app.answer(&old, Answer::approve(&first.id)).await;
    let call = attempts.recv().await.unwrap();
    old.test_control().kill().await;
    drop(old);
    app.clock.advance(Duration::from_secs(20));
    let rt = app
        .builder(&app.peer)
        .agent(publisher)
        .build()
        .await
        .unwrap();
    let recovered = rt.task_handle(&app.thread, original.id()).await.unwrap();
    rt.test_control().tick_sweep().await;
    let retry = app.question(&recovered).await;
    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_ne!(retry.id, first.id);
    assert_eq!(retry.origin, first.origin);
    assert_eq!(retry.tool_call_id.as_ref(), Some(&call));
    if cancel {
        recovered.cancel().await.unwrap();
        assert_eq!(
            recovered.wait().await.unwrap().status,
            TaskStatus::Cancelled
        );
    } else {
        app.answer(&rt, Answer::reject(retry.id)).await;
        completed(&recovered).await;
    }
    assert!(attempts.try_recv().is_err());
    let calls = recovered.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool_call_id, call);
    assert_eq!(calls[0].reason, Some(ToolOutcomeReason::ResultUnknown));
    app.finish(rt).await;
}

async fn delayed_sweep_cannot_extend_an_expired_question(app: App) {
    app.script("mail", [send("expired")]);
    let rt = app
        .builder(&app.store)
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(60)),
            question_timeout: Some(Duration::from_secs(10)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("late")).await.unwrap();
    let q = app.question(&task).await;
    app.clock.advance(Duration::from_secs(120));
    // Cancellation is the first command after the worker wakes. The user
    // waited 10 seconds, not the full two minutes since the last sweep.
    task.cancel().await.unwrap();
    assert_eq!(task.snapshot().await.unwrap().status, TaskStatus::Expired);
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(&q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

both!(
    delayed_sweep_cannot_extend_an_expired_question,
    lost_worker_does_not_repeat_a_private_side_effect,
    cancelling_during_a_retry_preserves_the_unknown_result,
    mixed_decisions,
    answers_are_bound_to_one_task,
    concurrent_answers_on_two_workers,
    cancellation_closes_a_partly_answered_step,
    another_worker_resumes_stored_input,
    steer_does_not_edit_the_approved_call,
    event_cannot_resolve_or_revive_an_approval,
    expiry_does_not_wait_for_the_sweeper,
    waiting_parent_and_running_sibling_have_distinct_deadlines,
);
