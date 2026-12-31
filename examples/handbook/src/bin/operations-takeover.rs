use anyhow::{Context, ensure};
use std::{env, process, time::Duration};
use stonetread::agui::Event;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{Outcome, Subscribe, store::MysqlStore};

async fn worker(name: &str, model: ScriptedProvider) -> anyhow::Result<Runtime> {
    let url =
        env::var("STONETREAD_HANDBOOK_MYSQL_URL").context("예제 전용 MySQL URL을 설정하세요.")?;
    let store = MysqlStore::connect(&url).await?;
    store.migrate().await?;
    Ok(Runtime::builder()
        .store(store)
        .worker(stonetread::WorkerSettings {
            name: name.to_owned(),
            lease_duration: Duration::from_secs(3),
            flush_interval: Duration::from_millis(50),
            ..stonetread::WorkerSettings::default()
        })
        .agent(Agent::builder("writer").model("scripted").build()?)
        .model_provider(model)
        .build()
        .await?)
}

async fn first_pod(thread: &ThreadId) -> anyhow::Result<()> {
    let model = ScriptedProvider::new().then(
        Reply::text("작성 중인 첫 번째 초안")
            .in_pieces(2)
            .pause_after(1, Pause::new()),
    );
    let runtime = worker("handbook-first", model).await?;
    let mut events = runtime.subscribe(thread, Subscribe::beginning()).await?;
    runtime
        .run(
            RunRequest::new(thread, "writer")
                .run_id("minutes")
                .message(Message::user("배포 회의를 정리해 줘.")),
        )
        .await?;
    while let Some(frame) = events.next().await {
        if matches!(frame?.event()?, Some(Event::TextMessageContent(_))) {
            // 이 자식 프로세스만 shutdown 없이 종료해 pod의 갑작스러운 소실을 재현한다.
            process::exit(0);
        }
    }
    anyhow::bail!("첫 글 조각을 기록하기 전에 구독이 끝났습니다.")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Some(thread) = env::args().nth(1) {
        tokio::time::timeout(
            Duration::from_secs(30),
            first_pod(&ThreadId::parse(thread)?),
        )
        .await??;
        return Ok(());
    }
    let thread = ThreadId::generate();
    let status = process::Command::new(env::current_exe()?)
        .arg(thread.as_str())
        .status()?;
    ensure!(
        status.success(),
        "첫 번째 워커가 예제를 준비하지 못했습니다."
    );
    let model = ScriptedProvider::new().then_text("두 번째 워커가 회의록을 마쳤습니다.");
    let runtime = worker("handbook-second", model.clone()).await?;
    let run = runtime.run_handle(&RunRef::new(&thread, "minutes")).await?;
    let result = tokio::time::timeout(Duration::from_secs(40), run.wait()).await??;
    ensure!(
        result.outcome == Outcome::Succeeded,
        "인계 실패: {:?}",
        result.outcome
    );
    let stored = runtime.stored_messages(&thread).await?;
    ensure!(
        stored.iter().any(|m| m.incomplete && m.text() == "작성"),
        "첫 번째 워커의 부분 응답"
    );
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
