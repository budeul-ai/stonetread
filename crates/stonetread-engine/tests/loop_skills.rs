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
    Answer, Approval, ErrorCode, ExecutionScope, Message, Outcome, PermissionDecision, Remember,
    RunResult, Skill, SkillToolset, ToolCallStatus, ToolSpec,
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
    for request in &requests {
        assert_eq!(request.tool_names(), ["read_skill"]);
    }
    assert!(
        requests[0]
            .instructions()
            .contains("[inactive] meeting-notes")
    );
    assert!(
        requests[1]
            .instructions()
            .contains("[active] meeting-notes")
    );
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
    assert_eq!(
        model.requests()[0].tool_names(),
        ["read_skill", "read_skill_file"]
    );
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
    assert!(
        requests[0]
            .instructions()
            .contains("[active] meeting-notes")
    );
    assert!(
        requests[1]
            .instructions()
            .contains("[inactive] meeting-notes")
    );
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
async fn takeover_keeps_a_body_only_snapshot_even_if_the_new_worker_has_files() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then(read_format().allow_unoffered())
        .then_text("done");
    let resolver = TestResolver::with(vec![agent("a").skill(notes()).build().unwrap()]);
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    let dir = skill_dir();
    let package = Skill::from_dir(&dir).unwrap();
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    resolver.set(vec![agent("a").skill(package).build().unwrap()]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    for request in model.requests() {
        assert_eq!(request.tool_names(), ["read_skill"]);
        assert!(!mentions(&request, "# Format"));
    }
    assert_ne!(
        calls_named(&h, &t, "read_skill_file").await[0].status,
        ToolCallStatus::Succeeded
    );
    model.assert_done();
}

#[tokio::test]
async fn the_second_miss_tells_the_model_to_stop() {
    let dir = skill_dir();
    let package = Skill::from_dir(&dir).unwrap();
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name": "budget"}))
        .then_call(
            "read_skill_file",
            json!({"name": "meeting-notes", "path": "nope.md"}),
        )
        .then_text("찾지 못했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(package).build().unwrap()),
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
    assert_eq!(model.requests()[0].tool_names(), ["read_skill"]);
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
    thread_of(&h, &t, 4).await;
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
        .gate(|_, _, _| stonetread_core::PermissionDecision::Open);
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
                .skills([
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
        let state = if (3..=4).contains(&index) {
            "active"
        } else {
            "inactive"
        };
        assert!(
            request
                .instructions()
                .contains(&format!("[{state}] meeting-notes"))
        );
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
                .skill(SkillToolset::new(notes()).tool(mail))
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
    assert!(requests[0].instructions().contains("enable tools missing"));
    assert!(!requests[0].instructions().contains("send_mail"));
    assert!(!requests[1].instructions().contains("enable tools missing"));
    assert!(requests[1].tool_names().contains(&"send_mail"));
    assert!(requests[2].tool_names().contains(&"send_mail"));
    assert!(
        requests[2]
            .instructions()
            .contains("[active] meeting-notes")
    );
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
            .skill(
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
            .skill(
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
        .skills([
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
            agent("a").skill(binding).build().unwrap()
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

fn selecting(name: &str, refs: &[&str]) -> Skill {
    Skill::builder(name)
        .description(name)
        .body(format!("Follow {name}."))
        .tool_refs(refs.iter().copied())
        .build()
}

#[tokio::test]
async fn each_skill_activates_its_own_subset_of_a_shared_pool() {
    let (shared, used) = tools::counting("room_code");
    let calendar = TestToolset::new(
        "calendar",
        vec![
            toolset_tool("next_slot", &[]),
            toolset_tool("book", &[]),
            toolset_tool("unused", &[]),
        ],
    )
    .gate(|_, _, _| stonetread_core::PermissionDecision::Open);
    let lookup = selecting("lookup", &["room_code", "calendar__next_slot"]);
    let booking = selecting(
        "booking",
        &[
            "room_code",
            "calendar__next_slot",
            "calendar__book",
            "calendar__offline",
        ],
    );
    let model = ScriptedProvider::new()
        .then(
            Reply::call("read_skill", json!({"name":"lookup"}))
                .and_call("room_code", json!({}))
                .allow_unoffered(),
        )
        .then(Reply::call("room_code", json!({})).and_call("calendar__next_slot", json!({})))
        .then_call("read_skill", json!({"name":"booking"}))
        .then_call("calendar__book", json!({}))
        .then_text("done")
        .then_call("read_skill", json!({"name":"booking"}))
        .then(Reply::call("room_code", json!({})).and_call("calendar__next_slot", json!({})))
        .then_text("done");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(
            agent("a")
                .skills([lookup, booking])
                .tool(shared)
                .skill_only("room_code")
                .tool(tools::counting("unused_local").0)
                .skill_only("unused_local")
                .toolset(calendar.clone())
                .skill_only("calendar")
                .build()
                .unwrap(),
        ),
    )
    .await;
    let t = thread("t");
    for _ in 0..2 {
        let request = ask(&t, "a").client_tools([
            ToolSpec::builder("calendar__offline").build(),
            ToolSpec::builder("calendar__unused").build(),
            ToolSpec::builder("unused_local").build(),
        ]);
        one_run(&h, &t, request).await;
    }
    assert_eq!(used.get(), 2);
    assert_eq!(calendar.calls().len(), 3);
    let requests = model.requests();
    assert_eq!(requests.len(), 8);
    for (i, request) in requests.iter().enumerate() {
        let names = request.tool_names();
        let shared = usize::from(i != 0 && i != 5);
        for name in ["room_code", "calendar__next_slot"] {
            assert_eq!(names.iter().filter(|n| **n == name).count(), shared);
        }
        assert_eq!(
            names.contains(&"calendar__book"),
            matches!(i, 3 | 4 | 6 | 7)
        );
        for hidden in ["unused_local", "calendar__offline", "calendar__unused"] {
            assert!(!names.contains(&hidden));
        }
    }
}

#[tokio::test]
async fn approved_shared_tool_needs_one_unchanged_previously_active_owner() {
    // The booking skill alone selects the tool whose schema changes during approval.
    // The lookup skill can still authorize a pending shared call only if it was active.
    for (started_with, approved) in [
        (vec!["lookup"], true),
        (vec!["booking"], false),
        (vec!["lookup", "booking"], true),
    ] {
        let (mail, sent) = tools::send_mail();
        let make = |changed| {
            let lookup = selecting("lookup", &["send_mail", "kb__get"]);
            let booking = selecting("booking", &["send_mail", "kb__get", "kb__change"]);
            let kb = TestToolset::new(
                "kb",
                vec![
                    toolset_tool("get", &[]),
                    toolset_tool("change", if changed { &["b"] } else { &["a"] }),
                ],
            );
            agent("a")
                .skill(lookup)
                .skill(booking)
                .tool(mail.clone())
                .skill_only("send_mail")
                .toolset(kb)
                .skill_only("kb")
                .build()
                .unwrap()
        };
        let mut model = ScriptedProvider::new();
        for name in &started_with {
            model = model.then_call("read_skill", json!({"name":name}));
        }
        let model = model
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
        assert_eq!(sent.get(), usize::from(approved));
        assert_eq!(
            model
                .requests()
                .last()
                .unwrap()
                .tool_names()
                .contains(&"send_mail"),
            approved
        );
    }
}

#[tokio::test]
async fn changed_lazy_read_after_takeover_cannot_activate_a_pinned_static_skill() {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("lost").pause_after(0, pause.clone()))
        .then_call("read_skill", json!({"name":"lookup"}))
        .then_call("read_skill", json!({"name":"booking"}))
        .then_call("shared", json!({}))
        .then_text("done");
    let (shared, used) = tools::counting("shared");
    let make = |lazy| {
        let lookup = Skill::builder("lookup")
            .description("lookup")
            .tool_refs(["shared", "lookup_only"]);
        let lookup = if lazy {
            lookup
                .loader(|| async { Ok::<_, String>("changed".to_owned()) })
                .build()
        } else {
            lookup.body("initial").build()
        };
        agent("a")
            .skills([lookup, selecting("booking", &["shared"])])
            .tool(shared.clone())
            .skill_only("shared")
            .tool(tools::counting("lookup_only").0)
            .skill_only("lookup_only")
            .build()
            .unwrap()
    };
    let resolver = TestResolver::with(vec![make(false)]);
    let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
    let t = thread("t");
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    pause.entered().await;
    resolver.set(vec![make(true)]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    run.wait().await.unwrap();
    let requests = model.requests();
    assert!(!requests[2].tool_names().contains(&"shared"));
    assert!(requests[3].tool_names().contains(&"shared"));
    assert!(
        requests
            .iter()
            .all(|r| !r.tool_names().contains(&"lookup_only"))
    );
    assert_eq!(used.get(), 1);
    let reads = calls_named(&h, &t, "read_skill").await;
    assert_eq!(reads[0].status, ToolCallStatus::Failed);
    assert_eq!(reads[1].status, ToolCallStatus::Succeeded);
}

#[tokio::test]
async fn a_named_skill_reference_pins_local_or_remote_origin_across_takeover() {
    for initially_remote in [true, false] {
        let pause = Pause::new();
        let model = ScriptedProvider::new()
            .then(Reply::text("lost").pause_after(0, pause.clone()))
            .then(Reply::call("calendar__look", json!({})).allow_unoffered())
            .then_text("done");
        let (local, used) = tools::counting("calendar__look");
        let remote = TestToolset::new("calendar", vec![toolset_tool("look", &[])])
            .gate(|_, _, _| stonetread_core::PermissionDecision::Open);
        let same_set = TestToolset::new("calendar", vec![toolset_tool("other", &[])])
            .gate(|_, _, _| stonetread_core::PermissionDecision::Open);
        let make = |is_remote| {
            let builder = agent("a").skill(selecting("lookup", &["calendar__look"]).preload());
            if is_remote {
                builder.toolset(remote.clone()).skill_only("calendar")
            } else {
                builder
                    .tool(local.clone())
                    .skill_only("calendar__look")
                    .toolset(same_set.clone())
            }
            .build()
            .unwrap()
        };
        let resolver = TestResolver::with(vec![make(initially_remote)]);
        let h = Harness::agents(2, Parts::new(&model).resolver(resolver.clone())).await;
        let t = thread("t");
        let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
        pause.entered().await;
        resolver.set(vec![make(!initially_remote)]);
        h.a().kill();
        h.advance(PAST_THE_LEASE);
        h.b().tick_sweep().await;
        run.wait().await.unwrap();
        let requests = model.requests();
        assert!(requests[0].tool_names().contains(&"calendar__look"));
        assert!(!requests[1].tool_names().contains(&"calendar__look"));
        assert_eq!(used.get(), 0);
        assert_empty(&remote.calls());
        assert_empty(&same_set.calls());
    }
}

#[tokio::test]
async fn local_group_members_follow_skill_visibility_and_keep_their_local_binding() {
    use stonetread_core::{RunsOn, ToolGroup, ToolTarget};

    let (search, searches) = tools::counting("search");
    let (close, closes) = tools::counting("close");
    let (unused, unused_calls) = tools::counting("unused");
    let target = ToolTarget::new("github", "org/repo").unwrap();
    let members = ToolGroup::new("issues", "Issue tools", vec![search, close, unused])
        .with_target(target.clone())
        .defer(["close"])
        .unwrap()
        .into_tools();
    let [search, close, unused] = members.as_slice() else {
        panic!("expected three members");
    };
    let a = agent("a")
        .tool(search.clone())
        .tool(close.clone())
        .skill_only("issues__close")
        .tool(unused.clone())
        .skill_only("issues__unused")
        .skill(selecting("triage", &["issues__close"]))
        .build()
        .unwrap();
    let model = ScriptedProvider::new()
        .then(Reply::call("issues__close", json!({})).allow_unoffered())
        .then_call("read_skill", json!({"name":"triage"}))
        .then_call("issues__close", json!({}))
        .then_text("done");
    let h = Harness::agents(1, Parts::new(&model).agent(a)).await;
    let t = thread("t");
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    handle.wait().await.unwrap();
    let snapshot = h.run(&handle.run_ref()).await.agent_snapshot.unwrap();
    assert_eq!(snapshot.tool_members.len(), 2);
    assert_eq!(snapshot.tool_targets.len(), 2);
    assert_eq!(
        snapshot.tool_members["issues__close"],
        *close.member().unwrap()
    );
    assert_eq!(snapshot.tool_targets["issues__close"], target.as_str());
    assert!(!snapshot.tool_members.contains_key("issues__unused"));
    assert!(!snapshot.tool_targets.contains_key("issues__unused"));
    let requests = model.requests();
    assert_eq!(requests.len(), 4);
    for (index, request) in requests.iter().enumerate() {
        let names = request.tool_names();
        assert!(names.contains(&"issues__search"));
        assert_eq!(names.contains(&"issues__close"), index >= 2);
        assert!(!names.contains(&"issues__unused"));
    }
    assert_eq!(
        (searches.get(), closes.get(), unused_calls.get()),
        (0, 1, 0)
    );
    let calls = calls_named(&h, &t, "issues__close").await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].runs_on, RunsOn::Server);
    assert_eq!(calls[1].status, ToolCallStatus::Succeeded);
}

async fn reply(h: &Harness, t: &ExecutionScope, answer: Answer) -> RunResult {
    h.a()
        .engine
        .answer(t, vec![answer], &person("minsu"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn read_notes() -> Reply {
    Reply::call("read_skill", json!({"name":"meeting-notes"}))
}

fn read_format() -> Reply {
    Reply::call(
        "read_skill_file",
        json!({"name":"meeting-notes", "path":"references/format.md"}),
    )
}

crate::both!(guarded_files_and_tools_wait_for_a_committed_read);
async fn guarded_files_and_tools_wait_for_a_committed_read(backend: Backend) {
    let dir = skill_dir();
    let skill = Skill::from_dir(&dir)
        .unwrap()
        .approval(Approval::new().remember_by_name());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    let (save, saves) = tools::counting("save");
    let model = ScriptedProvider::new()
        .then(read_format())
        .then(
            read_notes()
                .and_call("save", json!({}))
                .and_call(
                    "read_skill_file",
                    json!({"name":"meeting-notes","path":"references/format.md"}),
                )
                .allow_unoffered(),
        )
        .then(read_notes())
        .then(read_format())
        .then_call("save", json!({}))
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("a")
                .skill(SkillToolset::new(skill).tool(save))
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
    let q = interrupts(&first).remove(0);
    assert_eq!(
        q.message,
        "Read skill meeting-notes? How to write up a meeting."
    );
    assert_eq!(q.remember.unwrap().key, "skill.meeting-notes");
    assert_eq!(saves.get(), 0);
    assert!(tool_result(&model, 1).contains("read_skill first"));
    assert_eq!(
        reply(&h, &t, Answer::approve(q.id)).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(saves.get(), 1);
    let requests = model.requests();
    assert!(!requests[1].tool_names().contains(&"save"));
    assert!(requests[2].tool_names().contains(&"save"));
    let answers = results(&requests[2]);
    let files: Vec<_> = h
        .calls(&t)
        .await
        .into_iter()
        .filter(|c| c.name == "read_skill_file")
        .collect();
    assert_eq!(files.len(), 3);
    assert!(files[..2].iter().all(|c| {
        c.status == ToolCallStatus::Failed
            && c.error
                .as_deref()
                .is_some_and(|s| s.contains("read_skill first"))
    }));
    assert_eq!(files[2].status, ToolCallStatus::Succeeded);
    assert!(answers.iter().any(|(_, v)| v.contains("# Meeting notes")));
    assert!(!answers.iter().any(|(_, v)| v.contains("# Format")));
    assert!(results(&requests[4]).iter().any(|(_, v)| v == "# Format\n"));
    assert_eq!(h.questions(&t).await.len(), 1);
}

#[tokio::test]
async fn rejection_hides_the_body_and_file_but_an_app_pick_activates_both() {
    let dir = skill_dir();
    let skill = Skill::from_dir(&dir).unwrap().approval(Approval::new());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    let model = ScriptedProvider::new()
        .then(read_notes())
        .then(read_format())
        .then_text("denied")
        .then(read_format())
        .then(read_notes())
        .then_text("picked");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").skill(skill).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
    let q = interrupts(&first).remove(0);
    assert_eq!(
        reply(&h, &t, Answer::reject(q.id)).await.outcome,
        Outcome::Succeeded
    );
    let rejected = results(&model.requests()[2]);
    assert!(rejected[1].1.contains("read_skill first"));
    assert!(
        rejected
            .iter()
            .all(|(_, v)| !v.contains("# Meeting notes") && !v.contains("# Format"))
    );
    let t = thread("picked");
    let picked = one_run(&h, &t, ask(&t, "a").skill("meeting-notes")).await;
    assert_eq!(picked.outcome, Outcome::Succeeded);
    let requests = model.requests();
    assert!(requests[3].instructions().contains("# Meeting notes"));
    assert_eq!(tool_result(&model, 4), "# Format\n");
    assert_empty(&h.questions(&t).await);
}

#[tokio::test]
async fn a_fresh_read_can_reuse_only_the_current_skill_key() {
    for (pin, changed) in [(false, true), (true, false), (true, true)] {
        let dir = skill_dir();
        let make = || {
            let skill = Skill::from_dir(&dir)
                .unwrap()
                .approval(Approval::new().remember_by_name());
            let skill = if pin { skill.pin_content() } else { skill };
            agent("a").skill(skill).build().unwrap()
        };
        let resolver = TestResolver::with(vec![make()]);
        let model = ScriptedProvider::new()
            .then(read_notes())
            .then_text("saved")
            .then(read_notes())
            .then_text("next");
        let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
        let t = thread("t");
        let request = || ask(&t, "a").requested_by(person("minsu"));
        let q = interrupts(&one_run(&h, &t, request()).await).remove(0);
        let key = q.remember.unwrap().key;
        assert_eq!(key.starts_with("skill.meeting-notes:"), pin);
        let result = reply(&h, &t, Answer::approve(q.id).remember(Remember::Thread)).await;
        assert_eq!(result.outcome, Outcome::Succeeded);
        if changed {
            std::fs::write(dir.join("references/format.md"), "changed").unwrap();
        }
        resolver.set(vec![make()]);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        let next = one_run(&h, &t, request()).await;
        assert!(
            model.requests()[2]
                .instructions()
                .contains("[inactive] meeting-notes")
        );
        if pin && changed {
            let next = interrupts(&next).remove(0);
            assert_ne!(next.remember.unwrap().key, key);
            reply(&h, &t, Answer::reject(next.id)).await;
        } else {
            assert_eq!(next.outcome, Outcome::Succeeded);
            assert_eq!(
                h.calls(&t).await.last().unwrap().allowed_by,
                Some(stonetread_core::AllowedBy::Grant)
            );
        }
    }
}

#[tokio::test]
async fn an_answer_cannot_authorize_a_replaced_skill_even_without_pinning() {
    for change in [
        "body",
        "attachment",
        "description",
        "declaration",
        "removed",
        "binding",
        "account",
        "revision",
    ] {
        let dir = skill_dir();
        let make = |next| {
            let mut skill = if change == "revision" {
                Skill::builder("meeting-notes")
                    .description("notes")
                    .loader(|| async { Ok::<_, String>("protected".to_owned()) })
                    .revision(if next { "r2" } else { "r1" })
                    .build()
            } else {
                Skill::from_dir(&dir).unwrap()
            };
            if !(change == "removed" && next) {
                let mut policy = Approval::new().message("Read this?");
                if next && change == "declaration" {
                    policy = policy.remember_by_name();
                }
                skill = skill.approval(policy);
            }
            let mut binding = SkillToolset::new(skill);
            if next && change == "binding" {
                binding = binding.tool(tools::counting("save").0);
            }
            if change == "account" {
                binding =
                    binding.toolset(
                        TestToolset::new("mail", vec![toolset_tool("send", &[])])
                            .account(if next { "b" } else { "a" }),
                    );
            }
            agent("a").skill(binding).build().unwrap()
        };
        let resolver = TestResolver::with(vec![make(false)]);
        let model = ScriptedProvider::new()
            .then(read_notes())
            .then_text("blocked");
        let h = Harness::agents(1, Parts::new(&model).resolver(resolver.clone())).await;
        let t = thread("t");
        let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
        let q = interrupts(&first).remove(0);
        match change {
            "body" | "description" => {
                let path = dir.join("SKILL.md");
                let (old, new) = if change == "body" {
                    ("# Meeting notes", "# New body")
                } else {
                    ("How to write up a meeting.", "New description.")
                };
                std::fs::write(
                    &path,
                    std::fs::read_to_string(&path).unwrap().replace(old, new),
                )
                .unwrap();
            }
            "attachment" => std::fs::write(dir.join("references/format.md"), "other").unwrap(),
            _ => {}
        }
        resolver.set(vec![make(true)]);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        reply(&h, &t, Answer::approve(q.id)).await;
        assert_eq!(
            h.calls(&t).await[0].status,
            ToolCallStatus::Denied,
            "{change}"
        );
        assert!(!tool_result(&model, 1).contains("\"body\""), "{change}");
    }
}

#[tokio::test]
async fn only_valid_skill_reads_can_reach_the_runtime_gate_and_only_reads_can_ask() {
    use std::sync::{Arc, Mutex};
    let dir = skill_dir();
    let skill = Skill::from_dir(&dir).unwrap();
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("read_skill", json!({}))
                .and_call("read_skill", json!({"name":"unknown"}))
                .and_call("read_skill", json!({"name":"meeting-notes","path":"extra"}))
                .and_call("read_skill_file", json!({"name":"meeting-notes","path":12}))
                .and_call(
                    "read_skill_file",
                    json!({"name":"meeting-notes","path":"references/format.md"}),
                ),
        )
        .then(read_notes())
        .then(read_format().and_call(
            "read_skill_file",
            json!({"name":"meeting-notes","path":"references/format.md","extra":true}),
        ))
        .then(read_notes())
        .then_text("done");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let calls = seen.clone();
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").skill(skill).build().unwrap())
            .gate(move |call, _| {
                calls.lock().unwrap().push(call.name);
                Ok(PermissionDecision::approval("App approval?"))
            }),
    )
    .await;
    let t = thread("t");
    let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
    let q = interrupts(&first).remove(0);
    assert_eq!(*seen.lock().unwrap(), ["read_skill"]);
    assert_eq!(q.message, "App approval?");
    let second = reply(&h, &t, Answer::approve(q.id)).await;
    let again = interrupts(&second).remove(0);
    assert_eq!(again.tool.as_deref(), Some("read_skill"));
    assert_eq!(
        *seen.lock().unwrap(),
        ["read_skill", "read_skill", "read_skill_file", "read_skill"]
    );
    let calls = h.calls(&t).await;
    assert_eq!(calls[2].status, ToolCallStatus::Failed);
    assert_eq!(calls[6].status, ToolCallStatus::Denied);
    assert_eq!(calls[7].status, ToolCallStatus::Failed);
    assert!(
        !results(&model.requests()[3])
            .iter()
            .any(|(_, v)| v.contains("# Format"))
    );
    reply(&h, &t, Answer::reject(again.id)).await;
}

#[tokio::test]
async fn a_runtime_only_approval_requires_a_revision_even_with_a_matching_grant() {
    let model = ScriptedProvider::new()
        .then(read_notes())
        .then_text("denied");
    let skill = Skill::builder("meeting-notes")
        .description("notes")
        .loader(|| async { Ok::<_, String>("private".to_owned()) })
        .build();
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").skill(skill).build().unwrap())
            .gate(|_, _| Ok(PermissionDecision::approval("Read?").remember("notes"))),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .grant(
            stonetread_core::NewGrant::new("a", "notes")
                .requested_by(person("minsu"))
                .every_thread()
                .granted_by(person("minsu")),
        )
        .await
        .unwrap();
    let result = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(tool_result(&model, 1).contains("revision"));
    assert_eq!(h.calls(&t).await[0].status, ToolCallStatus::Denied);
    assert_empty(&h.questions(&t).await);
}

crate::both!(a_guarded_lazy_read_restores_its_full_digest_even_without_tools);
async fn a_guarded_lazy_read_restores_its_full_digest_even_without_tools(backend: Backend) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let loads = Arc::new(AtomicUsize::new(0));
    let log = loads.clone();
    let skill = Skill::builder("meeting-notes")
        .description("notes")
        .approval(Approval::new())
        .revision("immutable:r1")
        .loader(move || {
            let n = log.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, String>(if n < 3 {
                    "notes".repeat(20_000)
                } else {
                    "unexpected update".to_owned()
                })
            }
        })
        .build();
    let (mail, sent) = tools::send_mail();
    let model = ScriptedProvider::new()
        .then(read_notes())
        .then_call(
            "send_mail",
            json!({"to":"team","subject":"notes","body":"Hello"}),
        )
        .then(read_notes())
        .then(read_notes())
        .then_text("done");
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(
            agent("a")
                .skill(skill)
                .tool(mail)
                .context_policy(stonetread_core::ContextPolicy::new().tool_result_limit(1024))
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
    let q = interrupts(&first).remove(0);
    assert_eq!(loads.load(Ordering::SeqCst), 0);
    let second = reply(&h, &t, Answer::approve(q.id)).await;
    let mail = interrupts(&second).remove(0);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert!(tool_result(&model, 1).len() <= 1024);
    let end = reply(&h, &t, Answer::approve(mail.id)).await;
    assert_eq!(end.outcome, Outcome::Succeeded);
    assert_eq!(sent.get(), 1);
    let answers = results(&model.requests()[4]);
    assert!(answers.last().unwrap().1.contains("skill changed"));
    assert!(
        answers
            .iter()
            .all(|(_, v)| !v.contains("unexpected update"))
    );
    assert_eq!(loads.load(Ordering::SeqCst), 4);
    assert_eq!(h.questions(&t).await.len(), 2);
}

#[tokio::test]
async fn a_runtime_answer_cannot_restore_a_different_lazy_version_under_the_same_revision() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    for replace in [false, true] {
        let changed = Arc::new(AtomicBool::new(false));
        let loader = changed.clone();
        let skill = Skill::builder("meeting-notes")
            .description("notes")
            .revision("r1")
            .loader(move || {
                let body = if loader.load(Ordering::SeqCst) {
                    "unapproved replacement"
                } else {
                    "original"
                };
                async move { Ok::<_, String>(body.to_owned()) }
            })
            .build();
        let model = ScriptedProvider::new()
            .then(read_notes())
            .then(read_notes())
            .then_text("done");
        let h = Harness::agents(
            1,
            Parts::new(&model)
                .agent(agent("a").skill(skill).build().unwrap())
                .gate(|_, _| Ok(PermissionDecision::approval("Check before reading?"))),
        )
        .await;
        let t = thread("t");
        let first = one_run(&h, &t, ask(&t, "a").requested_by(person("minsu"))).await;
        let second = reply(&h, &t, Answer::approve(interrupts(&first).remove(0).id)).await;
        assert!(tool_result(&model, 1).contains("original"));
        changed.store(replace, Ordering::SeqCst);
        reply(&h, &t, Answer::approve(interrupts(&second).remove(0).id)).await;
        assert!(
            !results(&model.requests()[2])
                .iter()
                .any(|(_, v)| v.contains("unapproved replacement"))
        );
        let expected = if replace {
            ToolCallStatus::Denied
        } else {
            ToolCallStatus::Succeeded
        };
        assert_eq!(h.calls(&t).await[1].status, expected);
    }
}
