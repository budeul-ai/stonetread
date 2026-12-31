use stonetread::dispatch::{DispatchPlan, DispatchStatus, StepStatus};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("금요일 배포로 결정했습니다.")
        .then_text("금요일에 배포합니다.");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("search").model("scripted").build()?)
        .agent(Agent::builder("summary").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::from("minutes");
    let plan = DispatchPlan::start("search").then_on_success("summary");
    let msg = Message::user("회의록을 요약해 줘")
        .id("m1")
        .author(Author::user("sam"));
    let job = rt.dispatch(&thread, msg.clone(), plan.clone()).await?;
    let state = job.wait().await?;
    assert_eq!(state.status, DispatchStatus::Succeeded);
    if let Some(answer) = &state.final_message {
        println!("{}", answer.text());
    }

    // 응답을 잃어버려 같은 입력을 보내도 새 Run이 생기지 않는다.
    let replay = rt.dispatch(&thread, msg, plan).await?;
    assert!(replay.replayed);
    assert_eq!(
        rt.dispatch_handle(&thread, "m1").await?.snapshot().await?,
        state
    );

    // 검색이 실패하면 요약 모델은 호출되지 않는다.
    let failed = rt
        .dispatch(
            &thread,
            Message::user("다시 검색해 줘")
                .id("m2")
                .author(Author::user("sam")),
            DispatchPlan::start("unknown").then_on_success("summary"),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(failed.status, DispatchStatus::Failed);
    assert_eq!(failed.steps[1].status, StepStatus::Skipped);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
