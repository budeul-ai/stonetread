//! A child can pause without delivering a final result to its parent.
use super::*;
use stonetread::{ErrorCode, Outcome};

fn delegate(name: &str) -> Reply {
    Reply::call("delegate_task", json!({"agent":name, "task":"Send mail"}))
}

fn worker() -> Subagent {
    Subagent::new("mail").description("Send mail")
}

async fn host(app: &App, target: Subagent) -> Runtime {
    app.builder(&app.store)
        .agent(agent("lead").subagent(target).build().unwrap())
        .build()
        .await
        .unwrap()
}

async fn start(app: &App, rt: &Runtime) -> RunHandle {
    rt.run(
        RunRequest::new(&app.thread, "lead")
            .requested_by(&app.user)
            .message(Message::user("Work").author(&app.user)),
    )
    .await
    .unwrap()
}

async fn interrupt(parent: &RunHandle) -> PendingQuestion {
    let result = parent.wait().await.unwrap();
    let Outcome::Interrupted(mut asks) = result.outcome else {
        panic!("expected the original parent to pause, got {result:?}")
    };
    assert_eq!(asks.len(), 1);
    assert!(result.pending_questions.iter().any(|q| q.id == asks[0].id));
    asks.pop().unwrap()
}

async fn successive_approvals(app: App) {
    app.script("lead", [delegate("mail"), Reply::text("Parent done")]);
    app.script(
        "mail",
        [send("one"), send("two"), Reply::text("Child done")],
    );
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    let first = interrupt(&parent).await;
    assert_eq!(
        first.origin.path,
        [AgentKey::from("lead"), AgentKey::from("mail")]
    );
    assert_eq!(first.origin.thread.as_ref(), Some(&app.thread));
    assert_eq!(first.origin.subagent.as_ref(), Some(&first.run_id));
    assert!(first.origin.task.is_none());
    assert_eq!(app.questions(&rt).await, std::slice::from_ref(&first));
    let first_seconds = first.expires_at.unwrap().unix_timestamp()
        - app.store.now().await.unwrap().unix_timestamp();
    assert!((860..=901).contains(&first_seconds), "{first_seconds}");
    app.clock.advance(Duration::from_secs(600));
    let resumed = app.answer(&rt, Answer::approve(&first.id)).await;
    assert_eq!(resumed.run_ref(), parent.run_ref());
    let second = interrupt(&resumed).await;
    assert_eq!(second.origin, first.origin);
    assert_ne!(second.run_id, first.run_id);
    assert_ne!(second.id, first.id);
    let next_seconds = second.expires_at.unwrap().unix_timestamp()
        - app.store.now().await.unwrap().unix_timestamp();
    assert!((560..=601).contains(&next_seconds), "{next_seconds}");
    assert_eq!(app.model.requests_for("lead").len(), 1);
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.sent()[0].origin, first.origin);
    // Even within the same child journal the question belongs to the exact asking run.
    let old = RunRef::threadless(&first.run_id);
    assert_eq!(
        rt.run_handle(&old)
            .await
            .unwrap()
            .answer([Answer::approve(&second.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    let active = RunRef::standalone_child(first.run_id, second.run_id);
    let final_parent = rt
        .run_handle(&active)
        .await
        .unwrap()
        .answer([Answer::approve(second.id)], &app.user)
        .await
        .unwrap();
    assert_eq!(final_parent.run_ref(), parent.run_ref());
    let result = final_parent.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "Parent done");
    assert_eq!(app.sent().len(), 2);
    assert_eq!(app.sent()[1].to, "two");
    assert_eq!(app.sent()[1].origin, second.origin);
    assert_eq!(app.model.requests_for("lead").len(), 2);
    app.finish(rt).await;
}

async fn three_refusals_stop_new_questions(app: App) {
    app.script("lead", [delegate("mail"), Reply::text("Stopped asking")]);
    app.script(
        "mail",
        [
            send("a"),
            send("b"),
            send("c"),
            send("d"),
            Reply::text("No delivery"),
        ],
    );
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    for _ in 0..3 {
        let q = interrupt(&parent).await;
        app.answer(&rt, Answer::reject(q.id)).await;
    }
    let done = parent.wait().await.unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    assert_eq!(done.text(), "Stopped asking");
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn expiry_completes_the_parent(app: App) {
    app.script("lead", [delegate("mail"), Reply::text("Expired")]);
    app.script(
        "mail",
        [send("expired"), send("again"), Reply::text("No delivery")],
    );
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    let q = interrupt(&parent).await;
    app.clock.advance(Duration::from_secs(901));
    rt.test_control().tick_sweep().await;
    let done = parent.wait().await.unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    assert_eq!(done.text(), "Expired");
    assert_eq!(
        rt.answer(&app.thread, [Answer::approve(q.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn cancelling_the_parent_closes_the_continuation(app: App) {
    app.script("lead", [delegate("mail")]);
    app.script("mail", [send("allowed"), send("pending")]);
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    let first = interrupt(&parent).await;
    app.answer(&rt, Answer::approve(first.id)).await;
    let second = interrupt(&parent).await;
    let asking = RunRef::standalone_child(first.run_id, second.run_id);
    for _ in 0..2 {
        parent.cancel().await.unwrap();
    }
    assert_eq!(parent.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(
        rt.run_handle(&asking)
            .await
            .unwrap()
            .answer([Answer::approve(&second.id)], &app.user)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert_eq!(app.sent().len(), 1);
    assert_eq!(app.sent()[0].to, "allowed");
    app.finish(rt).await;
}

async fn cancelling_a_paused_child_delivers_once(app: App) {
    app.script("lead", [delegate("mail"), Reply::text("Child was stopped")]);
    app.script("mail", [send("pending")]);
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    let q = interrupt(&parent).await;
    let child = rt.run_handle(&RunRef::threadless(&q.run_id)).await.unwrap();
    child.cancel().await.unwrap();
    child.cancel().await.unwrap();
    assert_eq!(parent.wait().await.unwrap().text(), "Child was stopped");
    rt.test_control().tick_sweep().await;
    assert_eq!(app.model.requests_for("lead").len(), 2);
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn refusal_and_short_deadline_skip_the_card(app: App) {
    for target in [
        worker().refuse_questions(true),
        worker().timeout(Duration::from_secs(90)),
    ] {
        app.script("lead", [delegate("mail"), Reply::text("Done")]);
        app.script("mail", [send("ignored"), Reply::text("No delivery")]);
        let rt = host(&app, target).await;
        let parent = start(&app, &rt).await;
        assert_eq!(parent.wait().await.unwrap().outcome, Outcome::Succeeded);
        assert!(app.sent().is_empty());
        assert_eq!(app.questions(&rt).await, []);
        rt.shutdown().await;
    }
    app.model.assert_done();
}

async fn threadless_parent_can_answer_by_child_run(app: App) {
    app.script("lead", [delegate("notes"), Reply::text("Done")]);
    app.script(
        "notes",
        [Reply::call("publish", json!({})), Reply::text("Published")],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .subagent(Subagent::new("notes").description("Publish"))
                .build()
                .unwrap(),
        )
        .agent(
            agent("notes")
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let parent = rt
        .run(
            RunRequest::threadless("lead")
                .requested_by(&app.user)
                .message(Message::user("Work").author(&app.user)),
        )
        .await
        .unwrap();
    let q = interrupt(&parent).await;
    assert!(q.origin.thread.is_none());
    let child = RunRef::standalone_child(q.origin.subagent.unwrap(), q.run_id);
    let resumed = rt
        .run_handle(&child)
        .await
        .unwrap()
        .answer([Answer::approve(&q.id)], &app.user)
        .await
        .unwrap();
    assert_eq!(resumed.run_ref(), parent.run_ref());
    assert_eq!(resumed.wait().await.unwrap().text(), "Done");
    rt.shutdown().await;
    app.model.assert_done();
}

async fn parent_question_then_two_children(app: App) {
    app.script(
        "lead",
        [
            delegate("mail")
                .and_call("delegate_task", json!({"agent":"notes", "task":"Publish"}))
                .and_call("report", json!({})),
            Reply::text("Both finished"),
        ],
    );
    app.script("mail", [send("approved"), Reply::text("Mail done")]);
    app.script(
        "notes",
        [Reply::call("publish", json!({})), Reply::text("Notes done")],
    );
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .tool(support::approval_tool("report"))
                .subagent(worker())
                .subagent(Subagent::new("notes").description("Publish"))
                .build()
                .unwrap(),
        )
        .agent(
            agent("notes")
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let parent = start(&app, &rt).await;
    let public = interrupt(&parent).await;
    assert!(!public.origin.is_delegated());
    support::wait_until("the parent and both children have asked", || async {
        app.questions(&rt).await.len() == 3
    })
    .await;
    let continuation = app.answer(&rt, Answer::approve(public.id)).await;
    let one = interrupt(&continuation).await;
    assert!(one.origin.subagent.is_some());
    let first_parent = app.answer(&rt, Answer::approve(&one.id)).await;
    assert_eq!(first_parent.run_ref(), parent.run_ref());
    let two = interrupt(&first_parent).await;
    assert!(two.origin.subagent.is_some());
    assert_ne!(one.origin.subagent, two.origin.subagent);
    assert_eq!(app.model.requests_for("lead").len(), 1);
    let last_parent = app.answer(&rt, Answer::approve(two.id)).await;
    assert_eq!(last_parent.wait().await.unwrap().text(), "Both finished");
    assert_eq!(continuation.wait().await.unwrap().text(), "Both finished");
    assert_eq!(app.sent().len(), 1);
    let requests = app.model.requests_for("lead");
    assert_eq!(requests.len(), 2);
    for result in ["Mail done", "Notes done"] {
        assert_eq!(
            requests[1]
                .messages()
                .iter()
                .filter(|m| m.text().contains(result))
                .count(),
            1
        );
    }
    app.finish(rt).await;
}

// Approval is evaluated before ordinary calls start, but the user sees
// the question only after all of those calls have finished.
async fn mixed_step(app: &App, seconds: u64) -> (Runtime, RunHandle) {
    let clock = app.clock.clone();
    let slow = Tool::builder("prepare")
        .description("Prepare the attachment.")
        .function(move |_, _| {
            clock.advance(Duration::from_secs(90));
            std::future::ready(Ok::<_, ToolError>("Prepared"))
        });
    app.script("lead", [delegate("reports"), Reply::text("Done")]);
    app.script(
        "reports",
        [
            Reply::call("publish", json!({})).and_call("prepare", json!({})),
            Reply::text("Report ready"),
        ],
    );
    let target = Subagent::new("reports")
        .description("Publish")
        .timeout(Duration::from_secs(seconds));
    let rt = app
        .builder(&app.store)
        .worker(stonetread::WorkerSettings {
            lease_duration: Duration::from_secs(300),
            ..crate::support::test_worker()
        })
        .agent(agent("lead").subagent(target).build().unwrap())
        .agent(
            agent("reports")
                .tool(slow)
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let parent = start(app, &rt).await;
    (rt, parent)
}

async fn mixed_step_skips_a_question_with_too_little_time(app: App) {
    let (rt, parent) = mixed_step(&app, 180).await;
    // Only 90 seconds remain. Half of that is below the 60 second minimum.
    assert_eq!(parent.wait().await.unwrap().outcome, Outcome::Succeeded);
    let child = rt.subagent_runs(&app.thread).await.unwrap().pop().unwrap();
    let calls = app
        .store
        .tool_calls(&stonetread::store::ToolCallQuery::new(child.run.scope))
        .await
        .unwrap();
    assert!(
        calls
            .iter()
            .any(|c| c.name == "prepare" && c.status == ToolCallStatus::Succeeded)
    );
    assert!(calls.iter().any(|c| c.name == "publish"
        && c.status == ToolCallStatus::Denied
        && c.started_at.is_none()));
    app.finish(rt).await;
}

async fn mixed_step_clips_the_card_to_the_remaining_parent_time(app: App) {
    let (rt, parent) = mixed_step(&app, 270).await;
    let q = interrupt(&parent).await;
    // 270 seconds minus 90 seconds of work leaves at most 90 seconds for approval.
    let remaining =
        q.expires_at.unwrap().unix_timestamp() - app.store.now().await.unwrap().unix_timestamp();
    assert!((60..=91).contains(&remaining), "{remaining}");
    app.answer(&rt, Answer::approve(q.id)).await;
    assert_eq!(parent.wait().await.unwrap().outcome, Outcome::Succeeded);
    app.finish(rt).await;
}

both!(
    mixed_step_skips_a_question_with_too_little_time,
    mixed_step_clips_the_card_to_the_remaining_parent_time,
    parent_question_then_two_children,
    successive_approvals,
    three_refusals_stop_new_questions,
    expiry_completes_the_parent,
    cancelling_the_parent_closes_the_continuation,
    cancelling_a_paused_child_delivers_once,
    refusal_and_short_deadline_skip_the_card,
    threadless_parent_can_answer_by_child_run,
);

async fn keyed_subagent_answer_keeps_the_parent_waiting_for_the_next_question(app: App) {
    use stonetread::RunRef;
    app.script("lead", [delegate("mail"), Reply::text("parent done")]);
    app.script(
        "mail",
        [send("one"), send("two"), Reply::text("child done")],
    );
    let rt = host(&app, worker()).await;
    let parent = start(&app, &rt).await;
    let first = interrupt(&parent).await;
    rt.answer_once(
        &app.thread,
        "first",
        [Answer::approve(&first.id)],
        &app.user,
    )
    .await
    .unwrap();
    let second = interrupt(&parent).await;
    let initial = RunRef::threadless(first.run_id.clone());
    rt.run_handle(&initial)
        .await
        .unwrap()
        .answer_once("first", [Answer::approve(&first.id)], &app.user)
        .await
        .unwrap();
    let continuation = RunRef::standalone_child(first.run_id, second.run_id.clone());
    let blocked = rt
        .run_handle(&continuation)
        .await
        .unwrap()
        .answer_once("first", [Answer::approve(&second.id)], &app.user)
        .await
        .unwrap_err();
    assert_eq!(blocked.code(), ErrorCode::InvalidArgument);
    assert_eq!(app.questions(&rt).await, std::slice::from_ref(&second));
    rt.answer_once(
        &app.thread,
        "second",
        [Answer::reject(second.id)],
        &app.user,
    )
    .await
    .unwrap();
    assert_eq!(parent.wait().await.unwrap().text(), "parent done");
    assert_eq!(app.sent().len(), 1);
    app.finish(rt).await;
}

both!("st_keyed"; keyed_subagent_answer_keeps_the_parent_waiting_for_the_next_question);
