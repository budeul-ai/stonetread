use serde_json::json;
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};

struct Documents(std::collections::BTreeMap<ThreadId, Vec<String>>);

/// 이 대화의 회의록 제목을 검색한다.
#[tool(name = "search", idempotent)]
async fn search_minutes(
    cx: &ToolContext,
    /// 제목에 포함할 검색어
    query: String,
    /// 최대 검색 개수
    #[arg(default = 5, min = 1, max = 100)]
    limit: usize,
) -> ToolResult<String> {
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("대화가 필요합니다."))?;
    let titles = cx
        .data::<Documents>()
        .0
        .get(thread)
        .ok_or_else(|| ToolError::new("자료가 없습니다."))?;
    Ok(titles
        .iter()
        .filter(|title| title.contains(&query))
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n"))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::call("search", json!({"query":"회의록"})).pause_after(0, pause.clone()))
        .then_text("지영 님, PDF를 찾았습니다.")
        .then_text("민수 님, 작년 자료를 찾았습니다.");
    let thread = ThreadId::generate();
    let documents = Documents([(thread.clone(), vec!["주간 회의록.pdf".into()])].into());
    let runtime = Runtime::builder()
        .data(documents)
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("search")
                .model("scripted")
                .tool(search_minutes)
                .build()?,
        )
        .build()
        .await?;
    let request = |user: &str, text: &str| {
        RunRequest::new(&thread, "search").message(Message::user(text).author(Author::user(user)))
    };
    let first = runtime.run(request("jiyoung", "회의록을 찾아 줘")).await?;
    pause.entered().await;
    let more = runtime.run(request("jiyoung", "PDF만")).await?;
    let waiting = runtime.run(request("minsu", "작년 것도")).await?;
    let again = runtime.run(request("minsu", "11월은 빼고")).await?;
    assert_eq!(waiting.run_id, again.run_id);
    assert_ne!(more.run_id, waiting.run_id);
    pause.release();

    assert_eq!(first.wait().await?.text(), more.wait().await?.text());
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("PDF만"))
    );
    println!("{}", waiting.wait().await?.text());
    let stopping = Pause::new();
    model.queue(Reply::text("추가 검색 중").pause_after(0, stopping.clone()));
    let running = runtime.run(request("jiyoung", "추가로 찾아 줘")).await?;
    stopping.entered().await;
    let queued = runtime.run(request("minsu", "내 요청도")).await?;
    runtime.cancel_thread(&thread).await?;
    stopping.release();
    assert_eq!(running.wait().await?.outcome, Outcome::Cancelled);
    assert_eq!(queued.wait().await?.outcome, Outcome::Cancelled);
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
