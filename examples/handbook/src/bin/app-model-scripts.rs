use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
    let provider = ScriptedProvider::new()
        .script(
            "writer",
            [Reply::text("초안입니다: 내일 회의는 취소합니다.")],
        )
        .script("reviewer", [Reply::text("좋습니다. 그대로 보내도 됩니다.")]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(Agent::builder("writer").model("scripted:writer").build()?)
        .agent(
            Agent::builder("reviewer")
                .model("scripted:reviewer")
                .build()?,
        )
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
    let draft = runtime
        .run(
            RunRequest::new(&thread, "writer")
                .message(Message::user("회의 취소 공지를 써 줘").author(me.clone())),
        )
        .await?;
    let review = runtime
        .run(
            RunRequest::new(&thread, "reviewer")
                .requested_by(me.clone())
                .starts_after(&draft.run_id),
        )
        .await?;
    assert_eq!(
        draft.wait().await?.text(),
        "초안입니다: 내일 회의는 취소합니다."
    );
    assert_eq!(
        review.wait().await?.text(),
        "좋습니다. 그대로 보내도 됩니다."
    );

    // reviewer가 받은 요청에는 writer의 초안이 있다.
    assert!(
        provider.requests_for("reviewer")[0]
            .messages()
            .iter()
            .any(|m| m.text().contains("초안입니다"))
    );
    provider.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

    runtime.shutdown().await;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}
