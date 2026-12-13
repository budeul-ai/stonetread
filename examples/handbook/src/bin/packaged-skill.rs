use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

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
    let answer = Answer::approve(&question.id).remember(Remember::Thread);
    let resumed = runtime
        .answer_run(&run.run_ref(), [answer], &Author::user("lee"))
        .await?;
    let result = resumed.wait().await?;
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
