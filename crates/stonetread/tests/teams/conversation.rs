//! Task input, publication and multi-task waits on the real public SDK.
use super::{
    Arc, ClockOffset, Collaboration, Duration, MemoryStore, Pause, Reply, ScriptedProvider, Shared,
    TestDatabase, ThreadId, author, host, model_input,
};
use stonetread::prelude::*;
use stonetread::{Outcome, RunKind, StoredMessage, TaskSnapshot, TaskStatus};

async fn parallel_tasks_keep_their_own_turns(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "quick",
        [
            Reply::text("Private draft").pause_after(0, pause.clone()),
            Reply::text("Final B"),
            Reply::text("Final A"),
            Reply::text("Combined"),
        ],
    );
    let rt = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    rt.append(&t, [Message::user("Thread history").author(&by)])
        .await
        .unwrap();
    let share = TaskOptions::new()
        .inherit_context(true)
        .publish_result(true);
    let first = TaskRequest::new(&t, "quick", &by, "a", "Private A").options(share.clone());
    let a = rt.start_task(first.clone()).await.unwrap();
    pause.entered().await;
    rt.append(&t, [Message::user("Later message").author(&by)])
        .await
        .unwrap();
    let b = rt
        .start_task(TaskRequest::new(&t, "quick", &by, "b", "Private B").options(share))
        .await
        .unwrap();
    let second = b.wait().await.unwrap();
    assert_eq!(second.status, TaskStatus::Completed);
    assert!(!a.snapshot().await.unwrap().status.is_terminal());
    assert!(model_input(&model, "quick", 0).contains("Thread history"));
    assert!(model_input(&model, "quick", 1).contains("Later message"));
    assert!(!model_input(&model, "quick", 1).contains("Private A"));
    assert_eq!(
        rt.stored_messages(&t).await.unwrap().last().unwrap().text(),
        "Final B"
    );

    let request = RunRequest::new(&t, "quick")
        .run_id("combine")
        .message(Message::user("Combine").author(&by))
        .wait_for([&a, &b]);
    let pending = rt.run(request.clone());
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut pending)
            .await
            .is_err()
    );
    assert_eq!(rt.stored_messages(&t).await.unwrap().len(), 3);
    assert_eq!(model.requests().len(), 2);
    a.steer(&by, "edit", "Revise A").await.unwrap();
    pause.release();
    let run = pending.await.unwrap();
    assert_eq!(run.wait().await.unwrap().text(), "Combined");
    let views = rt.wait_tasks(&t, [&a, &b], &by).await.unwrap();
    assert_eq!(
        [views[0].id.as_str(), views[1].id.as_str()],
        [a.id(), b.id()]
    );
    assert_ne!(views[0].instance_id, views[1].instance_id);
    let revised = model_input(&model, "quick", 2);
    assert!(revised.contains("Revise A") && revised.contains("Thread history"));
    assert!(!revised.contains("Later message") && !revised.contains("Final B"));
    let input = model_input(&model, "quick", 3);
    assert!(input.contains("Final B\nFinal A") && input.contains("Combine"));
    assert!(!input.contains("Private") && !input.contains("Revise A"));
    rt.shutdown().await;

    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let replay = rt.start_task(first).await.unwrap();
    assert_eq!(replay.id(), a.id());
    assert!(
        rt.start_task(TaskRequest::new(&t, "quick", &by, "a", "Private A"))
            .await
            .is_err()
    );
    assert_eq!(
        replay.publish_result(&by).await.unwrap(),
        a.result_message_id()
    );
    assert_eq!(rt.run(request).await.unwrap().run_id, run.run_id);
    assert_turns(&rt, &t, &by, &a, &b).await;
    assert_eq!(rt.stored_messages(&t).await.unwrap().len(), 6);
    rt.shutdown().await;
    model.assert_done();
}

async fn assert_turns(rt: &Runtime, t: &ThreadId, by: &Author, a: &TaskHandle, b: &TaskHandle) {
    assert_eq!(a.usage(by).await.unwrap().run_ids.len(), 2);
    assert_eq!(b.usage(by).await.unwrap().run_ids.len(), 1);
    let usage = rt.thread_usage(t, by).await.unwrap();
    assert_eq!(usage.tasks.len(), 2);
    assert_eq!(usage.runs.len(), 4);
    assert_eq!(usage.runs.last().unwrap().kind, RunKind::Thread);
}

async fn share_only_selected_results(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new().script(
        "quick",
        [
            Reply::text("Approved text"),
            Reply::text("Private text"),
            Reply::text("Answer"),
        ],
    );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    let other = Author::user("other");
    let seq = rt
        .append(
            &t,
            [
                Message::user("Allowed").author(&other),
                Message::user("Hidden").visible(false),
                Message::user("Excluded").in_context(false),
                Message::assistant("Incomplete").incomplete(true),
                Message::assistant("Restricted").for_agent("quick"),
                Message::developer("System"),
                Message::tool("fake", "Secret payload"),
                Message::user("Question").id("source").author(&by),
            ],
        )
        .await
        .unwrap();
    rt.append(&t, [Message::user("Late").author(&by)])
        .await
        .unwrap();
    let options = TaskOptions::new().inherit_context(true).reply_to(seq);
    assert!(
        rt.start_task(
            TaskRequest::new(&t, "quick", &other, "x", "Question").options(options.clone())
        )
        .await
        .is_err()
    );
    let a = rt
        .start_task(TaskRequest::new(&t, "quick", &by, "a", "Question").options(options))
        .await
        .unwrap();
    assert_eq!(a.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(
        model_input(&model, "quick", 0),
        "[user:other] Allowed\n[user:sam] Question"
    );
    let b = rt
        .start_task(TaskRequest::new(&t, "quick", &by, "b", "Private task"))
        .await
        .unwrap();
    let views = rt.wait_tasks(&t, [b.id(), a.id()], &by).await.unwrap();
    assert_eq!(views[0].result.as_deref(), Some("Private text"));
    assert_eq!(model_input(&model, "quick", 1), "[user:sam] Private task");
    assert!(rt.wait_tasks(&t, [&a], &other).await.is_err());
    assert!(
        rt.wait_tasks(&ThreadId::generate(), [&a], &by)
            .await
            .is_err()
    );
    assert!(rt.wait_tasks(&t, [&a, &a], &by).await.is_err());
    assert!(a.publish_result(&other).await.is_err());
    let before = rt.last_event_seq(&t).await.unwrap();
    let (one, two) = tokio::join!(a.publish_result(&by), a.publish_result(&by));
    assert_eq!(one.unwrap(), two.unwrap());
    let after = rt.last_event_seq(&t).await.unwrap();
    assert!(after > before);
    let id = a.publish_result(&by).await.unwrap();
    assert_eq!(rt.last_event_seq(&t).await.unwrap(), after);
    let rows = rt.stored_messages(&t).await.unwrap();
    let published = rows.last().unwrap();
    assert_eq!(published.id, id);
    assert_eq!(published.metadata["replyTo"], "source");
    assert_eq!(published.metadata["taskId"], a.id());
    assert_eq!(published.author.as_ref().unwrap().id(), "quick");
    assert_eq!(rows.iter().filter(|m| m.id == id).count(), 1);
    let run = rt
        .run(
            RunRequest::new(&t, "quick")
                .requested_by(&by)
                .message(Message::user("Next"))
                .wait_for([&a, &b]),
        )
        .await
        .unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let input = model_input(&model, "quick", 2);
    assert!(input.contains("Approved text") && !input.contains("Private text"));
    rt.shutdown().await;
    model.assert_done();
}

async fn unsuccessful_task_never_admits_dependent_input(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script("quick", [Reply::text("Late").pause_after(0, pause.clone())]);
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    let a = rt
        .start_task(
            TaskRequest::new(&t, "quick", &by, "a", "Private A")
                .options(TaskOptions::new().publish_result(true)),
        )
        .await
        .unwrap();
    pause.entered().await;
    assert!(a.publish_result(&by).await.is_err());
    assert!(
        rt.run(RunRequest::new(&t, "quick").wait_for([&a]))
            .await
            .is_err()
    );
    assert!(
        rt.run(
            RunRequest::threadless("quick")
                .requested_by(&by)
                .wait_for([&a])
        )
        .await
        .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rt.wait_tasks(&t, [&a], &by))
            .await
            .is_err()
    );
    assert!(!a.snapshot().await.unwrap().status.is_terminal());
    a.cancel().await.unwrap();
    pause.release();
    assert_eq!(
        rt.wait_tasks(&t, [&a], &by).await.unwrap()[0].status,
        TaskStatus::Cancelled
    );
    assert!(a.publish_result(&by).await.is_err());
    let request = RunRequest::new(&t, "quick")
        .requested_by(&by)
        .message(Message::user("Never"))
        .wait_for([&a]);
    assert!(rt.run(request).await.is_err());
    assert_eq!(
        rt.stored_messages(&t).await.unwrap(),
        [] as [StoredMessage; 0]
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn task_replies_require_an_original_public_question(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new().script("quick", [Reply::text("Done")]);
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    let mut tool = Message::user("tool output").author(&by);
    tool.tool_call_id = Some("private-call".into());
    let last = rt
        .append(
            &t,
            [
                Message::user("Available context").author(&by),
                Message::user("input reply")
                    .author(&by)
                    .question_id("pending"),
                tool,
                Message::user("  ").author(&by),
            ],
        )
        .await
        .unwrap();
    for seq in 2..=last {
        let options = TaskOptions::new().reply_to(seq);
        assert!(
            rt.start_task(TaskRequest::new(&t, "quick", &by, "wrong", "Ask").options(options))
                .await
                .is_err(),
            "sequence {seq} is not a public question"
        );
    }
    assert_eq!(rt.tasks(&t).await.unwrap(), [] as [TaskSnapshot; 0]);
    let task = rt
        .start_task(
            TaskRequest::new(&t, "quick", &by, "new", "Ask")
                .options(TaskOptions::new().inherit_context(true)),
        )
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let text = model_input(&model, "quick", 0);
    assert!(text.contains("Available context"));
    assert!(!text.contains("input reply") && !text.contains("tool output"));
    rt.shutdown().await;
    model.assert_done();
}

async fn public_questions_and_reservations_are_atomic(store: Shared, clock: ClockOffset) {
    let model =
        ScriptedProvider::new().script("quick", [Reply::text("First"), Reply::text("Second")]);
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    let other = Author::user("lee");
    let options = TaskOptions::new()
        .inherit_context(true)
        .publish_result(true);
    let first = Message::user("One")
        .id("first")
        .author(&by)
        .metadata("key", "v1");
    let second = Message::user("Two").id("second").author(&other);
    let one = TaskRequest::for_message(&t, "quick", &by, first.clone()).options(options.clone());
    let two = TaskRequest::for_message(&t, "quick", &other, second).options(options.clone());
    let (left, retry, right) = tokio::join!(
        rt.start_task(one.clone()),
        rt.start_task(one),
        rt.start_task(two),
    );
    let left = left.unwrap();
    let right = right.unwrap();
    assert_eq!(left.id(), retry.unwrap().id());
    let (a, b) = tokio::join!(left.wait(), right.wait());
    assert_eq!(a.unwrap().status, TaskStatus::Completed);
    assert_eq!(b.unwrap().status, TaskStatus::Completed);
    let rows = rt.stored_messages(&t).await.unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rt.tasks(&t).await.unwrap().len(), 2);
    for (task, question) in [(&left, "first"), (&right, "second")] {
        let published = rows
            .iter()
            .find(|row| row.id == task.result_message_id())
            .unwrap();
        assert_eq!(published.metadata["replyTo"], question);
        assert_eq!(published.metadata["taskId"], task.id());
        assert!(
            rows.iter()
                .any(|m| m.id == question && m.seq < published.seq)
        );
    }
    // Each worker receives exactly the preceding transcript plus its own question.
    for request in model.requests() {
        let last = request.messages().last().unwrap().text();
        let source = rows
            .iter()
            .position(|m| m.role == stonetread::Role::User && last.ends_with(m.text()))
            .unwrap();
        assert_eq!(request.messages().len(), source + 1);
        for (sent, stored) in request.messages().iter().zip(&rows) {
            assert!(sent.text().ends_with(stored.text()));
        }
    }
    assert!(
        rt.start_task(
            TaskRequest::for_message(&t, "quick", &by, first.metadata("key", "v2"))
                .options(options.clone())
        )
        .await
        .is_err()
    );
    // A message already committed through another API cannot be silently rebound.
    let old = Message::user("Already present").id("old").author(&by);
    rt.append(&t, [old.clone()]).await.unwrap();
    assert!(
        rt.start_task(TaskRequest::for_message(&t, "quick", &by, old).options(options))
            .await
            .is_err()
    );
    assert_eq!(rt.stored_messages(&t).await.unwrap().len(), 5);
    assert_eq!(rt.tasks(&t).await.unwrap().len(), 2);
    model.assert_done();
    rt.shutdown().await;
}

on_both_stores!(
    task_replies_require_an_original_public_question,
    public_questions_and_reservations_are_atomic,
    parallel_tasks_keep_their_own_turns,
    share_only_selected_results,
    unsuccessful_task_never_admits_dependent_input
);

#[tokio::test]
async fn failed_and_expired_prerequisites_block_admission() {
    use stonetread::model::ModelError;

    let clock = ClockOffset::new();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::fails(ModelError::Other("private failure".into())))
        .then(Reply::text("too late").pause_after(0, pause.clone()));
    let rt = Runtime::builder()
        .store(MemoryStore::with_clock(clock.clone()))
        .clock(clock.clone())
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            subagent_timeout: Duration::from_secs(5),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(
            Agent::builder("lead")
                .model("scripted")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .model_provider(model.clone())
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let by = author();
    let options = TaskOptions::new().publish_result(true);
    let failed = rt
        .start_task(
            TaskRequest::new(&thread, "lead", &by, "failed", "Fail").options(options.clone()),
        )
        .await
        .unwrap();
    assert_eq!(failed.wait().await.unwrap().status, TaskStatus::Failed);
    let expired = rt
        .start_task(TaskRequest::new(&thread, "lead", &by, "expired", "Expire").options(options))
        .await
        .unwrap();
    super::support::within("the pending task", pause.entered()).await;
    clock.advance(Duration::from_secs(6));
    assert!(expired.steer(&by, "late", "late").await.is_err());
    pause.release();
    let states = rt
        .wait_tasks(&thread, [&expired, &failed], &by)
        .await
        .unwrap();
    assert_eq!(states[0].status, TaskStatus::Expired);
    assert_eq!(states[1].status, TaskStatus::Failed);
    for task in [&failed, &expired] {
        let request = RunRequest::new(&thread, "lead")
            .requested_by(&by)
            .message(Message::user("blocked"))
            .wait_for([task]);
        assert!(rt.run(request).await.is_err());
        assert!(task.publish_result(&by).await.is_err());
    }
    assert_eq!(rt.stored_messages(&thread).await.unwrap().len(), 0);
    rt.shutdown().await;
    model.assert_done();
}
