use stonetread::ErrorCode;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("회의를 마쳤습니다.").pause_after(0, pause.clone()));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(Agent::builder("writer").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::parse("ops-archive")?;
    let run = runtime
        .run(RunRequest::new(&thread, "writer").message(Message::user("회의를 마무리해 줘.")))
        .await?;
    pause.entered().await;
    runtime.archive_thread(&thread).await?;
    pause.release();
    assert_eq!(run.wait().await?.text(), "회의를 마쳤습니다.");
    let error = runtime
        .append(&thread, [Message::user("추가 안건")])
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadArchived);
    println!("{}", error.code());
    let mut watch = runtime.watch([&thread]).await?;
    runtime.delete_thread(&thread).await?;
    let update = watch.next().await.expect("삭제 알림")?;
    assert!(update.deleted && update.thread_id == thread);
    let error = runtime.snapshot(&thread).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
    println!("{}", error.code());
    runtime.shutdown().await;
    Ok(())
}
