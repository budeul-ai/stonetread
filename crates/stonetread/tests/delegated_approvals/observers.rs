//! Notifications follow the stored task, not a particular process or Run.
use super::*;
use stonetread::agui;
use stonetread::testing::observers_delivered;
use stonetread::{
    ErrorCode, FinishedTask, ObserverError, TaskObserver, WaitingTask, callbacks::BoxFuture,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

#[derive(Clone)]
struct Receipt {
    received: UnboundedSender<TaskSnapshot>,
    action: Action,
}

#[derive(Clone, Copy)]
enum Action {
    Ack,
    Hold,
    Fail,
}

impl TaskObserver for Receipt {
    fn task_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        task: &'a FinishedTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let root = runtime.task_handle(&task.thread, &task.task.id).await?;
            assert_eq!(root.snapshot().await?, task.task);
            assert!(task.task.parent_id.is_none());
            let owner = Author::user("sam");
            if task.task.status == TaskStatus::Completed {
                root.publish_result(&owner).await?;
            }
            self.received.send(task.task.clone()).unwrap();
            match self.action {
                Action::Ack => Ok(()),
                Action::Hold => std::future::pending().await,
                Action::Fail => Err(ObserverError::new("try again")),
            }
        })
    }

    fn task_waiting_input<'a>(
        &'a self,
        rt: &'a Runtime,
        wait: &'a WaitingTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let questions = rt
                .questions_for(&Author::user("sam"))
                .thread(&wait.thread)
                .await?
                .items;
            assert!(
                questions
                    .iter()
                    .any(|q| q.run_id == wait.run_id
                        && q.origin.task.as_ref() == Some(&wait.task.id))
            );
            self.received.send(wait.task.clone()).unwrap();
            if matches!(self.action, Action::Fail) {
                return Err(ObserverError::new("verify again"));
            }
            Ok(())
        })
    }
}

fn channel(action: Action) -> (Receipt, UnboundedReceiver<TaskSnapshot>) {
    let (received, messages) = unbounded_channel();
    (Receipt { received, action }, messages)
}

async fn crash_before_ack(app: App) {
    app.script("mail", [Reply::text("Ready")]);
    let (observer, mut notices) = channel(Action::Hold);
    let rt = app
        .builder(&app.store)
        .task_observer("ship", observer)
        .build()
        .await
        .unwrap();
    let root = rt.start_task(app.mail("one")).await.unwrap();
    let outcome = completed(&root).await;
    assert_eq!(notices.recv().await.unwrap(), outcome);
    assert_eq!(app.store.undelivered_observers().await.unwrap(), 1);
    assert!(
        !rt.thread_usage(&app.thread, &app.user)
            .await
            .unwrap()
            .active
    );
    rt.test_control().kill().await;
    drop(rt);

    // Two different pools race recovery after the first worker published but
    // died before it could record the acknowledgement.
    app.clock.advance(Duration::from_secs(31));
    let (observer, mut received) = channel(Action::Ack);
    let (left, right) = tokio::join!(
        app.builder(&app.store)
            .task_observer("ship", observer.clone())
            .build(),
        app.builder(&app.peer)
            .task_observer("ship", observer)
            .build()
    );
    let left = left.unwrap();
    let right = right.unwrap();
    assert_eq!(received.recv().await.unwrap(), outcome);
    observers_delivered(&right).await.unwrap();
    assert_eq!(
        left.start_task(app.mail("one")).await.unwrap().id(),
        root.id()
    );
    left.test_control().tick_sweep().await;
    assert_eq!(
        agui::snapshot(&left, &app.thread)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
    left.shutdown().await;
    right.shutdown().await;
    assert!(received.try_recv().is_err());
    app.model.assert_done();
}

async fn resume_wait_and_cancel(app: App) {
    app.script("mail", [send("owner")]);
    let (observer, mut notices) = channel(Action::Fail);
    let rt = app
        .builder(&app.store)
        .task_observer("verify", observer)
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("wait")).await.unwrap();
    let waiting = notices.recv().await.unwrap();
    assert_eq!(waiting.status, TaskStatus::WaitingInput);
    assert_eq!(waiting.id, task.id());
    // A transient error must not park the failed check in the idle cache.
    rt.test_control().tick_sweep().await;
    assert_eq!(notices.recv().await.unwrap(), waiting);
    rt.test_control().kill().await;
    drop(rt);
    let (observer, mut notices) = channel(Action::Ack);
    let rt = app
        .builder(&app.peer)
        .task_observer("verify", observer)
        .build()
        .await
        .unwrap();
    assert_eq!(notices.recv().await.unwrap(), waiting);
    rt.recheck_waiting_tasks();
    assert_eq!(notices.recv().await.unwrap(), waiting);
    let root = rt.task_handle(&app.thread, &waiting.id).await.unwrap();
    root.cancel().await.unwrap();
    assert_eq!(notices.recv().await.unwrap().status, TaskStatus::Cancelled);
    observers_delivered(&rt).await.unwrap();
    assert!(app.sent().is_empty());
    app.finish(rt).await;
}

async fn retry_only_missing_observer(app: App) {
    app.script("mail", [Reply::text("Ready")]);
    let (ok, mut first) = channel(Action::Ack);
    let (fails, mut second) = channel(Action::Fail);
    let rt = app
        .builder(&app.store)
        .task_observer("a", ok)
        .task_observer("b", fails)
        .build()
        .await
        .unwrap();
    let task = rt.start_task(app.mail("first")).await.unwrap();
    let done = completed(&task).await;
    assert_eq!(first.recv().await.unwrap(), done);
    assert_eq!(second.recv().await.unwrap(), done);
    assert_eq!(
        observers_delivered(&rt).await.unwrap_err().code(),
        ErrorCode::ObserverFailed
    );
    rt.shutdown().await;
    app.clock.advance(Duration::from_secs(5));
    let (ok, mut received) = channel(Action::Ack);
    // A reporting worker with no registered task lead can recover deliveries.
    let peer = Runtime::builder()
        .store(app.peer.clone())
        .clock(app.clock.clone())
        .model_provider(app.model.clone())
        .agent(agent("monitor").build().unwrap())
        .task_observer("a", ok.clone())
        .task_observer("b", ok.clone())
        .task_observer("c", ok)
        .build()
        .await
        .unwrap();
    assert_eq!(received.recv().await.unwrap(), done);
    observers_delivered(&peer).await.unwrap();
    assert!(received.try_recv().is_err());
    app.finish(peer).await;
}

async fn expired_before_first_run_and_failed_model(app: App) {
    use stonetread::model::ModelError;
    let (observer, mut notices) = channel(Action::Ack);
    let rt = app
        .builder(&app.store)
        .task_observer("desk", observer)
        .build()
        .await
        .unwrap();
    // On the current-thread runtime the scheduler has yet to poll the reservation.
    let expired = rt
        .start_task(app.mail("late").task_timeout(Duration::from_secs(5)))
        .await
        .unwrap();
    app.clock.advance(Duration::from_secs(10));
    let notice = notices.recv().await.unwrap();
    assert_eq!(notice.id, expired.id());
    assert_eq!(notice.status, TaskStatus::Expired);
    assert_eq!(
        expired.usage(&app.user).await.unwrap().run_ids,
        Vec::<RunId>::new()
    );
    app.script(
        "mail",
        [Reply::fails(ModelError::Other("provider error".into()))],
    );
    let failed = rt.start_task(app.mail("fail")).await.unwrap();
    let notice = notices.recv().await.unwrap();
    assert_eq!(notice.id, failed.id());
    assert_eq!(notice.status, TaskStatus::Failed);
    observers_delivered(&rt).await.unwrap();
    app.finish(rt).await;
}

async fn child_wait_does_not_finish_root(app: App) {
    app.script(
        "lead",
        [
            Reply::call("spawn_agent", json!({"agent":"mail", "task":"Send mail"})),
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
            ),
            Reply::text("Complete"),
        ],
    );
    app.script("mail", [send("child"), Reply::text("Sent")]);
    let (observer, mut notices) = channel(Action::Ack);
    let rt = app
        .builder(&app.store)
        .agent(
            agent("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("mail").description("Send mail"))
                .build()
                .unwrap(),
        )
        .task_observer("desk", observer)
        .build()
        .await
        .unwrap();
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "lead",
            &app.user,
            "root",
            "Work",
        ))
        .await
        .unwrap();
    let waiting = notices.recv().await.unwrap();
    assert_eq!(waiting.parent_id.as_deref(), Some(root.id()));
    assert_eq!(waiting.status, TaskStatus::WaitingInput);
    let question = app.question(&root).await;
    app.answer(&rt, Answer::approve(&question.id)).await;
    let outcome = completed(&root).await;
    assert_eq!(notices.recv().await.unwrap(), outcome);
    observers_delivered(&rt).await.unwrap();
    assert!(notices.try_recv().is_err());
    app.finish(rt).await;
}

both!("st_task_observer";
    crash_before_ack,
    resume_wait_and_cancel,
    retry_only_missing_observer,
    expired_before_first_run_and_failed_model,
    child_wait_does_not_finish_root,
);
