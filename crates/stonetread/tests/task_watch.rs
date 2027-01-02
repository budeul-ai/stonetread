//! Watch owners on distinct runtimes, then reconnect to the same saved task tree.
#![allow(clippy::unwrap_used)]

mod support;

use futures::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use serde_json::json;
use stonetread::files::{FileContext, FilePurpose, FileStore};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{Error, ErrorCode, ExecutionScope, FileRef, TaskSnapshot, TaskStatus};
use stonetread_store::testing::TestDatabase;
use tokio::time::timeout;

async fn host(store: impl stonetread::IntoStore, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .worker(crate::support::test_worker())
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("reader").description("Look up a policy."))
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("reader")
                .model("scripted:reader")
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

fn script(paused: &Pause) -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"reader", "task":"Private lookup."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":30_000}),
                ),
                Reply::text("Done."),
            ],
        )
        .script(
            "reader",
            [
                Reply::call(
                    "send_message",
                    json!({"target":"parent","message":"Checking."}),
                ),
                Reply::text("Found it.").pause_after(0, paused.clone()),
            ],
        )
}

async fn selected(
    observer: &Runtime,
    thread: &ThreadId,
    child: &TaskSnapshot,
    sam: &Author,
    pat: &Author,
    expected: &[TaskSnapshot],
) -> stonetread::TaskHandle {
    let picked = observer
        .tasks_for_requests(thread, &["absent", "one", "one"])
        .await
        .unwrap();
    assert_eq!(picked, expected);

    let requests = [ThreadId::generate(), thread.clone(), thread.clone()];
    let batch = observer.tasks_by_thread(&requests).await.unwrap();
    assert_eq!(batch.len(), requests.len());
    assert_eq!(batch[0], Vec::<stonetread::TaskSnapshot>::new());
    assert_eq!(batch[1], expected);
    assert_eq!(batch[2], expected);

    let (handle, snapshot) = observer.open_task(thread, &child.id).await.unwrap();
    assert_eq!(&snapshot, child);
    assert_eq!(handle.family(sam).await.unwrap(), expected);
    assert!(handle.family(pat).await.is_err());
    assert!(observer.open_task(thread, "absent").await.is_err());
    handle
}

async fn changes(first: impl stonetread::IntoStore, second: impl stonetread::IntoStore) {
    let paused = Pause::new();
    let model = script(&paused);
    let publisher = host(first, &model).await;
    let observer = host(second, &model).await;
    let thread = ThreadId::generate();
    let sam = Author::user("sam");
    let pat = Author::user("pat");
    let mut mine = observer.watch_tasks(&thread, &sam).await.unwrap();
    let mut theirs = observer.watch_tasks(&thread, &pat).await.unwrap();
    let task = publisher
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &sam,
            "one",
            "Investigate.",
        ))
        .await
        .unwrap();

    // Both initial reads happened at registration, before the first task.
    assert_eq!(mine.next().await.unwrap().unwrap().len(), 0);
    assert_eq!(theirs.next().await.unwrap().unwrap().len(), 0);
    paused.entered().await;
    loop {
        let rows = mine.next().await.unwrap().unwrap();
        if rows
            .iter()
            .any(|t| t.agent == "reader" && t.progress == ["Checking."])
        {
            assert_eq!(rows.len(), 2);
            break;
        }
    }
    // Neither somebody else's task nor a regular chat message changes Pat's view.
    publisher
        .append(&thread, [Message::user("Hi").author(pat.clone())])
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_millis(60), theirs.next())
            .await
            .is_err()
    );
    paused.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let expected = publisher.tasks(&thread).await.unwrap();
    while mine.next().await.unwrap().unwrap() != expected {}
    let child = expected.iter().find(|t| t.parent_id.is_some()).unwrap();
    let handle = selected(&observer, &thread, child, &sam, &pat, &expected).await;
    let mut single = observer.watch_task(&thread, &child.id, &sam).await.unwrap();
    assert_eq!(
        single.next().await.unwrap().unwrap().as_slice(),
        std::slice::from_ref(child)
    );
    let mut resumed = observer.watch_tasks(&thread, &sam).await.unwrap();
    assert_eq!(resumed.next().await.unwrap().unwrap(), expected);
    let mut empty = observer.watch_tasks(&thread, &pat).await.unwrap();
    assert_eq!(empty.next().await.unwrap().unwrap().len(), 0);
    assert!(
        timeout(Duration::from_millis(60), mine.next())
            .await
            .is_err()
    );

    // Registration already captured text without attachments. Deletion
    // before the first poll must not leak that snapshot or its answer.
    let mut queued = observer.watch_tasks(&thread, &sam).await.unwrap();
    let mut queued_one = observer.watch_task(&thread, task.id(), &sam).await.unwrap();
    publisher.delete_thread(&thread).await.unwrap();
    let deleted = observer.tasks_for_requests(&thread, &["one"]).await;
    assert_eq!(deleted.unwrap_err().code(), ErrorCode::ThreadDeleted);
    let batch = observer
        .tasks_by_thread(&[ThreadId::generate(), thread.clone()])
        .await;
    assert_eq!(batch.unwrap_err().code(), ErrorCode::ThreadDeleted);
    assert!(handle.family(&sam).await.is_err());
    assert!(observer.open_task(&thread, &child.id).await.is_err());
    for watch in [
        &mut mine,
        &mut theirs,
        &mut single,
        &mut queued,
        &mut queued_one,
    ] {
        assert_eq!(
            watch.next().await.unwrap().unwrap_err().code(),
            ErrorCode::ThreadDeleted
        );
        assert!(watch.next().await.is_none());
    }
    assert_eq!(
        observer
            .watch_tasks(&thread, &sam)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted
    );
    observer.shutdown().await;
    publisher.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn owner_progress_reconnect_and_delete_memory() {
    let store = MemoryStore::new();
    support::within(
        "the owner's task snapshots",
        Box::pin(changes(store.clone(), store)),
    )
    .await;
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn owner_progress_reconnect_and_delete_across_mysql_pools() {
    let Some(db) = TestDatabase::create("st_task_watch").await else {
        return;
    };
    timeout(
        Duration::from_secs(60),
        Box::pin(changes(db.store(), db.second_store().await)),
    )
    .await
    .unwrap();
}

struct FileAccess(Arc<AtomicBool>);

impl FileStore for FileAccess {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        _file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<()>> {
        Box::pin(async move {
            if cx.purpose == FilePurpose::Read && !self.0.load(Ordering::SeqCst) {
                return Err(Error::invalid_argument("revoked"));
            }
            Ok(())
        })
    }

    fn read<'a>(
        &'a self,
        _cx: &'a FileContext,
        _file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<Vec<u8>>> {
        Box::pin(async { Err(Error::invalid_argument("watchers never need file bytes")) })
    }
}

async fn revoked_file_access(store: impl stonetread::IntoStore) -> stonetread::Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let file = FileRef::new("private", 3, "private.png", "image/png", 8)?;
    let model = ScriptedProvider::new().then_file(file.clone());
    let rt = Runtime::builder()
        .store(store)
        .worker(crate::support::test_worker())
        .file_store(FileAccess(allowed.clone()))
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .build()
        .await?;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let mut pending_change = rt.watch_tasks(&thread, &owner).await?;
    assert_eq!(
        pending_change.next().await.unwrap()?,
        Vec::<TaskSnapshot>::new()
    );
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &owner,
            "one",
            "Illustrate.",
        ))
        .await?;
    let result = task.wait().await?;
    assert!(result.attachments().eq([&file]));
    // Capture a first snapshot before revocation, then delay the first poll.
    let mut pending_first = rt.watch_tasks(&thread, &owner).await?;
    let mut one = rt.watch_task(&thread, task.id(), &owner).await?;
    allowed.store(false, Ordering::SeqCst);
    for watch in [&mut pending_first, &mut pending_change, &mut one] {
        assert!(watch.next().await.unwrap().is_err());
        assert!(watch.next().await.is_none());
    }
    assert!(rt.watch_tasks(&thread, &owner).await.is_err());
    assert!(rt.wait_tasks(&thread, [&task], &owner).await.is_err());
    let mut other = rt.watch_tasks(&thread, &Author::user("pat")).await?;
    assert_eq!(other.next().await.unwrap()?, Vec::<TaskSnapshot>::new());
    // Restoring access reveals the original result without rerunning the task.
    allowed.store(true, Ordering::SeqCst);
    let mut reconnected = rt.watch_tasks(&thread, &owner).await?;
    assert_eq!(reconnected.next().await.unwrap()?, [result]);
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn watch_rechecks_file_access_on_memory() -> stonetread::Result<()> {
    support::within(
        "file revocation",
        Box::pin(revoked_file_access(MemoryStore::new())),
    )
    .await
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn watch_rechecks_file_access_on_mysql() -> stonetread::Result<()> {
    let Some(db) = TestDatabase::create("st_task_watch_files").await else {
        return Ok(());
    };
    timeout(
        Duration::from_secs(60),
        Box::pin(revoked_file_access(db.store())),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_pending_watch_does_not_keep_the_runtime_alive() -> stonetread::Result<()> {
    for shutdown in [true, false] {
        let rt = host(MemoryStore::new(), &ScriptedProvider::new()).await;
        let thread = ThreadId::generate();
        assert_eq!(
            rt.watch_tasks(&thread, &Author::new(""))
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidId
        );
        let mut watch = rt.watch_tasks(&thread, &Author::user("owner")).await?;
        assert_eq!(watch.next().await.unwrap()?, Vec::<TaskSnapshot>::new());
        assert!(
            timeout(Duration::from_millis(20), watch.next())
                .await
                .is_err()
        );
        if shutdown {
            rt.shutdown().await;
        }
        drop(rt);
        let closed = support::within("shutdown", watch.next()).await.unwrap();
        assert_eq!(closed.unwrap_err().code(), ErrorCode::ShutDown);
        assert!(watch.next().await.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn a_tombstone_hides_both_private_journals_and_public_messages() -> stonetread::Result<()> {
    use stonetread::Store;

    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("delegate_task", json!({"agent":"reader","task":"lookup"})),
                Reply::text("public"),
                Reply::text("private"),
            ],
        )
        .script("reader", [Reply::text("child")]);
    let rt = host(store.clone(), &model).await;
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let run = rt
        .run(RunRequest::new(&thread, "lead").message(Message::user("question").author(by.clone())))
        .await?;
    assert_eq!(
        support::within("foreground", run.wait()).await?.text(),
        "public"
    );
    let child = rt.subagent_runs(&thread).await?.remove(0).run;
    let child_handle = rt.run_handle(&child);
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &by,
            "one",
            "private request",
        ))
        .await?;
    let instance = RunId::from(support::within("task", task.wait()).await?.instance_id);
    let private = RunRef::new(ExecutionScope::standalone(&instance), instance);
    let private_handle = rt.run_handle(&private);
    for (handle, expected) in [(&child_handle, "child"), (&private_handle, "private")] {
        let journal = handle.messages().await?;
        assert_eq!(journal.last().unwrap().message.text(), expected);
    }
    let mut all = rt.watch_tasks(&thread, &by).await?;
    let mut single = rt.watch_task(&thread, task.id(), &by).await?;
    // Simulate a process stopping after the mark, before the first purge.
    store
        .delete_thread(&ExecutionScope::from(&thread), &|_| vec![])
        .await?;
    // No notification was delivered. The tombstone alone must be enough.
    for watch in [&mut all, &mut single] {
        assert!(matches!(watch.next().await, Some(Err(e)) if e.code()==ErrorCode::ThreadDeleted));
        assert!(watch.next().await.is_none());
    }
    assert_eq!(
        rt.stored_messages(&thread).await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    assert_eq!(
        rt.subagent_runs(&thread).await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    for handle in [&child_handle, &private_handle] {
        assert_eq!(
            handle.messages().await.unwrap_err().code(),
            ErrorCode::ThreadDeleted
        );
    }
    assert_eq!(
        child_handle.wait().await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    assert_eq!(
        rt.watch_tasks(&thread, &by).await.unwrap_err().code(),
        ErrorCode::ThreadDeleted
    );
    rt.delete_thread(&thread).await?;
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
