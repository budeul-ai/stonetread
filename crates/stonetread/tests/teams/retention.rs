//! Storage cleanup must not retire a team instance between its model turns.

use super::{
    Arc, ClockOffset, Collaboration, Duration, MemoryStore, Pause, Reply, RunId, ScriptedProvider,
    Shared, TestDatabase, ThreadId, host, model_input, spawn, start, wait, waiting,
};
use stonetread::{RunRef, Runtime};

async fn assert_retained(rt: &Runtime, store: &Shared, instance: &RunId) {
    let first = RunRef::threadless(instance);
    let run = store.run(&first).await.unwrap().unwrap();
    let cutoff = run.finished_at.unwrap() + time::Duration::SECOND;
    assert!(!rt.purge_standalone(instance, cutoff, 1024).await.unwrap());
    assert!(store.run(&first).await.unwrap().is_some());
    let calls = store.model_calls(&first).await.unwrap();
    assert!(!calls.is_empty(), "the task must have a model call");
    assert_eq!(rt.prune_history(None, Some(cutoff), 1024).await.unwrap(), 0);
    assert_eq!(store.model_calls(&first).await.unwrap().len(), calls.len());
}

async fn waiting_task_keeps_its_journal(store: Shared, clock: ClockOffset) {
    let child = Pause::new();
    let parent = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                wait("all"),
                Reply::text("Digest.").pause_after(0, parent.clone()),
            ],
        )
        .script("mail", [Reply::text("Mail.").pause_after(0, child.clone())]);
    let rt = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let task = start(&rt, &thread).await;
    child.entered().await;
    waiting(&task).await;

    // The lead's turn ended, but its wait will resume in this journal.
    let lead = RunId::from(task.snapshot().await.unwrap().instance_id);
    assert_retained(&rt, &store, &lead).await;
    child.release();
    parent.entered().await;

    // The worker has finished, but the lead may still ask it to follow up.
    let mail = RunId::from(
        rt.tasks(&thread)
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.agent == "mail")
            .unwrap()
            .instance_id,
    );
    assert_retained(&rt, &store, &mail).await;
    parent.release();
    let completed = task.wait().await.unwrap();
    assert_eq!(completed.result.as_deref(), Some("Digest."));
    assert!(model_input(&model, "lead", 2).contains("Mail."));
    let cutoff = store.now().await.unwrap() + time::Duration::SECOND;
    assert!(rt.prune_history(None, Some(cutoff), 1024).await.unwrap() > 0);
    for instance in [&lead, &mail] {
        while rt.purge_standalone(instance, cutoff, 1).await.unwrap() {}
        assert!(
            store
                .run(&RunRef::threadless(instance))
                .await
                .unwrap()
                .is_none()
        );
    }
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(waiting_task_keeps_its_journal);
