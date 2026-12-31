//! examples/skills-and-toolsets.md as tests.
//!
//! | block | lines | placed |
//! | --- | --- | --- |
//! | K1 | 79–124 | lines 79–115 in `tests/app/memory.rs`; lines 117–124 there as `Instances::skills_block_1(start, inst, base)` (7.L7) |
//! | K2 | 246–264 | `skills_block_2(app, thread, request, me)` |
//! | K3 | 303–342 | `tests/app/memory.rs` |
//! | K4 | 425–441 | `tests/app/memory.rs` |
//! | K5 | 512–553 | `tests/example_server.rs`, `mod answer_endpoint` |
//! | K6 | 637–720 | `mod tests_of_the_page` |
//!
//! K1, K3 and K4 share one module with examples/memory.md's `Instances`: their `impl Instances`
//! blocks read its private field and call each other's private methods.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod app;
mod support;

use std::path::PathBuf;
use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::agui::RunAgentInput;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, Outcome, PermissionMode, PermissionSource, Remember};
use support::request_text;

use app::{ConnectorRow, Db, Instance, Instances, SkillRow, User};

// ---- K2, lines 246–264 ----

#[rustfmt::skip]
async fn skills_block_2(app: &app::App, thread: ThreadId, request: RunAgentInput, me: &User) -> Result<(), app::ApiError> {
    // HTTP 서버에 붙이기의 run 핸들러 안에서.
    let received = agui::receive(&app.runtime, &thread, &request, &me.author()).await?;

    // "/이름"으로 시작하는 메시지는 그 스킬을 고른 것이다. 메시지는 그대로 저장되어 있다.
    let picked = received
        .messages
        .first()
        .and_then(|m| m.text().strip_prefix('/').and_then(|rest| rest.split_whitespace().next()))
        .map(str::to_owned);

    for agent in app.db.responders(&thread, &received.messages).await? {
        let mut run = RunRequest::new(&thread, agent)
            .client_tools(received.client_tools.clone())
            .requested_by(me.author());
        if let Some(name) = &picked {
            run = run.skill(name); // 그 run의 지침에 본문이 든다
        }
        app.runtime.run(run).await?;
    }
    Ok(())
}

// ---- K6, lines 637–720 ----

#[rustfmt::skip]
mod tests_of_the_page {
    use serde_json::json;
    use std::time::Duration;
    use stonetread::prelude::*;
    use stonetread::{ErrorCode, Outcome};
    use stonetread::testing::{ScriptedToolset, ScriptedProvider};

    #[tokio::test]
    async fn toolset_tool_waits_for_approval() -> anyhow::Result<()> {
        // gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
        let notion = ScriptedToolset::new("notion")
            .tool("create_page", "Notion에 페이지를 만든다")
            .returns("create_page", json!({"url": "https://notion.example/p/1"}))
            .account("jiyoung@example.com")
            .account_owner(Author::user("jiyoung"));
        let provider = ScriptedProvider::new()
            .then_call("notion__create_page", json!({"title": "11월 15일 회의록"}))
            .then_text("페이지를 만들었습니다");
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("notes").model("scripted").toolset(notion.clone()).build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;
        let thread = ThreadId::generate();

        // 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
        let run = runtime
            .run(RunRequest::new(&thread, "notes")
                .message(Message::user("회의록을 Notion에 올려 줘").author("user:minsu")))
            .await?;
        let result = run.wait().await?;
        let Outcome::Interrupted(asks) = &result.outcome else {
            panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
        };
        assert_eq!(asks[0].toolset.as_deref(), Some("notion"));
        assert_eq!(notion.calls().len(), 0);

        // 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
        let refused = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("minsu")).await;
        assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
        assert_eq!(notion.calls().len(), 0);

        // 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
        let resumed = runtime.answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("jiyoung")).await?;
        let result = resumed.wait().await?;
        assert_eq!(result.text(), "페이지를 만들었습니다");
        assert_eq!(notion.calls().len(), 1);
        provider.assert_done(); // 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다

        runtime.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn model_reads_a_skill() -> anyhow::Result<()> {
        let provider = ScriptedProvider::new()
            .then_call("read_skill", json!({"name": "meeting-notes"}))
            .then_text("회의록을 정리했습니다");
        let skill = Skill::builder("meeting-notes").description("회의록을 쓰는 방법").body("결정, 할 일, 다음 회의 셋으로 나눠 쓴다.").build();
        let runtime = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(provider.clone())
            .agent(Agent::builder("notes").model("scripted").skill(skill).build()?)
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(1),
                ..stonetread::WorkerSettings::default()
            })
            .build()
            .await?;

        runtime
            .run(RunRequest::new(ThreadId::generate(), "notes")
                .message(Message::user("방금 회의 정리해 줘").author("user:minsu")))
            .await?
            .wait()
            .await?;

        // 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
        let requests = provider.requests();
        assert!(requests[0].instructions().contains("meeting-notes"));
        assert!(!requests[0].instructions().contains("다음 회의 셋으로"));
        assert!(requests[1].messages().iter().any(|m| m.text().contains("다음 회의 셋으로")));
        provider.assert_done();

        runtime.shutdown().await;
        Ok(())
    }
}

// ---- tests ----

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/skills/meeting-notes")
}

/// Instance 노트봇 (`instance:notes`) of the installed agent `assistant`, whose default skill is
/// the fixture's `meeting-notes`; the instance adds `glossary` (its body in the application's
/// database).
async fn notes_bot() -> (Db, Instance) {
    let db = Db::memory();
    db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
        .await;
    db.add_instance("notes", "노트봇", "scripted", "회의록을 남긴다.")
        .await;
    db.add_thread("t-n", "p1", ["user:minsu", "instance:notes"])
        .await;
    db.add_agent_skill_dir("assistant", fixture()).await;
    db.add_instance_skill(
        "notes",
        SkillRow {
            id: "skill-7".into(),
            name: "glossary".into(),
            description: "회사에서 쓰는 말과 줄임말. 낯선 말이 나오면 쓴다.".into(),
        },
        "# 용어\n\n- AN: Agent Navigator",
    )
    .await;
    let inst = db.active_instance("instance:notes").await.unwrap().unwrap();
    (db, inst)
}

/// 노트봇 with K1's skills, built as an application would complete line 121's `// ...`.
async fn notes_agent(db: &Db, inst: &Instance) -> Agent {
    let skills = Instances::new(db.clone()).skills_of(inst).await.unwrap();
    Agent::builder(inst.key())
        .name(&inst.name)
        .model("scripted")
        .skills(skills)
        .build()
        .unwrap()
}

async fn runtime(agent: Agent, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await
        .unwrap()
}

async fn ask(runtime: &Runtime, request: RunRequest) -> RunResult {
    runtime.run(request).await.unwrap().wait().await.unwrap()
}

fn asked(text: &str) -> RunRequest {
    RunRequest::new(ThreadId::from("t-n"), "instance:notes")
        .message(Message::user(text).author("user:minsu"))
}

fn end(model: &ScriptedProvider) {
    model.assert_done();
}

#[tokio::test]
async fn skills_from_a_directory_a_lazy_loader_and_a_preloaded_rule_reach_the_agent() {
    let (db, inst) = notes_bot().await;
    let skills = Instances::new(db.clone()).skills_of(&inst).await.unwrap();
    let names: Vec<&str> = skills.iter().map(Skill::name).collect();
    assert_eq!(
        names,
        ["glossary", "house-rules", "meeting-notes"],
        "one list, by name"
    );

    // Lines 117–124 give the model from `base`: the agent builds.
    let start = stonetread::testing::run_start("instance:notes", &ThreadId::from("t-n"));
    let base = db.agent(&inst.agent_id).await.unwrap();
    let agent = Instances::new(db.clone())
        .skills_block_1(&start, inst.clone(), base)
        .await
        .unwrap();
    assert_eq!(agent.skills().len(), 3);

    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({ "name": "glossary" }))
        .then_text("용어를 읽었습니다");
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    ask(&runtime, asked("AN이 뭐야?")).await;
    let instructions = model.requests()[0].instructions();
    assert!(
        instructions.contains("meeting-notes") && instructions.contains("glossary"),
        "{instructions}"
    );
    assert!(
        instructions.contains("사람의 연락처와 계좌 번호는 적지 않는다."),
        "house-rules is preloaded"
    );
    // The lazy body comes from the application's database when the model reads it.
    assert!(
        request_text(&model, 1).contains("AN: Agent Navigator"),
        "{}",
        request_text(&model, 1)
    );
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn a_picked_skill_puts_its_body_in_that_runs_instructions() -> Result<(), app::ApiError> {
    let (db, inst) = notes_bot().await;
    let model = ScriptedProvider::new().then_text("회의록을 정리했습니다");
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    let app = app::App {
        runtime: runtime.clone(),
        db: db.clone(),
    };
    let me = User {
        id: "user:minsu".into(),
        name: Some("민수".into()),
    };
    let thread = ThreadId::from("t-n");
    let request = support::request(
        &thread,
        json!([{ "id": "u1", "role": "user", "content": "/meeting-notes 방금 회의 정리해 줘" }]),
        json!([]),
        json!([]),
    );
    skills_block_2(&app, thread.clone(), request, &me).await?;
    support::wait_until("the run", || async { model.remaining() == 0 }).await;
    support::wait_idle_of(&runtime, &thread).await;
    let instructions = model.requests()[0].instructions();
    assert!(
        instructions.contains("결정, 할 일, 다음 회의 셋으로 나눠 쓴다."),
        "{instructions}"
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn a_picked_skill_the_agent_lacks_fails_the_run_with_skill_not_found() {
    let (db, inst) = notes_bot().await;
    let model = ScriptedProvider::new();
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    let result = ask(&runtime, asked("/minutes 정리해 줘").skill("minutes")).await;
    let Outcome::Failed(error) = &result.outcome else {
        panic!("{:?}", result.outcome)
    };
    assert_eq!(error.code(), ErrorCode::SkillNotFound);
    assert!(model.requests().is_empty());
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn read_skill_file_reads_a_listed_file() {
    let (db, inst) = notes_bot().await;
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({ "name": "meeting-notes" }))
        .then_call(
            "read_skill_file",
            json!({ "name": "meeting-notes", "path": "references/format.md" }),
        )
        .then_text("형식대로 썼습니다");
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    ask(&runtime, asked("방금 회의 정리해 줘")).await;
    assert!(
        request_text(&model, 1).contains("references/format.md"),
        "the file is listed"
    );
    assert!(
        request_text(&model, 2).contains("## 할 일"),
        "{}",
        request_text(&model, 2)
    );
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn a_second_miss_says_stop_looking() {
    let (db, inst) = notes_bot().await;
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({ "name": "minutes" }))
        .then_call(
            "read_skill_file",
            json!({ "name": "meeting-notes", "path": "references/template.md" }),
        )
        .then_text("찾지 못했습니다");
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    ask(&runtime, asked("회의록 양식으로 정리해 줘")).await;
    let first = request_text(&model, 1);
    assert!(
        first.contains("minutes") && first.contains("meeting-notes"),
        "{first}"
    );
    let second = request_text(&model, 2);
    assert!(
        second.contains("Not found again. Do not look for other names or paths"),
        "{second}"
    );
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn a_preloaded_skill_is_in_the_first_request_and_not_in_the_list() {
    let (db, inst) = notes_bot().await;
    let model = ScriptedProvider::new().then_text("네");
    let runtime = runtime(notes_agent(&db, &inst).await, &model).await;
    ask(&runtime, asked("안녕")).await;
    let instructions = model.requests()[0].instructions();
    assert!(instructions.contains("사람의 연락처와 계좌 번호는 적지 않는다."));
    let list = instructions.split("- glossary").nth(1).unwrap_or_default();
    assert!(!list.contains("- house-rules"), "{instructions}");
    runtime.shutdown().await;
    end(&model);
}

#[tokio::test]
async fn the_mcp_toolsets_of_the_page_build() {
    let (db, inst) = notes_bot().await;
    let notion = ConnectorRow {
        kind: "notion".into(),
        account: "jiyoung@example.com".into(),
        owner: "user:jiyoung".into(),
    };
    db.add_connector("notes", notion).await;
    db.add_connector(
        "notes",
        ConnectorRow {
            kind: "slack".into(),
            account: "x".into(),
            owner: "user:jiyoung".into(),
        },
    )
    .await;
    let toolsets = Instances::new(db.clone()).toolsets_of(&inst).await.unwrap();
    assert_eq!(toolsets.len(), 1, "only the Notion connector");
    assert_eq!(stonetread::Toolset::name(&toolsets[0]), "notion");
    assert_eq!(
        stonetread::Toolset::account(&toolsets[0]),
        Some("jiyoung@example.com")
    );

    let github = ConnectorRow {
        kind: "github".into(),
        account: "jiyoung".into(),
        owner: "user:jiyoung".into(),
    };
    let toolset = app::github_toolset(&db, &github).unwrap();
    assert_eq!(stonetread::Toolset::name(&toolset), "github");
}

#[test]
fn skill_approval_rejects_unstable_or_ambiguous_declarations() {
    let plain = Skill::builder("notes")
        .description("Notes")
        .body("Private")
        .build();
    let lazy = Skill::builder("notes")
        .description("Notes")
        .loader(|| async { Ok::<_, String>("Private".into()) })
        .build();
    let approval = Approval::new().remember_by_name();
    let build = |skill| Agent::builder("a").model("mock").skill(skill).build();
    for invalid in [
        plain.clone().approval(approval.clone()).preload(),
        plain.clone().pin_content(),
        plain.clone().approval(Approval::new()).pin_content(),
        plain
            .clone()
            .approval(Approval::new().remember("skill:{name}")),
        plain
            .clone()
            .approval(Approval::new().remember("x".repeat(96)))
            .pin_content(),
        plain.clone().revision("r1"),
        lazy.clone().approval(approval.clone()),
        lazy.clone().approval(approval.clone()).revision(" "),
        lazy.clone()
            .approval(approval.clone())
            .revision("r1")
            .pin_content(),
    ] {
        assert!(build(invalid).is_err());
    }
    let lazy = lazy.approval(approval.clone()).revision("r1");
    assert_eq!(lazy.revision_id(), Some("r1"));
    let agent = build(lazy).unwrap();
    assert_eq!(
        agent.permissions()[0].remember.as_ref().unwrap().key,
        "skill.notes"
    );
    let fixed = build(
        plain
            .approval(Approval::new().remember("x".repeat(95)))
            .pin_content(),
    )
    .unwrap();
    assert_eq!(
        fixed.permissions()[0].remember.as_ref().unwrap().key.len(),
        128
    );
}

#[test]
fn skill_permission_inventory_resolves_pinned_keys() {
    let build = |body| {
        let skill = Skill::builder("notes")
            .description("Notes")
            .body(body)
            .approval(Approval::new().remember_by_name().upto(Remember::Always))
            .pin_content()
            .build();
        Agent::builder("a")
            .model("mock")
            .skill(skill)
            .build()
            .unwrap()
    };
    let a = build("private");
    let b = build("updated");
    let entry = a.permissions().remove(0);
    assert_eq!(entry.source, PermissionSource::Skill);
    assert_eq!(entry.mode, PermissionMode::Approval);
    let remember = entry.remember.unwrap();
    let expected = format!(
        "skill.notes:{}",
        &a.skills()[0].fingerprint().unwrap()[..32]
    );
    assert_eq!(remember.key, expected);
    assert!(remember.matches_key(&expected));
    assert_eq!(remember.upto, Remember::Always);
    assert!(
        !b.permissions()[0]
            .remember
            .as_ref()
            .unwrap()
            .matches_key(&expected)
    );
}
