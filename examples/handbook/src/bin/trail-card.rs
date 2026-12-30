//! A visitor desk keeps a route card and its map in a single published record.
use serde_json::json;
use stonetread::SkillFile;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let card = Skill::from_document(
        "---\nname: lake\ndescription: 호수 산책로 안내\n---\n지도에서 입구를 확인한다.",
        [SkillFile {
            path: "maps/start.md".into(),
            text: "입구는 북문이다.".into(),
        }],
    )?
    .with_name("lake-v3")?;
    let desk = Agent::builder("desk")
        .model("scripted")
        .skill(card)
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name":"lake-v3"}))
        .then_call(
            "read_skill_file",
            json!({"name":"lake-v3","path":"maps/start.md"}),
        )
        .then_text("북문에서 출발하세요.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(desk)
        .model_provider(model.clone())
        .build()
        .await?;
    let run = runtime
        .run(
            RunRequest::new("visit", "desk")
                .message(Message::user("호수 산책로는 어디서 출발하나요?")),
        )
        .await?;
    let result = run.wait().await?;
    model.assert_done();
    assert!(
        model.requests()[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("입구는 북문이다."))
    );
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
