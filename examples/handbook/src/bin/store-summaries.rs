use stonetread::Outcome;
use stonetread::RunSummaryQuery;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new()
        .then_text("예산 확정")
        .then_text("금요일 배포");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(writer)
        .build()
        .await?;
    for (thread, question) in [
        ("meeting-41", "예산 결정은?"),
        ("meeting-42", "배포 결정은?"),
    ] {
        let request = RunRequest::new(thread, "writer").message(Message::user(question));
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    let query = RunSummaryQuery::new()
        .agent("writer")
        .threads(["meeting-42"])
        .limit(5);
    let summaries = runtime.run_summaries(query).await?;
    assert_eq!(summaries.len(), 1);
    for item in summaries {
        println!("{} → {}", item.request, item.response);
    }
    runtime.shutdown().await;
    Ok(())
}

/// 회의록 정리가 중단돼도 최근 결정 목록에는 읽을 수 있는 회의만 표시한다.
#[tokio::test]
async fn latest_decision_skips_a_deleted_meeting_before_purge() -> stonetread::Result<()> {
    use stonetread::Store;

    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then_text("예산 확정")
        .then_text("초안 폐기");
    let runtime = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .agent(Agent::builder("writer").model("scripted").build()?)
        .build()
        .await?;
    let archived = ThreadId::from("meeting-41");
    let removed = ThreadId::from("meeting-42");
    for thread in [&archived, &removed] {
        let request =
            RunRequest::new(thread, "writer").message(Message::user("무엇을 결정했나요?"));
        assert_eq!(
            runtime.run(request).await?.wait().await?.outcome,
            Outcome::Succeeded
        );
    }
    let latest = RunSummaryQuery::new().agent("writer").limit(1);
    assert_eq!(
        runtime.run_summaries(latest.clone()).await?[0].response,
        "초안 폐기"
    );
    runtime.archive_thread(&archived).await?;
    // 실제 앱에서는 Runtime::delete_thread가 표시와 정리를 연이어 수행한다.
    // 여기서는 두 단계 사이에 프로세스가 종료된 상황을 만든다.
    store
        .delete_thread(&stonetread::ExecutionScope::from(&removed), &|_| vec![])
        .await?;
    let visible = runtime.run_summaries(latest.clone()).await?;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].scope.conversation_id(), Some(&archived));
    assert_eq!(visible[0].response, "예산 확정");
    runtime.delete_thread(&removed).await?;
    assert_eq!(runtime.run_summaries(latest).await?, visible);
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
