use stonetread::RunSummaryQuery;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Compaction, ContextPolicy, ModelSpec, SummaryPolicy};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let policy = ContextPolicy::new()
        .compaction(Compaction::auto().trigger_at(0.75).keep_recent(12))
        .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(500));
    let writer = Agent::builder("writer").model("scripted").build()?;
    let answer = "담당자는 지영입니다. ".repeat(60);
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(256))
        .then_text("첫 네 안건의 검토가 끝났습니다.")
        .then_text(&answer);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
        .context_policy(policy)
        .build()
        .await?;
    let thread = ThreadId::parse("meeting-42")?;
    let notes =
        (1..=15).map(|n| Message::user(format!("안건 {n} 검토를 마칩니다.")).author("user:editor"));
    runtime.append(&thread, notes).await?;
    let prompt = format!("{}배포 담당자는?", "배포 계획을 검토했습니다. ".repeat(20));
    let request = RunRequest::new(&thread, "writer").message(Message::user(prompt));
    let result = runtime.run(request).await?.wait().await?;
    assert_eq!(result.text(), answer);

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("첫 네 안건의 검토가 끝났습니다."))
    );
    assert_eq!(runtime.snapshot(&thread).await?.messages.len(), 17);
    let summaries = runtime
        .run_summaries(RunSummaryQuery::new().threads([&thread]))
        .await?;
    let summary = &summaries[0];
    assert!(summary.request.starts_with('…') && summary.request.ends_with("배포 담당자는?"));
    assert!(summary.response.ends_with('…'));
    println!(
        "모델 호출 {}회, 완료 요약에 보존한 요청 {}자 · 응답 {}자",
        requests.len(),
        summary.request.trim_start_matches('…').chars().count(),
        summary.response.trim_end_matches('…').chars().count()
    );
    runtime.shutdown().await;
    Ok(())
}
