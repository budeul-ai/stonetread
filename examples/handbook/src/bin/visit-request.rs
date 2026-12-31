//! 도서관 열람 신청에 도착한 두 입력의 실행 기록을 각각 확인한다.
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{
    ContextAddition, ContextError, Instruction, RunStart, RunStatus, TaskStatus,
    callbacks::context_source_fn,
    task::{TaskEvent, TaskInputKey, TaskInputStatus},
};

// 안내 문구는 실행을 시작할 때 서버가 확인한 열람실 업무에만 제공한다.
async fn room_context(start: &RunStart) -> Result<ContextAddition, ContextError> {
    if start.requested_by() != Some(&Author::user("reader"))
        || !start
            .team()
            .is_some_and(|link| link.thread.as_str() == "library" && link.task == link.root)
    {
        return Err(ContextError::new("이 열람 신청을 확인할 수 없습니다."));
    }
    Ok(ContextAddition::new().instructions([Instruction::new(
        "library",
        "자료가 도착해도 방문 시간을 받기 전에는 안내를 보류하세요.",
    )]))
}

async fn waiting(task: &TaskHandle) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        while task.snapshot().await?.status != TaskStatus::Waiting {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, stonetread::Error>(())
    })
    .await??;
    Ok(())
}

async fn reading_room() -> Result<()> {
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"any","timeout_ms":60_000}),
        )
    };
    let model = ScriptedProvider::new().script(
        "desk",
        [
            wait(),
            wait(),
            Reply::text("내일 오전에 열람실을 이용할 수 있습니다."),
        ],
    );
    let desk = Agent::builder("desk")
        .model("scripted:desk")
        .context_source(context_source_fn(room_context))
        .collaboration(Collaboration::new())
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(desk)
        .model_provider(model.clone())
        .build()
        .await?;
    let visitor = Author::user("reader");
    let task = rt
        .start_task(TaskRequest::new(
            &ThreadId::from("library"),
            "desk",
            &visitor,
            "visit-14",
            "자료 도착과 방문 희망 시간을 기다려 열람 시간을 안내해 주세요.",
        ))
        .await?;
    waiting(&task).await?;
    task.deliver_event(&visitor, TaskEvent::new("shelf", "arrival", "copy-3")?)
        .await?;
    waiting(&task).await?;
    task.steer(&visitor, "visit-time", "내일 오전에 방문하려 합니다.")
        .await?;
    ensure!(task.wait().await?.status == TaskStatus::Completed);

    // 같은 신청에 속한 입력이라도 답변이 생긴 실행은 서로 다르다.
    let arrival = task
        .input_observation(&visitor, TaskInputKey::event("shelf", "arrival"))
        .await?
        .context("도착 기록 누락")?;
    let visit = task
        .input_observation(&visitor, TaskInputKey::steer("visit-time"))
        .await?
        .context("방문 시간 기록 누락")?;
    ensure!(arrival.receipt.status == TaskInputStatus::Scheduled);
    ensure!(arrival.receipt.run_id != visit.receipt.run_id);
    ensure!(!arrival.has_output);
    ensure!(visit.run_status == Some(RunStatus::Succeeded) && visit.has_output);
    println!("자료 도착 알림을 받은 실행은 대기를 이어 갔습니다.");
    println!("방문 시간을 받은 실행에는 완전한 답변이 남았습니다.");
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    reading_room().await
}

#[cfg(test)]
#[tokio::test]
async fn the_second_answer_never_counts_for_the_first_input() -> Result<()> {
    reading_room().await
}

#[cfg(test)]
#[tokio::test]
async fn a_matching_name_without_a_task_cannot_open_the_desk() {
    let start = RunStart::new(
        stonetread::ExecutionScope::from("library"),
        RunId::generate(),
        AgentKey::from("desk"),
        Some(Author::user("reader")),
        1,
    );
    assert!(start.team().is_none());
    assert!(room_context(&start).await.is_err());
}
