use std::collections::BTreeMap;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let base = Skill::builder("meeting-notes")
        .description("기본 회의록")
        .body("기본 양식을 쓴다.")
        .build();
    let local = Skill::builder("meeting-notes")
        .description("프로젝트 회의록")
        .loader(|| async {
            Ok::<_, std::convert::Infallible>("결정, 할 일, 다음 회의를 적는다.".to_owned())
        })
        .build();
    let rules = Skill::builder("house-rules")
        .description("공통 지침")
        .body("연락처는 적지 않는다.")
        .build()
        .preload();
    let mut skills = BTreeMap::new();
    for skill in [base, local, rules] {
        skills.insert(skill.name().to_owned(), skill);
    }
    let agent = Agent::builder("notes")
        .model("scripted")
        .skills(skills.into_values())
        .build()?;
    let model = ScriptedProvider::new().then_text("회의록을 정리했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .build()
        .await?;
    let text = "/meeting-notes 오늘 회의를 정리해 줘";
    let mut request = RunRequest::new("notes-chat", "notes").message(Message::user(text));
    if let Some(name) = text
        .split_whitespace()
        .next()
        .and_then(|word| word.strip_prefix('/'))
    {
        request = request.skill(name);
    }
    let result = runtime.run(request).await?.wait().await?;
    let requests = model.requests();
    let instructions = requests[0].instructions();
    assert!(
        instructions.contains("결정, 할 일, 다음 회의")
            && instructions.contains("연락처는 적지 않는다.")
    );
    assert!(!instructions.contains("기본 양식을 쓴다."));
    println!("{}", result.text());
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
