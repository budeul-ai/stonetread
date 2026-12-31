//! 합성 관측 보고서를 로컬 모의 모델에 전달한다. 실행을 마친 다음 같은 저장소에
//! 다시 연결해 CSV와 PNG를 확인한다. 외부 계정이나 파일 서버는 필요 없다.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::ensure;
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::{Value, json};
use stonetread::files::{FileContext, FilePurpose, FileStore, FileWrite};
use stonetread::prelude::*;
use stonetread::{ChatOptions, Error, FileRef, OpenAiCompatible, Result, ToolOutput};

const QUESTION: &str = "월별 측정값을 CSV로 정리하고 추이 그래프도 보여 줘.";
const SUMMARY: &str = "1월부터 4월까지의 측정값을 정리했습니다.";
const ANSWER: &str = "측정값은 4월에 30으로 가장 높았습니다.";

/// 관측 보고서에 기록된 1~4월 측정값을 내보낸다.
#[tool(idempotent)]
async fn export(cx: &ToolContext, readings: Vec<u8>) -> ToolResult<ToolOutput> {
    // 이 표본의 그래프는 아래 PNG에 미리 그려 두었다.
    if readings != [12, 24, 18, 30] {
        return Err(ToolError::new("표본과 측정값이 다릅니다."));
    }
    let mut rows = String::from("month,value\r\n");
    for (month, value) in (1..).zip(readings) {
        rows.push_str(&format!("{month},{value}\r\n"));
    }
    let csv = cx
        .save_artifact("월별.csv", "text/csv", rows.into_bytes())
        .await?;
    let png = cx
        .save_artifact("추이.png", "image/png", PNG.to_vec())
        .await?;
    Ok(ToolOutput::new(SUMMARY).attachment(csv).attachment(png))
}

async fn report() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let routes = Router::new().route("/chat/completions", post(model));
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    let api = OpenAiCompatible::new("local", url, "fixture")?
        .max_retries(0)
        .chat_options(ChatOptions::new().json_model("analyst"))?;
    let agent = Agent::builder("analyst")
        .model("local:analyst")
        .tool(export)
        .build()?;

    let thread = ThreadId::generate();
    let owner = Author::user("observer");
    let pdf = FileRef::new(
        "observation",
        3,
        "관측.pdf",
        "application/pdf",
        PDF.len() as u64,
    )?;
    let files = Files {
        thread: thread.clone(),
        owner: owner.clone(),
        pdf: pdf.clone(),
        exports: Arc::default(),
    };
    let store = MemoryStore::new();
    let connect = || {
        Runtime::builder()
            .store(store.clone())
            .file_store(files.clone())
            .model_provider(api.clone())
            .agent(agent.clone())
            .build()
    };

    let runtime = connect().await?;
    let input = Message::user(QUESTION)
        .id("observation-42")
        .author(&owner)
        .attachment(pdf);
    let request = RunRequest::new(&thread, "analyst")
        .requested_by(&owner)
        .message(input);
    let result = runtime.run(request).await?.wait().await?;
    runtime.shutdown().await;
    drop(runtime);
    server.abort();
    let _ = server.await;
    ensure!(result.outcome == Outcome::Succeeded, "{:?}", result.outcome);
    ensure!(result.text() == ANSWER);
    let answer = result.attachments().collect::<Vec<_>>();
    ensure!(answer.len() == 2 && answer[0].name == "월별.csv" && answer[1].name == "추이.png");

    // 모델 서버가 꺼져 있어도 저장된 답변과 파일 판본을 그대로 읽는다.
    let viewer = connect().await?;
    let page = viewer.read_output_page(&thread, None, 100).await?;
    let history = viewer.stored_messages(&thread).await?;
    ensure!(page.messages.len() == 1 && page.messages[0].text == ANSWER);
    ensure!(page.messages[0].attachments().eq(answer.iter().copied()));
    let csv = viewer.read_file(&thread, &owner, answer[0]).await?;
    let png = viewer.read_file(&thread, &owner, answer[1]).await?;
    ensure!(
        csv == b"month,value\r\n1,12\r\n2,24\r\n3,18\r\n4,30\r\n" && png == PNG,
        "출력 파일 손상"
    );
    let guest = Author::user("visitor");
    ensure!(viewer.read_file(&thread, &guest, answer[0]).await.is_err());
    viewer.shutdown().await;

    let history: Vec<_> = history.iter().map(|row| &row.message).collect();
    ensure!(history[0].attachments().eq([&files.pdf]));
    let records = serde_json::to_string(&(&result.messages, history, &page))?;
    for private in [
        "base64,",
        "JVBERi0",
        "%PDF-",
        "month,value",
        "iVBORw0",
        "bW9udGgsdmFs",
    ] {
        ensure!(!records.contains(private), "원본이 실행 기록에 남았습니다.");
    }
    for bytes in [PDF, &csv, PNG] {
        ensure!(
            !records.contains(&serde_json::to_string(bytes)?),
            "파일 바이트가 기록됐습니다."
        );
    }
    println!("{}", result.text());
    for file in answer {
        println!("{} (v{}, {} bytes)", file.name, file.revision, file.size);
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    report().await
}

#[tokio::test]
async fn report_attachments_survive_reconnect() -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(15), report()).await?
}

// 작성자 표시, 질문, PDF를 순서대로 받고 도구 결과로는 요약만 받는다.
async fn model(Json(body): Json<Value>) -> Result<Json<Value>, StatusCode> {
    let bad = StatusCode::BAD_REQUEST;
    let last = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .ok_or(bad)?;
    let content = &last["content"];
    let (message, finish) = if last["role"] == "user" {
        let [author, question, pdf] = content.as_array().ok_or(bad)?.as_slice() else {
            return Err(bad);
        };
        let data = pdf["file"]["file_data"]
            .as_str()
            .and_then(|url| url.strip_prefix("data:application/pdf;base64,"))
            .ok_or(bad)?;
        if author != &json!({"type":"text", "text":"[user:observer] "})
            || question != &json!({"type":"text", "text":QUESTION})
            || pdf["type"] != "file"
            || pdf["file"]["filename"] != "관측.pdf"
            || data.len() != PDF.len().div_ceil(3) * 4
            || !data.starts_with("JVBERi0xLjQK")
            || !data.ends_with("JSVFT0YK")
            || body["tools"][0]["function"]["name"] != "export"
        {
            return Err(bad);
        }
        let call = json!({"id":"chart", "type":"function", "function":{
            "name":"export", "arguments":r#"{"readings":[12,24,18,30]}"#
        }});
        (
            json!({"role":"assistant", "content":null, "tool_calls":[call]}),
            "tool_calls",
        )
    } else if last["role"] == "tool" && content == SUMMARY {
        (json!({"role":"assistant", "content":ANSWER}), "stop")
    } else {
        return Err(bad);
    };
    Ok(Json(
        json!({"choices":[{"index":0, "message":message, "finish_reason":finish}]}),
    ))
}

// 이 앱은 소유자 한 명과 대화 하나에 저장소 하나를 할당한다.
#[derive(Clone)]
struct Files {
    thread: ThreadId,
    owner: Author,
    pdf: FileRef,
    exports: Arc<Mutex<HashMap<String, Export>>>,
}

struct Export {
    file: FileRef,
    bytes: Vec<u8>,
}

impl Files {
    fn check_owner(&self, cx: &FileContext) -> Result<()> {
        if cx.by != self.owner
            || cx.scope.conversation_id() != Some(&self.thread)
            || cx.agent.as_ref().is_some_and(|a| a.as_str() != "analyst")
            || (cx.purpose == FilePurpose::Save && cx.tool_call_id.is_none())
        {
            return Err(Error::invalid_argument("이 대화에 접근할 수 없습니다."));
        }
        Ok(())
    }

    fn with_file<T>(
        &self,
        cx: &FileContext,
        file: &FileRef,
        read: impl FnOnce(&[u8]) -> T,
    ) -> Result<T> {
        use FilePurpose::{Admit, Model, Publish, Read, Save};
        self.check_owner(cx)?;
        if file == &self.pdf && matches!(cx.purpose, Admit | Model | Read) {
            return Ok(read(PDF));
        }
        let exports = self.exports.lock().unwrap();
        if matches!(cx.purpose, Save | Publish | Read)
            && let Some(saved) = exports.values().find(|item| &item.file == file)
        {
            return Ok(read(&saved.bytes));
        }
        Err(Error::invalid_argument("이 판본을 사용할 수 없습니다."))
    }
}

impl FileStore for Files {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.with_file(cx, file, |_| ()) })
    }

    fn read<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move { self.with_file(cx, file, <[u8]>::to_vec) })
    }

    fn save<'a>(
        &'a self,
        cx: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        Box::pin(async move {
            self.check_owner(cx)?;
            let mut exports = self.exports.lock().unwrap();
            // 호출 키와 원본을 함께 저장한다. 같은 키로 다른 내용을 덮어쓸 수 없다.
            if let Some(item) = exports.get(write.key) {
                if item.file.name != write.name
                    || item.file.mime_type != write.mime_type
                    || item.bytes != write.bytes
                {
                    return Err(Error::invalid_argument("저장 키가 충돌했습니다."));
                }
                return Ok(item.file.clone());
            }
            let file = FileRef::new(
                format!("export-{}", exports.len()),
                1,
                write.name,
                write.mime_type,
                write.bytes.len() as u64,
            )?;
            exports.insert(
                write.key.into(),
                Export {
                    file: file.clone(),
                    bytes: write.bytes.into(),
                },
            );
            Ok(file)
        })
    }

    fn lookup<'a>(
        &'a self,
        cx: &'a FileContext,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<FileRef>>> {
        Box::pin(async move {
            self.check_owner(cx)?;
            let exports = self.exports.lock().unwrap();
            Ok(exports.get(key).map(|item| item.file.clone()))
        })
    }
}

// PDF 한 페이지와 같은 수치를 나타낸 88 × 40 픽셀 막대그래프.
const PDF: &[u8] = b"%PDF-1.4
1 0 obj
<< /Type /Catalog /Pages 2 0 R >>
endobj
2 0 obj
<< /Type /Pages /Kids [3 0 R] /Count 1 >>
endobj
3 0 obj
<< /Type /Page /Parent 2 0 R /MediaBox [0 0 280 80] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>
endobj
4 0 obj
<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>
endobj
5 0 obj
<< /Length 61 >>
stream
BT /F1 14 Tf 16 36 Td (Jan 12  Feb 24  Mar 18  Apr 30) Tj ET
endstream
endobj
xref
0 6
0000000000 65535 f\x20
0000000009 00000 n\x20
0000000058 00000 n\x20
0000000115 00000 n\x20
0000000240 00000 n\x20
0000000310 00000 n\x20
trailer
<< /Root 1 0 R /Size 6 >>
startxref
420
%%EOF
";

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\
    \x00\x00\x00\x58\x00\x00\x00\x28\x08\x00\x00\x00\x00\x5f\xdc\x62\
    \x29\x00\x00\x00\x3f\x49\x44\x41\x54\x78\xda\x63\xf8\x4f\x23\xc0\
    \x30\x6a\xf0\x90\x30\x58\x0e\x05\x8c\x1a\x3c\xbc\x0d\xc6\xaa\x61\
    \xd4\xe0\x51\x83\x31\x34\x10\x2b\x36\x6a\xf0\x70\x30\x98\x12\x43\
    \x46\x0d\x1e\x35\x78\xd4\xe0\x11\x62\xb0\x1c\x95\xc1\x68\x8b\x9e\
    \x3e\x06\x03\x00\x04\x9a\x62\xe0\x94\xe9\x6e\xcb\x00\x00\x00\x00\
    \x49\x45\x4e\x44\xae\x42\x60\x82";
