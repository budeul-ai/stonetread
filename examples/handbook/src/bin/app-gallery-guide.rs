//! 전시 카드의 사진과 인쇄용 설명서를 참고해 관람객에게 작품을 안내한다.
//! 같은 프로세스의 모의 HTTP 서버가 실제 소장품 조회 결과로 다음 응답을 만든다.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use stonetread::model::{
    ChatMessage, ModelError, ModelProvider, ModelRequest, ModelStream, ModelToolContext,
};
use stonetread::prelude::*;
use stonetread::{ChatContent, ChatOptions, OpenAiCompatible};
use stonetread::{Outcome, callbacks::BoxFuture};
use tokio::sync::Notify;

const ROUTE: &str = "gallery-east-wing";
const LABEL: &str = "물고기 무늬가 있는 분청사기 편병";
const WAIT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Gallery {
    requests: AtomicUsize,
    lookups: AtomicUsize,
    proposed: AtomicUsize,
    waiting: Notify,
    resume: Notify,
}

/// 번호로 작품의 공식 표기를 확인한다.
#[tool(idempotent)]
async fn find_piece(gallery: Data<Arc<Gallery>>, id: String) -> ToolResult<String> {
    gallery.lookups.fetch_add(1, Ordering::Relaxed);
    if id != "M-7" {
        return Err(ToolError::new("알 수 없는 소장품입니다."));
    }
    Ok(LABEL.to_owned())
}

struct GuideModel(OpenAiCompatible);
impl ModelProvider for GuideModel {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::new())
    }
    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        // 이 앱이 공개한 전시 카드 한 장과 인쇄물의 합성 표본이다.
        // 도구를 호출한 뒤에는 새 첨부를 넣지 않고 원래 입력과 조회 결과로 이어 간다.
        if let Some(ChatMessage::User {
            framework: None, ..
        }) = request.messages.last()
        {
            let content = ChatContent::new(request.messages.len() - 1)
                .text("전시 카드 M-7의 공식 명칭을 확인해 주세요.")
                .image_url("data:image/png;base64,iVBORw0KGgo=")
                .file_data("card.pdf", "data:application/pdf;base64,JVBERi0xLjQK");
            self.0.stream_with_content(request, context, content)
        } else {
            self.0.stream_with_tools(request, context)
        }
    }
}

fn stream(data: String) -> Response {
    ([("content-type", "text/event-stream")], data).into_response()
}

async fn exhibit(
    State(app): State<Arc<Gallery>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    app.requests.fetch_add(1, Ordering::Relaxed);
    if headers.get("x-exhibit").and_then(|v| v.to_str().ok()) != Some(ROUTE) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let model = body["model"].as_str().unwrap_or_default();
    match model {
        "unavailable" => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error":{"message":ROUTE}})),
            )
                .into_response();
        }
        "paused" => {
            app.waiting.notify_one();
            app.resume.notified().await;
            return StatusCode::NO_CONTENT.into_response();
        }
        _ => {}
    }
    let sse = model != "print";
    if body["stream"] != sse || body["tools"][0]["function"]["name"] != "find_piece" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let rows = body["messages"].as_array().expect("메시지 목록");
    let last = rows.last().expect("마지막 메시지");
    let usage = json!({"prompt_tokens":10,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":2}});
    let (message, finish) = if last["role"] == "user" {
        let parts = &last["content"];
        if parts[1]["type"] != "image_url" || parts[2]["file"]["filename"] != "card.pdf" {
            return StatusCode::BAD_REQUEST.into_response();
        }
        app.proposed.fetch_add(1, Ordering::Relaxed);
        let call = json!({"id":"attribution","type":"function","function":{"name":"find_piece","arguments":r#"{"id":"M-7"}"#}});
        (
            json!({"role":"assistant","content":null,"tool_calls":[call]}),
            "tool_calls",
        )
    } else {
        // 실행기에 기록된 호출 ID와 결과를 대조한다.
        let call = rows
            .iter()
            .rev()
            .find(|m| m["role"] == "assistant")
            .map(|m| &m["tool_calls"][0])
            .expect("앞선 호출");
        if last["role"] != "tool"
            || !call["id"].is_string()
            || last["tool_call_id"] != call["id"]
            || call["function"]["name"] != "find_piece"
            || last["content"] != LABEL
            || rows.iter().any(|row| row["content"].is_array())
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let label = last["content"].as_str().expect("작품명");
        (
            json!({"role":"assistant","content":format!("{label}입니다.")}),
            "stop",
        )
    };
    if !sse {
        let mut response = Json(
            json!({"choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":usage}),
        )
        .into_response();
        // 인쇄용 서버는 JSON을 완성해 보내면서도 형식 헤더를 생략한다.
        response
            .headers_mut()
            .remove(axum::http::header::CONTENT_TYPE);
        return response;
    }
    let mut data = String::new();
    if finish == "tool_calls" {
        for piece in [
            json!({"index":0,"id":"attribution","function":{"name":"find_piece","arguments":"{\"id\":"}}),
            json!({"index":0,"function":{"arguments":"\"M-7\"}"}}),
        ] {
            data.push_str(&format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":{"tool_calls":[piece]}}]})
            ));
        }
    } else {
        data.push_str(&format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"content":message["content"]}}]})
        ));
    }
    if model != "cut" {
        data.push_str(&format!(
            "data: {}\n\n",
            json!({"choices":[{"finish_reason":finish}]})
        ));
        data.push_str(&format!(
            "data: {}\n\n",
            json!({"choices":[],"usage":usage})
        ));
        // 마지막 빈 사용량 필드가 앞에서 받은 실제 사용량을 덮지 않아야 한다.
        data.push_str("data: {\"choices\":[],\"usage\":{}}\n\n");
    }
    data.push_str("data: [DONE]\n\n");
    stream(data)
}

async fn visit(model: &str) -> Result<()> {
    let gallery = Arc::new(Gallery::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let routes = Router::new()
        .route("/chat/completions", post(exhibit))
        .with_state(gallery.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    let options = ChatOptions::new()
        .header("x-exhibit", ROUTE)?
        .json_model("print")
        .max_request_bytes(64 * 1024)
        .max_json_bytes(16 * 1024)
        .max_stream_bytes(32 * 1024)
        .read_timeout(Duration::from_secs(8))
        .json_timeout(Duration::from_secs(10));
    let api = OpenAiCompatible::new("museum", url, "fixture")?.chat_options(options)?;
    let guide = Agent::builder("guide")
        .model(format!("museum:{model}"))
        .tool(find_piece)
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .data(gallery.clone())
        .model_provider(GuideModel(api))
        .agent(guide)
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(12)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "guide").message(Message::user("M-7을 소개해 줘."));
    let run = rt.run(request).await?;
    if model == "paused" {
        gallery.waiting.notified().await;
        run.cancel().await?;
    }
    let result = run.wait().await?;
    gallery.resume.notify_one();
    let history = rt.stored_messages(&thread).await?;
    rt.shutdown().await;
    server.abort();
    let requests = gallery.requests.load(Ordering::Relaxed);
    let lookups = gallery.lookups.load(Ordering::Relaxed);
    ensure!(
        gallery.proposed.load(Ordering::Relaxed)
            == usize::from(matches!(model, "live" | "print" | "cut"))
    );
    ensure!(!format!("{result:?}{history:?}").contains(ROUTE));
    ensure!(!format!("{history:?}").contains("base64,"));
    match model {
        "live" | "print" => {
            ensure!(
                result.outcome == Outcome::Succeeded && result.text() == format!("{LABEL}입니다.")
            );
            ensure!((requests, lookups) == (2, 1));
            ensure!(result.usage.cache_read() == Some(4));
            ensure!((result.usage.input_tokens, result.usage.output_tokens) == (20, 6));
            println!("{model} · {} (소장품 조회 {lookups}회)", result.text());
        }
        "paused" => {
            ensure!(result.outcome == Outcome::Cancelled && (requests, lookups) == (1, 0));
            println!("요청을 취소했습니다.");
        }
        _ => {
            ensure!(matches!(result.outcome, Outcome::Failed(_)) && (requests, lookups) == (1, 0));
            println!("{model} · 조회나 재전송 없이 오류를 처리했습니다.");
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    for model in ["live", "print", "cut", "unavailable", "paused"] {
        tokio::time::timeout(WAIT, visit(model)).await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn both_modes_run_the_tool_and_account_for_both_turns() -> Result<()> {
        for model in ["live", "print"] {
            tokio::time::timeout(WAIT, visit(model)).await??;
        }
        Ok(())
    }
    #[tokio::test]
    async fn no_tool_or_retry_on_truncated_stream_or_http_error() -> Result<()> {
        for model in ["cut", "unavailable"] {
            tokio::time::timeout(WAIT, visit(model)).await??;
        }
        Ok(())
    }
    #[tokio::test]
    async fn stopping_a_request_cancels_the_agent_loop() -> Result<()> {
        tokio::time::timeout(WAIT, visit("paused")).await?
    }
}
