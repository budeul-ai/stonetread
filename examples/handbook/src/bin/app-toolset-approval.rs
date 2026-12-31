use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};
use stonetread::{ErrorCode, Outcome};

async fn toolset_tool_waits_for_approval() -> Result<(), Box<dyn std::error::Error>> {
    // gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
    let notion = ScriptedToolset::new("notion")
        .tool("create_page", "Notion에 페이지를 만든다")
        .returns("create_page", json!({"url": "https://notion.example/p/1"}))
        .account("jiyoung@example.com")
        .account_owner(Author::user("jiyoung"));
    let provider = ScriptedProvider::new()
        .then_call("notion__create_page", json!({"title": "11월 15일 회의록"}))
        .then_text("페이지를 만들었습니다");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(
            Agent::builder("notes")
                .model("scripted")
                .toolset(notion.clone())
                .build()?,
        )
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();

    // 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
    let run = runtime
        .run(
            RunRequest::new(&thread, "notes")
                .message(Message::user("회의록을 Notion에 올려 줘").author("user:minsu")),
        )
        .await?;
    let result = run.wait().await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };
    assert_eq!(asks[0].toolset.as_deref(), Some("notion"));
    assert_eq!(notion.calls().len(), 0);

    // 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
    let refused = runtime
        .answer(
            &thread,
            [Answer::approve(&asks[0].id)],
            &Author::user("minsu"),
        )
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(notion.calls().len(), 0);

    // 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
    let resumed = runtime
        .answer(
            &thread,
            [Answer::approve(&asks[0].id)],
            &Author::user("jiyoung"),
        )
        .await?;
    let result = resumed.wait().await?;
    assert_eq!(result.text(), "페이지를 만들었습니다");
    assert_eq!(notion.calls().len(), 1);
    provider.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

    runtime.shutdown().await;
    Ok(())
}

async fn model_reads_a_skill() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_text("회의록을 정리했습니다");
    let skill = Skill::builder("meeting-notes")
        .description("회의록을 쓰는 방법")
        .body("결정, 할 일, 다음 회의 셋으로 나눠 쓴다.")
        .build();
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(
            Agent::builder("notes")
                .model("scripted")
                .skill(skill)
                .build()?,
        )
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;

    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "notes")
                .message(Message::user("방금 회의 정리해 줘").author("user:minsu")),
        )
        .await?
        .wait()
        .await?;

    // 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
    let requests = provider.requests();
    assert!(requests[0].instructions().contains("meeting-notes"));
    assert!(!requests[0].instructions().contains("다음 회의 셋으로"));
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("다음 회의 셋으로"))
    );
    provider.assert_done();

    runtime.shutdown().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toolset_tool_waits_for_approval().await?;
    model_reads_a_skill().await?;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}
