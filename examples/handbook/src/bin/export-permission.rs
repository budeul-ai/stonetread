use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, PendingQuestion, Remember};

fn export_gate(args: &ExportListArgs, _cx: &ToolContext) -> PermissionDecision {
    match args.category.as_str() {
        "public" => PermissionDecision::Open,
        "team" => {
            PermissionDecision::approval("팀 업무 목록을 공유할까요?").remember("export.team")
        }
        _ => PermissionDecision::deny("공개 또는 팀 목록만 내보낼 수 있습니다."),
    }
}

/// 업무 목록을 텍스트로 내보낸다.
#[tool(gate = export_gate)]
async fn export_list(category: String) -> ToolResult<String> {
    Ok(if category == "public" {
        "공개 일정"
    } else {
        "팀 검토 일정"
    }
    .to_owned())
}

async fn may_answer(q: PendingQuestion, answer: Answer, by: Author) -> bool {
    answer.remember != Some(Remember::Always)
        && (!q.gates_call || q.account_owner.as_ref().or(q.requested_by.as_ref()) == Some(&by))
}

async fn request(runtime: &Runtime, thread: &str, by: &Author) -> stonetread::Result<RunHandle> {
    runtime
        .run(
            RunRequest::new(thread, "office")
                .requested_by(by.clone())
                .message(Message::user("팀 목록을 보여 주세요.").author(by.clone())),
        )
        .await
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let team = json!({"category": "team"});
    let model = ScriptedProvider::new()
        .then_call("export_list", team.clone())
        .then_text("공유했습니다.")
        .then_call("export_list", team.clone())
        .then_text("다시 공유했습니다.")
        .then_call("export_list", team);
    let agent = Agent::builder("office")
        .model("scripted")
        .tool(export_list)
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .may_answer(may_answer)
        .build()
        .await?;
    let by = Author::user("sam");
    let run = request(&runtime, "office-chat", &by).await?;
    let Outcome::Interrupted(questions) = run.wait().await?.outcome else {
        anyhow::bail!("팀 목록은 먼저 승인을 요청해야 합니다.");
    };
    let answer = Answer::approve(&questions[0].id).remember(Remember::Thread);
    let continued = run.answer([answer], &by).await?;
    assert_eq!(continued.wait().await?.text(), "공유했습니다.");
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("팀 검토 일정"))
    );

    let next = request(&runtime, "office-chat", &by).await?;
    assert_eq!(next.wait().await?.text(), "다시 공유했습니다.");
    let other = request(&runtime, "other-chat", &by).await?;
    assert!(matches!(
        other.wait().await?.outcome,
        Outcome::Interrupted(_)
    ));
    other.cancel().await?;
    assert!(
        runtime
            .snapshot(&ThreadId::from("other-chat"))
            .await?
            .pending_questions
            .is_empty()
    );
    model.assert_done();
    println!("팀 목록 공유 완료. 같은 대화에서 승인을 재사용했고 다른 대화의 요청은 취소했습니다.");
    runtime.shutdown().await;
    Ok(())
}
