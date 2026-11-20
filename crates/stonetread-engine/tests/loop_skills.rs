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
use stonetread_core::{
    Answer, ErrorCode, ExecutionScope, Message, RunResult, Skill, SkillToolset, ToolCallStatus,
    ToolSpec,
};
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
    _thread: &ExecutionScope,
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

#[tokio::test]
async fn skill_toolset_opens_on_the_next_step_only_for_the_skill_read() {
    let model = ScriptedProvider::new()
        .then_call(
            "read_skill_file",
            json!({"name":"meeting-notes","path":"references/format.md"}),
        )
        .then(
            Reply::call("read_skill", json!({"name":"missing"}))
                .and_call("archive", json!({}))
                .allow_unoffered(),
        )
        .then(
            Reply::call("read_skill", json!({"name":"meeting-notes"}))
                .and_call("archive", json!({}))
                .and_call("kb__find", json!({}))
                .allow_unoffered(),
        )
        .then(Reply::call("archive", json!({})).and_call("kb__find", json!({})))
        .then_text("done")
        .then_text("fresh");
    let skill = Skill::from_dir(skill_dir()).unwrap();
    let (archive, invoked) = tools::counting("archive");
    let remote = TestToolset::new("kb", vec![toolset_tool("find", &[])])
        .gate(|_, _| stonetread_core::GateDecision::Open);
    let offline = TestToolset::new("offline", vec![toolset_tool("fetch", &[])]);
    offline.fail_listing(true);
    let second = Skill::builder("budget")
        .description("inspect budget")
        .body("Budget")
        .build();
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .tool(tools::counting("always").0)
                .skill_toolsets([
                    SkillToolset::new(skill)
                        .tool(archive)
                        .toolset(remote.clone()),
                    SkillToolset::new(second)
                        .tool(tools::counting("ledger").0)
                        .toolset(offline.clone()),
                ])
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    one_run(&h, &t, ask(&t, "a")).await;
    one_run(&h, &t, ask(&t, "a")).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 6);
    for (index, request) in requests.iter().enumerate() {
        let tools = request.tool_names();
        assert!(tools.contains(&"always"));
        assert!(!tools.contains(&"ledger"));
        assert!(!tools.contains(&"offline__fetch"));
        assert_eq!(tools.contains(&"archive"), (3..=4).contains(&index));
        assert_eq!(tools.contains(&"kb__find"), (3..=4).contains(&index));
    }
    assert_eq!(invoked.get(), 1);
    assert_eq!(remote.calls().len(), 1);
    assert_eq!(offline.listed(), 2);
    assert_empty(&offline.calls());
    let archive_calls = calls_named(&h, &t, "archive").await;
    assert_eq!(
        archive_calls
            .iter()
            .map(|call| call.status)
            .collect::<Vec<_>>(),
        [
            ToolCallStatus::Failed,
            ToolCallStatus::Failed,
            ToolCallStatus::Succeeded
        ]
    );
}

crate::both!(a_bound_tool_still_requires_approval_and_resumes_with_the_skill_active);
async fn a_bound_tool_still_requires_approval_and_resumes_with_the_skill_active(backend: Backend) {
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name":"meeting-notes"}))
        .then_call(
            "send_mail",
            json!({"to":"team","subject":"notes","body":"Hello"}),
        )
        .then_text("sent");
    let (mail, sent) = tools::send_mail();
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("a")
                .skill_toolset(SkillToolset::new(notes()).tool(mail))
                .build()
                .unwrap(),
        ),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
    let question = interrupts(&first).remove(0);
    assert_eq!(question.tool.as_deref(), Some("send_mail"));
    assert_eq!(sent.get(), 0);
    h.a()
        .engine
        .answer(&t, vec![Answer::approve(question.id)], &person("minsu"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(sent.get(), 1);
    let requests = model.requests();
    assert!(!requests[0].tool_names().contains(&"send_mail"));
    assert!(requests[1].tool_names().contains(&"send_mail"));
    assert!(requests[2].tool_names().contains(&"send_mail"));
}

crate::both!(a_takeover_recovers_committed_reads_and_pins_the_original_binding);
async fn a_takeover_recovers_committed_reads_and_pins_the_original_binding(backend: Backend) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name":"meeting-notes"}))
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then(
            Reply::call("archive", json!({}))
                .and_call("moved", json!({}))
                .and_call("mail__send", json!({}))
                .allow_unoffered(),
        )
        .then_text("done");
    let (archive, kept) = tools::counting("archive");
    let (moved, removed) = tools::counting("moved");
    let first_set = TestToolset::new("mail", vec![toolset_tool("send", &[])]).account("first");
    let second_set = TestToolset::new("mail", vec![toolset_tool("send", &[])]).account("second");
    let resolver = TestResolver::with(vec![
        agent("a")
            .skill_toolset(
                SkillToolset::new(notes())
                    .tools([archive.clone(), moved.clone()])
                    .toolset(first_set.clone()),
            )
            .build()
            .unwrap(),
    ]);
    let Some(h) =
        Harness::agents_on(backend, 2, Parts::new(&model).resolver(resolver.clone())).await
    else {
        return;
    };
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    resolver.set(vec![
        agent("a")
            .tool(moved)
            .skill_toolset(
                SkillToolset::new(notes())
                    .tool(archive)
                    .toolset(second_set.clone()),
            )
            .build()
            .unwrap(),
    ]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let requests = model.requests();
    assert!(!requests[0].tool_names().contains(&"archive"));
    assert!(requests[1].tool_names().contains(&"moved"));
    assert!(requests[2].tool_names().contains(&"archive"));
    assert!(!requests[2].tool_names().contains(&"moved"));
    assert!(requests[1].tool_names().contains(&"mail__send"));
    assert!(!requests[2].tool_names().contains(&"mail__send"));
    assert_empty(&second_set.calls());
    assert_eq!((first_set.listed(), second_set.listed()), (1, 0));
    assert_eq!((kept.get(), removed.get()), (1, 0));
}

#[tokio::test]
async fn picked_and_preloaded_skill_tools_are_visible_on_the_first_request() {
    let model = ScriptedProvider::new()
        .then_text("picked")
        .then_text("new run");
    let picked = SkillToolset::new(notes()).tool(tools::counting("archive").0);
    let pinned = Skill::builder("base")
        .description("baseline")
        .body("ready")
        .build()
        .preload();
    let agent = agent("a")
        .skill_toolsets([
            picked,
            SkillToolset::new(pinned).tool(tools::counting("home").0),
        ])
        .build()
        .unwrap();
    let h = Harness::agents(1, Parts::new(&model).agent(agent)).await;
    let t = thread("t");
    one_run(
        &h,
        &t,
        ask(&t, "a").skills(["meeting-notes", "meeting-notes"]),
    )
    .await;
    one_run(&h, &t, ask(&t, "a")).await;
    let requests = model.requests();
    assert!(requests[0].tool_names().contains(&"archive"));
    assert!(!requests[1].tool_names().contains(&"archive"));
    assert!(requests.iter().all(|r| r.tool_names().contains(&"home")));
}

#[tokio::test]
async fn an_approved_tool_revalidates_the_entire_skill_binding_on_continuation() {
    for change in [
        "body",
        "new-local",
        "account",
        "remote-schema",
        "lazy",
        "unchanged-lazy",
    ] {
        let (mail, sent) = tools::send_mail();
        let make = |next| {
            let body = if next && matches!(change, "body" | "lazy") {
                "v2"
            } else {
                "v1"
            };
            let skill = Skill::builder("notes").description("meeting notes");
            let skill = if matches!(change, "lazy" | "unchanged-lazy") {
                skill
                    .loader(move || async move { Ok::<_, String>(body.repeat(24_000)) })
                    .build()
            } else {
                skill.body(body).build()
            };
            let remote = TestToolset::new(
                "kb",
                vec![if next && change == "remote-schema" {
                    toolset_tool("get", &["title"])
                } else {
                    toolset_tool("get", &["name"])
                }],
            )
            .account(if next && change == "account" {
                "personal"
            } else {
                "work"
            });
            let mut binding = SkillToolset::new(skill).tool(mail.clone()).toolset(remote);
            if next && change == "new-local" {
                binding = binding.tool(tools::counting("new_tool").0);
            }
            agent("a").skill_toolset(binding).build().unwrap()
        };
        let model = ScriptedProvider::new()
            .then_call("read_skill", json!({"name":"notes"}))
            .then_call(
                "send_mail",
                json!({"to":"team","subject":"notes","body":"Hello"}),
            )
            .then_text("done");
        let resolver = TestResolver::with(vec![make(false)]);
        let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
        let t = thread("t");
        let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
        let question = interrupts(&first).remove(0);
        resolver.set(vec![make(true)]);
        h.a()
            .engine
            .answer(&t, vec![Answer::approve(question.id)], &person("minsu"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let valid = change == "unchanged-lazy";
        assert_eq!(sent.get(), usize::from(valid), "{change}");
        assert_eq!(
            model.requests()[2].tool_names().contains(&"send_mail"),
            valid,
            "{change}"
        );
        assert!(!model.requests()[2].tool_names().contains(&"new_tool"));
    }
}
