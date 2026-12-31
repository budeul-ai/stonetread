use std::time::Duration;
use stonetread::RunStatus;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let answering = Pause::new();
    let provider = ScriptedProvider::new()
        // 첫 답은 글 조각 하나를 낸 뒤 멈춘다. 테스트가 풀 때까지 모델은 답을 쓰는 중이다.
        .then(
            Reply::text("지난주 회의록은 셋입니다.")
                .in_pieces(4)
                .pause_after(1, answering.clone()),
        )
        .then_text("작년 것도 찾아 두겠습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();

    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("지난주 회의록 찾아 줘").author("user:1")),
        )
        .await?;
    answering.entered().await; // 모델이 첫 답을 쓰는 중이다

    // 그사이에 같은 사람이 더 쓴다. 도는 run은 마지막 답을 쓰는 중이라 읽을 다음 단계가 없다. 새 run이 줄에 선다.
    let more = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("작년 것도").author("user:1")),
        )
        .await?;
    assert_eq!(more.status, RunStatus::Queued);
    answering.release();

    assert_eq!(first.wait().await?.text(), "지난주 회의록은 셋입니다.");
    assert_eq!(more.wait().await?.text(), "작년 것도 찾아 두겠습니다.");
    assert!(
        provider.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("작년 것도"))
    );
    provider.assert_done();

    runtime.shutdown().await;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}
