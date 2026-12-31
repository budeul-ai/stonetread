use anyhow::Context;
use serde_json::json;
use stonetread::ToolCallStatus;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, Remember, ToolEffect};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let package = directory.path().join("meeting-notes");
    std::fs::create_dir_all(package.join("references"))?;
    std::fs::write(
        package.join("SKILL.md"),
        "---\nname: meeting-notes\ndescription: 회의록 작성 방법\n---\n회의록에 references/format.md 양식을 사용한다.\n",
    )?;
    std::fs::write(
        package.join("references/format.md"),
        "## 결정 사항\n## 담당자와 기한\n",
    )?;

    let skill = Skill::from_dir(&package)?
        .approval(Approval::new().remember_by_name())
        .pin_content();
    let agent = Agent::builder("office")
        .model("scripted")
        .skill(skill)
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_call(
            "read_skill_file",
            json!({"name": "meeting-notes", "path": "references/format.md"}),
        )
        .then_text("회의록 양식을 읽었습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .build()
        .await?;
    let run = runtime
        .run(
            RunRequest::new("office-chat", "office")
                .message(Message::user("회의록 양식을 찾아 주세요.").author("user:lee")),
        )
        .await?;
    let Outcome::Interrupted(questions) = run.wait().await?.outcome else {
        anyhow::bail!("Skill 읽기 승인이 필요합니다.");
    };
    let [question] = questions.as_slice() else {
        anyhow::bail!("하나의 승인 질문이 필요합니다.");
    };
    assert_eq!(question.tool.as_deref(), Some("read_skill"));
    // 읽는 동작이어도 소유자가 허용하기 전에는 내용을 열 수 없다.
    let id = question.tool_call_id.as_ref().context("호출 ID 누락")?;
    let pending = run.tool_call(id).await?.context("호출 기록 누락")?;
    assert_eq!(pending.effect, ToolEffect::ReadOnly);
    assert_eq!(pending.status, ToolCallStatus::AwaitingApproval);
    assert!(pending.result_seq.is_none());
    let answer = Answer::approve(&question.id).remember(Remember::Thread);
    let resumed = run.answer([answer], &Author::user("lee")).await?;
    let result = resumed.wait().await?;
    let recorded = run.tool_call(id).await?.context("승인한 원 호출 누락")?;
    assert_eq!(recorded.effect, ToolEffect::ReadOnly);
    assert_eq!(recorded.status, ToolCallStatus::Succeeded);
    assert_eq!(recorded.run, pending.run);
    assert!(recorded.result_seq.is_some());
    let requests = model.requests();
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("references/format.md"))
    );
    assert!(
        requests[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("## 담당자와 기한"))
    );
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
