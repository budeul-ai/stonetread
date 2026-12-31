use stonetread::RunSummaryQuery;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Compaction, ContextPolicy, ModelSpec, Outcome, SummaryPolicy};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let agent_policy = ContextPolicy::new()
        .compaction(Compaction::Off)
        .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(300));
    let writer = Agent::builder("writer")
        .model("scripted")
        .context_policy(agent_policy)
        .build()?;
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(256))
        .then_text("배포합니다. ".repeat(60));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::auto().keep_recent(2))
                .run_summary(SummaryPolicy::Off),
        )
        .agent(writer)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let notes =
        (1..=8).map(|n| Message::user(format!("안건 {n}: {}", "검토를 마쳤습니다. ".repeat(10))));
    runtime.append(&thread, notes).await?;
    let request = RunRequest::new(&thread, "writer")
        .message(Message::user("다음 배포를 준비합니다. ".repeat(25)));
    let result = runtime.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    model.assert_done(); // 긴 이력에도 모델은 답변 한 번만 생성했다.
    let rows = runtime
        .run_summaries(RunSummaryQuery::new().threads([&thread]))
        .await?;
    let summary = &rows[0];
    assert_eq!(
        summary.request.strip_prefix('…').unwrap().chars().count(),
        200
    );
    assert_eq!(
        summary.response.strip_suffix('…').unwrap().chars().count(),
        300
    );
    println!("압축 호출 0회, 요청 200자 · 응답 300자 보존");
    runtime.shutdown().await;
    Ok(())
}
