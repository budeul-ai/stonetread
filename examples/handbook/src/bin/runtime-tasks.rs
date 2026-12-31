//! 두 질문을 나란히 처리하고, 공개한 최종 답을 세 번째 질문에서 확인한다.
use std::time::Duration;

use anyhow::ensure;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{Outcome, TaskStatus};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let thread = ThreadId::from("meeting");
    let owner = Author::user("sam");
    let pine = Message::user("소나무실 정원은?").author(&owner).id("pine");
    let maple = Message::user("단풍실 정원은?").author(&owner).id("maple");
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("기본 정원은 10명입니다.").pause_after(0, pause.clone()))
        .then_text("단풍실은 12명입니다.")
        .then_text("소나무실은 장비 자리를 빼면 8명입니다.")
        .then_text("9명은 단풍실에 들어갈 수 있습니다.");
    let agent = Agent::builder("office")
        .model("scripted")
        .collaboration(Collaboration::new())
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            max_concurrent_runs: 2,
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    rt.append(&thread, [Message::user("팀 회의 준비").author(&owner)])
        .await?;

    let inherit = TaskOptions::new().inherit_context(true);
    let a = rt
        .start_task(
            TaskRequest::for_message(&thread, "office", &owner, pine)
                .options(inherit.clone().publish_result(true)),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), pause.entered()).await?;
    let b = rt
        .start_task(TaskRequest::for_message(&thread, "office", &owner, maple).options(inherit))
        .await?;

    // B의 답은 검토 후 공유한다. 그동안 A에만 추가 지시를 보낸다.
    let review = tokio::time::timeout(Duration::from_secs(5), b.wait()).await??;
    ensure!(
        review.status == TaskStatus::Completed
            && review.result.as_deref() == Some("단풍실은 12명입니다.")
    );
    b.publish_result(&owner).await?;
    a.steer(&owner, "equipment", "장비 두 자리 제외").await?;
    pause.release();

    let question = Message::user("9명이 들어갈 수 있는 방은?")
        .author(&owner)
        .id("choose");
    let request = RunRequest::new(&thread, "office")
        .run_id("choose-room")
        .message(question)
        .wait_for([&a, &b]);
    let result = rt.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let tasks = rt.wait_tasks(&thread, [&a, &b], &owner).await?;
    assert_ne!(tasks[0].instance_id, tasks[1].instance_id);
    assert_eq!(
        [tasks[0].id.as_str(), tasks[1].id.as_str()],
        [a.id(), b.id()]
    );
    let a_runs = a.usage(&owner).await?.run_ids.len();
    let b_runs = b.usage(&owner).await?.run_ids.len();
    assert_eq!((a_runs, b_runs), (2, 1));
    let requests = model.requests();
    assert!(requests[0].messages()[0].text().contains("팀 회의 준비"));
    assert!(
        requests[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("장비 두 자리 제외"))
    );
    let history = requests[3].messages();
    // 모델 입력에만 원래 질문자를 표시한다. 공개 순서는 B, A다.
    let label = format!("(reply to [{}]) ", owner.id());
    for (message, task) in history[3..5].iter().zip(tasks.iter().rev()) {
        let answer = task.result.as_deref().expect("completed answer");
        assert_eq!(message.text().strip_prefix(&label), Some(answer));
    }
    assert!(
        !history
            .iter()
            .any(|m| m.text().contains("10명") || m.text().contains("장비 두 자리 제외"))
    );
    println!("Task A (소나무실) · Run {a_runs}개");
    println!("Task B (단풍실) · Run {b_runs}개");
    println!("대화 Run C · {}", result.text());
    let report = rt.thread_usage(&thread, &owner).await?;
    println!(
        "전체 · Task {}개, Run {}개",
        report.tasks.len(),
        report.runs.len()
    );
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
