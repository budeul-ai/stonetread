//! 한 줄에 들어갈 글자 수로 도판 설명을 조판한다. 워커가 바뀌어도 확정된 교정지는 한 장이다.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use stonetread::ClockOffset;
use stonetread::jobs::{JobContext, JobError, JobResult, JobState, Jobs, MemoryJobs, job};
use tokio::sync::Notify;

#[derive(Serialize, Deserialize)]
struct Caption {
    text: String,
    width: usize,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Sheet {
    pub reference: String,
    pub lines: Vec<String>,
    attempt: u16,
}

#[derive(Default)]
struct Tray {
    composing: Notify,
    ready: Notify,
    sheets: Mutex<BTreeMap<String, Sheet>>,
}

#[job(name = "compose", attempts = 2, timeout_ms = 30000)]
async fn compose(cx: JobContext, caption: Caption) -> JobResult {
    // 이 예제의 모든 글자는 한 칸짜리 한글이나 공백이다.
    let mut lines = vec![String::new()];
    for word in caption.text.split_whitespace() {
        if word.chars().count() > caption.width {
            return Err(JobError::stop("column_too_narrow"));
        }
        let line = lines.last_mut().ok_or(JobError::stop("no_line"))?;
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > caption.width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    cx.emit(
        "place-on-tray",
        Sheet {
            reference: "seabirds-p08-r1".into(),
            lines,
            attempt: cx.attempt(),
        },
    )?;
    if cx.attempt() == 1 {
        // 후속 작업을 등록한 직후 첫 워커가 사라지는 상황을 재현한다.
        cx.data::<Arc<Tray>>()?.composing.notify_one();
        std::future::pending::<()>().await;
    }
    Ok(())
}

#[job]
async fn shelve(cx: JobContext, sheet: Sheet) -> JobResult {
    let tray = cx.data::<Arc<Tray>>()?;
    // 같은 시도를 다시 실행해도 외부 저장 대상에 같은 작업 키로 기록한다.
    tray.sheets
        .lock()
        .map_err(|_| JobError::stop("tray_unavailable"))?
        .entry(cx.id().to_owned())
        .or_insert(sheet);
    tray.ready.notify_one();
    Ok(())
}

pub(super) async fn reflow() -> anyhow::Result<Sheet> {
    let clock = ClockOffset::new();
    let store = MemoryJobs::with_clock(clock.clone());
    let tray = Arc::new(Tray::default());
    let worker = || {
        Jobs::new()
            .queue("typesetting")
            .data(tray.clone())
            .on(compose)
            .on(shelve)
            .poll_interval(Duration::from_millis(20))
    };
    let caption = |width| Caption {
        text: "비 갠 아침 바위 위의 바다오리".into(),
        width,
    };
    let key = "seabirds-p08-r1";
    let first = worker().start(store.clone()).await?;
    let ids = first.emit(key, caption(9)).await?;
    tray.composing.notified().await;
    ensure!(
        first
            .status(&ids[0])
            .await?
            .context("조판 접수 누락")?
            .state
            == JobState::Running
    );
    drop(first); // 마지막 핸들을 놓아 진행 중인 워커를 중단한다.
    clock.advance(Duration::from_secs(90));

    let replacement = worker().start(store).await?;
    ensure!(replacement.emit(key, caption(9)).await? == ids);
    ensure!(replacement.emit(key, caption(6)).await.is_err());
    let done = replacement.wait(&ids[0]).await?;
    ensure!((done.state, done.attempt) == (JobState::Completed, 2));
    tray.ready.notified().await;
    ensure!(replacement.emit(key, caption(9)).await? == ids);
    replacement.shutdown().await;
    let mut sheets = tray.sheets.lock().expect("교정지 보관함");
    ensure!(sheets.len() == 1);
    let (_, sheet) = sheets.pop_first().context("교정지가 없습니다")?;
    ensure!(sheet.attempt == 2 && sheet.lines.len() == 2);
    ensure!(sheet.lines.join(" ") == caption(9).text);
    Ok(sheet)
}
