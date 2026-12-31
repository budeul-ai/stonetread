use serde_json::json;
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ClientToolResult, Outcome};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("open_page", json!({"path": "/projects/spring"}))
        .then_text("봄 행사 프로젝트를 열었습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .build()
        .await?;
    let open_page = agui::Tool::builder("open_page")
        .description("앱의 프로젝트 화면을 엽니다")
        .parameters(json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}))
        .build();
    let thread = ThreadId::from("t-1");
    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("봄 행사 프로젝트 열어 줘").author("user:1"))
                .client_tools([open_page]),
        )
        .await?
        .wait()
        .await?;

    assert!(matches!(first.outcome, Outcome::Succeeded));
    let call = &first.client_tool_calls[0];
    assert_eq!(call.name, "open_page");
    let next = runtime
        .submit_tool_results(
            &thread,
            vec![ClientToolResult::new(
                &call.id,
                "프로젝트 화면을 열었습니다.",
            )],
        )
        .await?;
    let result = next[0].wait().await?;
    assert_eq!(result.text(), "봄 행사 프로젝트를 열었습니다.");
    println!("{}", result.text());
    provider.assert_done();
    runtime.shutdown().await;
    Ok(())
}
