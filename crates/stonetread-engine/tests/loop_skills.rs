//! Group 4.13: skills.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use stonetread_core::{ErrorCode, Message, RunResult, Skill, ThreadId, ToolCallStatus, ToolSpec};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn notes() -> Skill {
    Skill::builder("meeting-notes")
        .description("회의록을 쓰는 방법")
        .body("결정, 할 일, 다음 회의 셋으로 나눠 쓴다.")
        .build()
}

async fn one_run(
    h: &Harness,
    _thread: &ThreadId,
    request: stonetread_core::RunRequest,
) -> RunResult {
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn tool_result(model: &ScriptedProvider, index: usize) -> String {
    results(&model.requests()[index]).remove(0).1
}

#[tokio::test]
async fn the_instructions_list_skills_and_the_body_comes_from_read_skill() {
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_text("회의록을 정리했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("notes").skill(notes()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(
        &h,
        &t,
        ask(&t, "notes").message(Message::user("방금 회의 정리해 줘").author("user:minsu")),
    )
    .await;
    let requests = model.requests();
    assert!(requests[0].instructions().contains("meeting-notes"));
    assert!(!requests[0].instructions().contains("다음 회의 셋으로"));
    assert!(mentions(&requests[1], "다음 회의 셋으로"));
    assert_eq!(model.remaining(), 0);
}

/// A skill directory with SKILL.md and one listed file.
fn skill_dir() -> PathBuf {
    let root = std::env::temp_dir().join(format!("st-skill-{}", uuid_like()));
    let dir = root.join("meeting-notes");
    std::fs::create_dir_all(dir.join("references")).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: meeting-notes\ndescription: How to write up a meeting.\n---\n\n# Meeting notes\n",
    )
    .unwrap();
    std::fs::write(dir.join("references/format.md"), "# Format\n").unwrap();
    dir
}

fn uuid_like() -> String {
    format!(
        "{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[tokio::test]
async fn read_skill_returns_body_files_and_fingerprint() {
    let skill = Skill::from_dir(skill_dir()).unwrap();
    let fingerprint = skill.fingerprint().unwrap().to_owned();
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(skill).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    let read: Value = serde_json::from_str(&tool_result(&model, 1)).unwrap();
    assert_eq!(read["name"], "meeting-notes");
    assert_eq!(read["body"], "# Meeting notes\n");
    assert_eq!(read["files"], json!(["references/format.md"]));
    assert_eq!(read["fingerprint"], fingerprint);
    assert!(read.get("changed_since_start").is_none());
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn read_skill_file_returns_a_listed_file() {
    let skill = Skill::from_dir(skill_dir()).unwrap();
    let model = ScriptedProvider::new()
        .then_call(
            "read_skill_file",
            json!({"name": "meeting-notes", "path": "references/format.md"}),
        )
        .then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(skill).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    assert_eq!(tool_result(&model, 1), "# Format\n");
    assert_eq!(
        calls_named(&h, &t, "read_skill_file").await[0].status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_preloaded_skill_is_in_the_instructions_and_not_in_the_list() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(notes().preload()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    let instructions = model.requests()[0].instructions();
    assert!(
        instructions.contains(
            "[meeting-notes] 회의록을 쓰는 방법\n결정, 할 일, 다음 회의 셋으로 나눠 쓴다."
        )
    );
    assert!(!instructions.contains("Skills you can use"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_picked_skill_is_in_that_runs_instructions_only() {
    let model = ScriptedProvider::new().then_text("1").then_text("2");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(notes()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(
        &h,
        &t,
        ask(&t, "a")
            .message(Message::user("정리해 줘").author("user:minsu"))
            .skill("meeting-notes"),
    )
    .await;
    one_run(
        &h,
        &t,
        ask(&t, "a").message(Message::user("또").author("user:minsu")),
    )
    .await;
    let requests = model.requests();
    assert!(requests[0].instructions().contains("다음 회의 셋으로"));
    assert!(!requests[1].instructions().contains("다음 회의 셋으로"));
    assert_eq!(texts(&requests[0])[0], "[user:minsu] 정리해 줘");
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn picking_a_skill_the_agent_does_not_have_fails_the_run() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(notes()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = one_run(&h, &t, ask(&t, "a").skill("budget")).await;
    assert_eq!(failure(&result).code(), ErrorCode::SkillNotFound);
    assert_empty(&model.requests());
}

#[tokio::test]
async fn a_skill_changed_since_the_start_says_so() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_call("read_skill", json!({"name": "notes"}))
        .then_text("ok");
    let resolver = TestResolver::with(vec![
        agent("a")
            .skill(Skill::builder("notes").description("d").body("v1").build())
            .build()
            .unwrap(),
    ]);
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    resolver.set(vec![
        agent("a")
            .skill(Skill::builder("notes").description("d").body("v2").build())
            .build()
            .unwrap(),
    ]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let read: Value = serde_json::from_str(&tool_result(&model, 2)).unwrap();
    assert_eq!(read["body"], "v2");
    assert_eq!(read["changed_since_start"], true);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn the_second_miss_tells_the_model_to_stop() {
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "budget"}))
        .then_call(
            "read_skill_file",
            json!({"name": "meeting-notes", "path": "nope.md"}),
        )
        .then_text("찾지 못했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(notes()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    assert_eq!(
        tool_result(&model, 1),
        "There is no skill named `budget`. The skills you can read are: meeting-notes."
    );
    let second = results(&model.requests()[2]);
    assert_eq!(
        second[1].1,
        "Not found again. Do not look for other names or paths; tell the person what you could not find."
    );
    assert!(
        h.calls(&t)
            .await
            .iter()
            .all(|call| call.status == ToolCallStatus::Failed)
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_lazy_skill_whose_loader_fails_reads_as_not_found() {
    let lazy = Skill::builder("remote")
        .description("멀리 있는 스킬")
        .loader(|| async { Err::<String, _>("unreachable") })
        .build();
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "remote"}))
        .then_text("못 읽었습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(lazy).build().unwrap()),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    assert_eq!(
        tool_result(&model, 1),
        "There is no skill named `remote`. The skills you can read are: remote."
    );
    assert_eq!(
        calls_named(&h, &t, "read_skill").await[0].status,
        ToolCallStatus::Failed
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_agent_without_skills_has_no_skill_tools_and_no_list() {
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    let request = &model.requests()[0];
    assert_empty(&request.tool_names());
    assert!(!request.instructions().contains("Skills you can use"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_reserved_name_on_a_client_or_toolset_tool_fails_the_run() {
    let model = ScriptedProvider::new();
    let h = Harness::agents(1, Parts::new(&model).agent(agent("a").build().unwrap())).await;
    let t = thread("t");
    let result = one_run(
        &h,
        &t,
        ask(&t, "a").client_tools([ToolSpec::builder("read_skill")
            .description("mine")
            .parameters(json!({"type": "object"}))
            .build()]),
    )
    .await;
    assert_eq!(failure(&result).code(), ErrorCode::ToolNameConflict);
    let toolset = TestToolset::new("kb", vec![toolset_tool("read_skill_file", &[])]);
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(toolset).build().unwrap()),
    )
    .await;
    let result = one_run(&h, &t, ask(&t, "a")).await;
    assert_eq!(failure(&result).code(), ErrorCode::ToolNameConflict);
    assert_empty(&model.requests());
}

#[tokio::test]
async fn the_snapshot_keeps_names_and_fingerprints_not_bodies() {
    let lazy = Skill::builder("remote")
        .description("멀리 있는 스킬")
        .loader(|| async { Ok::<_, String>("lazy body".to_owned()) })
        .build();
    let model = ScriptedProvider::new().then_text("ok");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .skill(notes())
                .skill(
                    Skill::builder("style")
                        .description("문체")
                        .body("짧게 쓴다")
                        .build()
                        .preload(),
                )
                .skill(lazy)
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let result = h.a().engine.run(ask(&t, "a")).await.unwrap();
    result.wait().await.unwrap();
    let snapshot = h.run(&result.run_ref()).await.agent_snapshot.unwrap();
    let names: Vec<&str> = snapshot
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(names, ["meeting-notes", "style", "remote"]);
    assert!(snapshot.skills[0].fingerprint.is_some());
    assert_eq!(snapshot.skills[2].fingerprint, None);
    assert_eq!(snapshot.preloaded_skill_bodies.len(), 1);
    assert_eq!(snapshot.preloaded_skill_bodies[0].text, "짧게 쓴다");
    let json = serde_json::to_string(&snapshot.skills).unwrap();
    assert!(!json.contains("다음 회의 셋으로"));
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_compaction_names_the_skills_read_before_it() {
    use stonetread_core::{Compaction, CompactionOutput, ContextPolicy, SummaryPolicy};
    use support::policies::{Compacts, FakeCompaction};
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "meeting-notes"}))
        .then_text("ok");
    let compaction =
        FakeCompaction::new([Compacts::Not, Compacts::At(CompactionOutput::new(0, "S"))]);
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .skill(notes())
                .context_policy(
                    ContextPolicy::new()
                        .compaction(Compaction::custom(
                            "trim",
                            ResolvedThrough(compaction.clone()),
                        ))
                        .run_summary(SummaryPolicy::cut()),
                )
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    let messages: Vec<Message> = (1..=4).map(|i| said("minsu", &format!("m{i}"))).collect();
    h.a().engine.append(&t, messages).await.unwrap();
    one_run(&h, &t, ask(&t, "a")).await;
    let summary = h
        .base
        .latest_compaction(&t, &"a".into())
        .await
        .unwrap()
        .unwrap()
        .summary;
    assert!(
        summary.ends_with(
            "Skills read before this point: meeting-notes. Read one again with read_skill if you need it."
        ),
        "{summary}"
    );
    assert_eq!(model.remaining(), 0);
}

/// A custom compaction that cuts after the last message it is given (the test's
/// `through_seq` of 0 means "the last one").
#[derive(Clone)]
struct ResolvedThrough(support::policies::FakeCompaction);

impl stonetread_core::CustomCompaction for ResolvedThrough {
    fn compact<'a>(
        &'a self,
        input: &'a stonetread_core::CompactionInput,
    ) -> futures::future::BoxFuture<
        'a,
        Result<Option<stonetread_core::CompactionOutput>, stonetread_core::ContextError>,
    > {
        use futures::FutureExt;
        async move {
            let last = input.messages.last().map_or(0, |stored| stored.seq);
            let decided = self.0.compact(input).await?;
            Ok(decided.map(|mut output| {
                if output.through_seq == 0 {
                    output.through_seq = last;
                }
                output
            }))
        }
        .boxed()
    }
}
