//! 문서 색인 미리보기를 닫았다가 마지막으로 표시한 글자 뒤부터 이어 읽는다.
use anyhow::{Context, Result};
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{RunStatus, RunTextEvent};

#[tokio::main]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), preview()).await?
}

async fn preview() -> Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new().then_text("새 도서 목록").then(
        Reply::text("별자리 관측 안내서")
            .in_pieces(3)
            .pause_after(1, pause.clone()),
    );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(Agent::builder("indexer").model("scripted").build()?)
        .model_provider(model.clone())
        .build()
        .await?;
    let thread = ThreadId::from("library");
    let reader = Author::user("reader");
    let request = |text: &str| {
        RunRequest::new(&thread, "indexer")
            .requested_by(&reader)
            .message(Message::user(text))
    };
    let previous = rt.run(request("목록 제목은?")).await?;
    assert_eq!(previous.wait().await?.text(), "새 도서 목록");
    let run = rt.run(request("첫 책의 제목은?")).await?;
    pause.entered().await;

    // 같은 대화에 들어온 다른 사람의 글도 화면에 섞이지 않는다.
    rt.append(
        &thread,
        [Message::user("다음 목록 준비 중").author("user:editor")],
    )
    .await?;
    let mut first = rt
        .subscribe_run_text(&thread, &run.run_id, &reader, None)
        .await?;
    let (mut title, cursor) = loop {
        if let RunTextEvent::Delta { delta, cursor, .. } =
            first.next().await.context("첫 조각이 없습니다")??
        {
            break (delta, cursor);
        }
    };
    assert_eq!(title, "별자리");
    println!("첫 화면 · {title}");
    drop(first);
    pause.release();

    // 저장한 본문과 커서를 함께 복원한다. 모델에 입력을 다시 보내지 않는다.
    let mut rest = rt
        .subscribe_run_text(&thread, &run.run_id, &reader, Some(&cursor))
        .await?;
    let mut status = None;
    while let Some(item) = rest.next().await {
        match item? {
            RunTextEvent::Delta { delta, .. } => title.push_str(&delta),
            RunTextEvent::Finished { status: end } => status = Some(end),
            _ => {}
        }
    }
    assert_eq!(status, Some(RunStatus::Succeeded));
    assert_eq!(title, "별자리 관측 안내서");
    assert_eq!(model.requests().len(), 2);
    println!("복원된 제목 · {title}");
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
