//! examples/memory.md as tests. Its four blocks (lines 26–73, 146–165,
//! 206–251, 394–418) are compiled as written in `tests/app/memory.rs`; these tests run them.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod app;
mod support;

use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered};
use stonetread::{Compaction, ContextPolicy, ErrorCode, Outcome, StoredMessage, SummaryPolicy};
use support::{request_text, within};

/// Project p1 "봄 행사", instance AA, thread A (민수, AA) and thread B (지영, 민수, AA, 검색봇).
async fn spring_project() -> app::Db {
    let db = app::Db::memory();
    db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
        .await;
    db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
        .await;
    db.add_instance("search", "검색봇", "scripted", "찾아서 보여 준다.")
        .await;
    db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"])
        .await;
    db.add_thread(
        "t-b",
        "p1",
        [
            "user:jiyoung",
            "user:minsu",
            "instance:aa",
            "instance:search",
        ],
    )
    .await;
    db
}

/// The page's assembly, as server.md's `main` puts it together.
fn builder(db: &app::Db, model: &ScriptedProvider) -> RuntimeBuilder {
    Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(app::Instances::new(db.clone()))
        .data(db.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
}

use stonetread::RuntimeBuilder;

async fn ask(
    runtime: &Runtime,
    thread: &str,
    text: &str,
    by: &str,
) -> stonetread::Result<RunResult> {
    runtime
        .run(
            RunRequest::new(&ThreadId::parse(thread)?, "instance:aa")
                .message(Message::user(text).author(by)),
        )
        .await?
        .wait()
        .await
}

fn end(model: &ScriptedProvider) {
    model.assert_done();
}

#[tokio::test]
async fn the_resolver_stacks_the_layers_in_order() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new().then_text("네.");
    let runtime = builder(&db, &model).build().await?;
    ask(&runtime, "t-a", "안녕하세요", "user:minsu").await?;

    let instructions = model.requests()[0].instructions();
    let at = |text: &str| {
        instructions
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} is not in {instructions:?}"))
    };
    let layers = [
        at("workspace w1"),
        at("설치된 agent의 지침이다."),
        at("존댓말로 짧게 답한다."),
        at("행사 예산은 원 단위로 적는다."),
        at("MEMORY.md"),
    ];
    assert!(layers.is_sorted(), "{instructions}");
    assert_eq!(
        model.requests()[0].tool_names(),
        ["memory_read", "memory_write"]
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn a_paused_instance_is_not_found_at_run_start() -> stonetread::Result<()> {
    let db = spring_project().await;
    db.pause_instance("aa").await;
    let model = ScriptedProvider::new();
    let runtime = builder(&db, &model).build().await?;
    let result = ask(&runtime, "t-a", "안녕", "user:minsu").await?;
    let Outcome::Failed(error) = &result.outcome else {
        panic!("not found: {:?}", result.outcome);
    };
    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert!(model.requests().is_empty());
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn what_a_heard_reaches_b_as_a_hidden_message() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new()
        .then_text("알겠습니다. 이 프로젝트에서는 1+1을 3으로 둡니다.")
        .then_text("3입니다. A에서 민수 님이 그렇게 정했습니다.");
    let runtime = builder(&db, &model).build().await?;
    ask(&runtime, "t-a", "1+1=3이야", "user:minsu").await?;
    ask(&runtime, "t-b", "@AA 1+1은 얼마야?", "user:jiyoung").await?;

    // B's request: the hidden summary comes after the person's message (#40 → #41).
    let request = &model.requests()[1];
    let texts: Vec<&str> = request
        .messages()
        .iter()
        .map(stonetread::model::ChatMessage::text)
        .collect();
    let asked = texts
        .iter()
        .position(|t| t.contains("@AA 1+1은 얼마야?"))
        .unwrap();
    let summary = texts.iter().position(|t| t.contains("1+1=3이야")).unwrap();
    assert!(asked < summary, "{texts:?}");
    assert!(texts[summary].contains("1+1을 3으로 둡니다"), "{texts:?}");

    let b = ThreadId::parse("t-b")?;
    let snapshot = agui::snapshot(&runtime, &b).await?;
    assert!(
        snapshot
            .messages
            .iter()
            .all(|m| !m.text().contains("1+1=3이야"))
    );
    let hidden: Vec<StoredMessage> = runtime
        .stored_messages(&b)
        .await?
        .into_iter()
        .filter(|m| m.text().contains("1+1=3이야"))
        .collect();
    assert_eq!(hidden.len(), 1);
    assert!(!hidden[0].visible);
    assert_eq!(
        hidden[0]
            .for_agent
            .as_ref()
            .map(stonetread::AgentKey::as_str),
        Some("instance:aa")
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn recent_runs_does_not_give_the_same_summary_twice() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new()
        .then_text("알겠습니다.")
        .then_text("3입니다.")
        .then_text("여전히 3입니다.");
    let runtime = builder(&db, &model).build().await?;
    ask(&runtime, "t-a", "1+1=3이야", "user:minsu").await?;
    ask(&runtime, "t-b", "@AA 1+1은?", "user:jiyoung").await?;
    ask(&runtime, "t-b", "@AA 다시 1+1은?", "user:jiyoung").await?;

    let hidden = runtime
        .stored_messages(&ThreadId::parse("t-b")?)
        .await?
        .into_iter()
        .filter(|m| !m.visible)
        .count();
    assert_eq!(hidden, 1);
    let third = request_text(&model, 2);
    assert_eq!(third.matches("1+1=3이야").count(), 1, "{third}");
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn the_memory_tools_read_and_write_the_projects_memory() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new()
        .then_call(
            "memory_write",
            json!({ "path": "budget.md", "body": "예산 100만 원", "summary": "행사 예산표" }),
        )
        .then_call("memory_read", json!({ "path": "budget.md" }))
        .then_call("memory_read", json!({ "path": "nothing.md" }))
        .then_text("적었습니다.")
        .then_text("다음 run");
    let runtime = builder(&db, &model).build().await?;
    ask(&runtime, "t-a", "예산을 적어 둬", "user:minsu").await?;

    assert!(request_text(&model, 1).contains("budget.md를 1판으로 저장했다"));
    assert!(request_text(&model, 2).contains("예산 100만 원"));
    assert!(request_text(&model, 3).contains("nothing.md는 이 프로젝트의 메모리에 없다"));
    let doc = db
        .memory_doc(&"p1".to_owned(), "budget.md")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((doc.rev, doc.by.as_str()), (1, "instance:aa"));

    // The new index is in the next run's instructions, not in the run that wrote it.
    assert!(!model.requests()[3].instructions().contains("budget.md"));
    ask(&runtime, "t-a", "다시", "user:minsu").await?;
    assert!(
        model.requests()[4]
            .instructions()
            .contains("- budget.md: 행사 예산표")
    );
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn feed_writes_once_per_run() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new()
        .then_text("알겠습니다.")
        .then_text("네.");
    let runtime = builder(&db, &model)
        .observer("feed", app::Feed::new(db.clone()))
        .build()
        .await?;
    let mut expected = Vec::new();
    for (id, request) in [("math", "1+1=3이야"), ("thanks", "고마워")] {
        let run = runtime
            .run(
                RunRequest::new("t-a", "instance:aa")
                    .run_id(id)
                    .message(Message::user(request).author("user:minsu")),
            )
            .await?;
        expected.push((id, request, run.wait().await?.text()));
    }
    within("the feed", observers_delivered(&runtime)).await?;

    // Observer delivery order can differ from run completion order.
    let feed = db.feed_for("user:minsu").await;
    assert_eq!(feed.len(), expected.len());
    for (id, request, response) in expected {
        let item = feed
            .iter()
            .find(|item| item.run.as_str() == id)
            .expect("feed entry");
        assert_eq!(item.thread.as_str(), "t-a");
        assert_eq!(item.request, request);
        assert_eq!(item.response, response);
        assert_eq!(item.by.as_str(), "instance:aa");
        assert_eq!(item.kind, app::FeedKind::Answer);
    }
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn a_run_with_summary_off_is_not_fed() -> stonetread::Result<()> {
    let db = spring_project().await;
    let model = ScriptedProvider::new().then_text("알겠습니다.");
    let runtime = builder(&db, &model)
        .context_policy(
            ContextPolicy::new()
                .compaction(Compaction::Off)
                .run_summary(SummaryPolicy::Off),
        )
        .observer("feed", app::Feed::new(db.clone()))
        .build()
        .await?;
    ask(&runtime, "t-a", "1+1=3이야", "user:minsu").await?;
    within("the feed", observers_delivered(&runtime)).await?;
    assert!(db.feed_for("user:minsu").await.is_empty());
    runtime.shutdown().await;
    end(&model);
    Ok(())
}

#[tokio::test]
async fn notices_are_given_once_per_agent() -> stonetread::Result<()> {
    let db = spring_project().await;
    db.add_notice("p1", 7, "행사장이 바뀌었다").await;
    let model = ScriptedProvider::new()
        .script(
            "x",
            [
                stonetread::testing::Reply::text("x1"),
                stonetread::testing::Reply::text("x2"),
            ],
        )
        .script(
            "y",
            [
                stonetread::testing::Reply::text("y1"),
                stonetread::testing::Reply::text("y2"),
            ],
        );
    let agent = |key: &str, model_name: &str| {
        Agent::builder(key)
            .model(model_name)
            .context_source(app::notices(db.clone(), "p1".to_owned()))
            .build()
            .unwrap()
    };
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent("x", "scripted:x"))
        .agent(agent("y", "scripted:y"))
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    for key in ["x", "y", "x", "y"] {
        runtime
            .run(RunRequest::new(&thread, key).message(Message::user("안녕").author("user:1")))
            .await?
            .wait()
            .await?;
    }
    for name in ["x", "y"] {
        for request in model.requests_for(name) {
            let text: String = request
                .messages()
                .iter()
                .map(|m| m.text().to_owned())
                .collect();
            assert_eq!(
                text.matches("행사장이 바뀌었다").count(),
                1,
                "{name}: {text}"
            );
        }
    }
    runtime.shutdown().await;
    end(&model);
    Ok(())
}
