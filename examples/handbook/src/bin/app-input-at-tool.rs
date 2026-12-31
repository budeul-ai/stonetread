use serde_json::json;
use std::time::Duration;
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::tools;

#[derive(Clone)]
struct Hold {
    entered: std::sync::Arc<tokio::sync::Notify>,
    released: std::sync::Arc<tokio::sync::Notify>,
}

impl Hold {
    fn new() -> Self {
        Self {
            entered: Default::default(),
            released: Default::default(),
        }
    }

    async fn entered(&self) {
        self.entered.notified().await;
    }
    fn release(&self) {
        self.released.notify_one();
    }
}

/// 빌드가 끝나기를 기다린다.
#[tool]
async fn build(cx: &ToolContext) -> ToolResult<String> {
    let hold = cx.data::<Hold>();
    hold.entered.notify_one();
    hold.released.notified().await;
    Ok("빌드했다".into())
}

/// 정한 환경에 배포한다.
#[tool]
async fn deploy(env: String) -> ToolResult<String> {
    Ok(format!("{env}에 배포했다"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call(
            "ask_user",
            json!({"question": "스테이징부터 할까요?", "wait": false}),
        ) // 단계 1
        .then_call("build", json!({})) // 단계 2
        .then_call("deploy", json!({"env": "staging"})) // 단계 3
        .then_text("스테이징에 배포했습니다");
    let building = Hold::new(); // 테스트가 build()를 붙잡아 둔다

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(
            Agent::builder("deployer")
                .model("scripted")
                .tool(build)
                .tool(deploy)
                .tool(tools::ask_user())
                .build()?,
        )
        .data(building.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let run = runtime
        .run(
            RunRequest::new(&thread, "deployer")
                .message(Message::user("릴리스 준비해서 배포해 줘").author(me.clone())),
        )
        .await?;

    // 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
    building.entered().await;
    let question = runtime.snapshot(&thread).await?.pending_questions.remove(0);

    // 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
    let reader = runtime
        .answer(
            &thread,
            [Answer::reply(&question.id, json!("스테이징부터"))],
            &me,
        )
        .await?;
    assert_eq!(reader.run_id, run.run_id);
    building.release();

    // 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let seen = |i: usize| {
        provider.requests()[i]
            .messages()
            .iter()
            .any(|m| m.text().contains("스테이징부터"))
    };
    assert!(!seen(1) && seen(2));
    assert_eq!(runtime.snapshot(&thread).await?.pending_questions.len(), 0);
    provider.assert_done();

    runtime.shutdown().await;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}
