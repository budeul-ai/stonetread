//! Loading the receipt for a previous reservation must not submit it.
use super::{
    Arc, ClockOffset, Duration, Reply, ScriptedProvider, Shared, TestDatabase, author, host, start,
    wait, waiting,
};
use stonetread::prelude::*;
use stonetread::{ErrorCode, ExecutionScope, TaskSnapshot, TaskStatus};

async fn lookup_by_request(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new()
        .script("lead", [wait("any")])
        .script("quick", [Reply::text("Filed")]);
    let first = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let by = author();
    let key = "request-1";
    assert!(
        first
            .task_for_request(&t, key, &by)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(first.tasks(&t).await.unwrap(), Vec::<TaskSnapshot>::new());
    assert!(first.task_for_request(&t, "", &by).await.is_err());
    assert!(
        first
            .task_for_request(&t, key, &Author::new(""))
            .await
            .is_err()
    );
    let active = start(&first, &t).await;
    waiting(&active).await;
    let answered = first
        .start_task(TaskRequest::for_message(
            &t,
            "quick",
            &by,
            Message::user("File this note").id("note-2"),
        ))
        .await
        .unwrap();
    assert_eq!(answered.wait().await.unwrap().status, TaskStatus::Completed);
    let published = first.stored_messages(&t).await.unwrap();
    first.shutdown().await;
    let next = host(store.clone(), &clock, &model, Collaboration::new()).await;
    assert!(
        next.task_for_request(&t, "other", &by)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        next.task_for_request(&ThreadId::generate(), key, &by)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        next.task_for_request(&t, key, &Author::user("other"))
            .await
            .unwrap()
            .is_none()
    );
    let (a, b) = tokio::join!(
        next.task_for_request(&t, key, &by),
        next.task_for_request(&t, "note-2", &by),
    );
    let a = a.unwrap().unwrap();
    let b = b.unwrap().unwrap();
    assert_eq!(a.id(), active.id());
    assert_eq!(b.id(), answered.id());
    assert_eq!(next.tasks(&t).await.unwrap().len(), 2);
    assert_eq!(next.stored_messages(&t).await.unwrap(), published);
    a.cancel().await.unwrap();
    assert_eq!(a.wait().await.unwrap().status, TaskStatus::Cancelled);
    assert_eq!(b.snapshot().await.unwrap().status, TaskStatus::Completed);
    let renamed = author().name("Updated display name");
    let prior = next
        .task_for_request(&t, key, &renamed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        prior.snapshot().await.unwrap().status,
        TaskStatus::Cancelled
    );
    store
        .delete_thread(&ExecutionScope::from(&t), &|_| vec![])
        .await
        .unwrap();
    assert!(matches!(b.context_agents(&by).await, Err(e) if e.code() == ErrorCode::ThreadDeleted));
    for request in [key, "never-submitted"] {
        let result = next.task_for_request(&t, request, &by).await;
        assert!(matches!(result, Err(e) if e.code() == ErrorCode::ThreadDeleted));
    }
    next.shutdown().await;
    model.assert_done();
}

async fn histories_by_thread(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new()
        .script("lead", [wait("any")])
        .script("quick", [Reply::text("Filed")]);
    let runtime = host(store, &clock, &model, Collaboration::new()).await;
    let active = ThreadId::from("z");
    let settled = ThreadId::from("a");
    let pending = start(&runtime, &active).await;
    waiting(&pending).await;
    let job = runtime
        .start_task(TaskRequest::new(
            &settled,
            "quick",
            &author(),
            "request-1",
            "File a note",
        ))
        .await
        .unwrap();
    assert_eq!(job.wait().await.unwrap().status, TaskStatus::Completed);
    runtime.archive_thread(&settled).await.unwrap();
    let mut ids = vec![ThreadId::from("unused"); 100];
    ids[0].clone_from(&active);
    ids[37].clone_from(&settled);
    ids[99].clone_from(&active);
    let batch = runtime.tasks_by_thread(&ids).await.unwrap();
    assert_eq!(batch.len(), ids.len());
    assert_eq!(batch[0], runtime.tasks(&active).await.unwrap());
    assert_eq!(batch[0], batch[99]);
    assert_eq!(batch[37], runtime.tasks(&settled).await.unwrap());
    assert_eq!(batch[37].len(), 1);
    assert_eq!(batch.iter().filter(|rows| rows.is_empty()).count(), 97);
    assert_eq!(
        runtime.tasks_by_thread(&[]).await.unwrap(),
        Vec::<Vec<stonetread::TaskSnapshot>>::new()
    );
    ids.push(settled);
    assert_eq!(
        runtime.tasks_by_thread(&ids).await.unwrap_err().code(),
        ErrorCode::InvalidArgument,
    );
    assert_eq!(
        runtime
            .tasks_by_thread(&["".into()])
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidId,
    );
    pending.cancel().await.unwrap();
    runtime.shutdown().await;
    model.assert_done();
}

on_both_stores!(lookup_by_request, histories_by_thread);
