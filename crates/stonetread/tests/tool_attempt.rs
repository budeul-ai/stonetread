//! An executing tool can check its own dispatch, including on a new worker.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, tool_context};
use stonetread::{
    AllowedBy, IntoStore, Store, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing,
    ToolsetOutput, ToolsetTool,
};
use stonetread::{
    GrantQuery, NewGrant, Outcome, QuestionKind, Remember, TaskStatus, ToolAttempt, ToolInvocation,
    ToolTarget,
    dispatch::{DispatchPlan, DispatchStatus},
    task::TaskEvent,
};
use stonetread_store::testing::TestDatabase;

#[path = "tool_attempt/history.rs"]
mod history;

const NAME: &str = "reserve";
fn owner() -> Author {
    Author::user("pat")
}
fn input() -> Value {
    json!({"locker": "locker-private", "slot": [2, 3]})
}

#[derive(Default, Clone)]
struct Trace(Arc<Mutex<Vec<(ToolContext, ToolAttempt)>>>);

impl Trace {
    fn tool(&self) -> Tool {
        let log = self.clone();
        Tool::builder(NAME)
            .input_schema(json!({"type":"object"}))
            .function(move |cx, args| {
                let log = log.clone();
                async move {
                    let attempt = cx.inspect_attempt(NAME, &args).await?;
                    assert_eq!(cx.inspect_admission(NAME, &args).await?, attempt.admission);
                    for (name, wrong) in
                        [("unlock", args.clone()), (NAME, json!({"locker":"other"}))]
                    {
                        assert!(cx.inspect_admission(name, &wrong).await.is_err());
                        let error = cx.inspect_attempt(name, &wrong).await.unwrap_err();
                        assert!(!error.message().contains("locker"));
                    }
                    assert!(!format!("{attempt:?}").contains("locker-private"));
                    log.0.lock().unwrap().push((cx.clone(), attempt));
                    if args == input() && !attempt.prior_unknown && attempt.admission.retries == 0 {
                        cx.forbid_unknown_retry();
                        Err(ToolError::unknown("lost receipt"))
                    } else {
                        Ok("no new booking")
                    }
                }
            })
            .with_target(ToolTarget::new("station", "site-1").unwrap())
    }

    fn attempts(&self) -> Vec<ToolAttempt> {
        self.0.lock().unwrap().iter().map(|x| x.1).collect()
    }
}

fn runtime(
    store: impl IntoStore,
    script: &ScriptedProvider,
    agent: Agent,
) -> stonetread::RuntimeBuilder {
    Runtime::builder()
        .store(store)
        .agent(agent)
        .model_provider(script.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
}

fn request(thread: &ThreadId) -> RunRequest {
    RunRequest::new(thread, "desk")
        .requested_by(owner())
        .message(Message::user("Check my booking").author(owner()))
}

#[tokio::test]
async fn a_new_request_in_the_same_thread_is_separate() -> anyhow::Result<()> {
    let log = Trace::default();
    let model = ScriptedProvider::new()
        .then_call(NAME, input())
        .then_call(NAME, json!({"locker":"locker-private","slot":[3,2]}))
        .then_call(NAME, input())
        .then_text("First")
        .then_call(NAME, input())
        .then_text("Second");
    let agent = Agent::builder("desk")
        .model("scripted")
        .tool(log.tool().open())
        .build()?;
    let rt = runtime(MemoryStore::new(), &model, agent).build().await?;
    let thread = ThreadId::generate();
    for _ in 0..2 {
        assert_eq!(
            rt.run(request(&thread)).await?.wait().await?.outcome,
            Outcome::Succeeded
        );
    }
    let seen = log.attempts();
    assert_eq!(
        seen.iter().map(|a| a.prior_unknown).collect::<Vec<_>>(),
        [false, false, true, false]
    );
    assert!(
        seen.iter()
            .all(|a| a.admission.allowed_by == AllowedBy::Gate
                && a.admission.retries == 0
                && a.admission.grant_id.is_none())
    );
    let saved = log.0.lock().unwrap()[0].0.clone();
    assert!(saved.inspect_attempt(NAME, &input()).await.is_err());
    assert!(saved.inspect_admission(NAME, &input()).await.is_err());
    let fake = tool_context("desk")
        .thread(&thread)
        .run(saved.run_id())
        .tool_call(saved.tool_call_id())
        .requested_by(owner())
        .build();
    assert!(fake.inspect_attempt(NAME, &input()).await.is_err());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_automatic_retry_is_the_same_call() -> anyhow::Result<()> {
    retry(false).await
}

#[tokio::test]
async fn an_approved_retry_on_a_later_carrier_is_the_same_call() -> anyhow::Result<()> {
    retry(true).await
}

async fn retry(ask: bool) -> anyhow::Result<()> {
    let log = Trace::default();
    let seen = log.clone();
    let tool = Tool::builder(NAME).function(move |cx, args| {
        let log = seen.clone();
        async move {
            let info = cx.inspect_attempt(NAME, &args).await?;
            log.0.lock().unwrap().push((cx, info));
            if info.admission.retries == 0 {
                Err(ToolError::unknown("lost receipt"))
            } else {
                Ok("recovered")
            }
        }
    });
    let tool = if ask {
        tool.approval()
    } else {
        tool.idempotent().open()
    };
    let model = ScriptedProvider::new()
        .then_call(NAME, json!({}))
        .then_text("Done");
    let rt = runtime(
        MemoryStore::new(),
        &model,
        Agent::builder("desk")
            .model("scripted")
            .tool(tool)
            .build()?,
    )
    .build()
    .await?;
    let thread = ThreadId::generate();
    let mut result = rt.run(request(&thread)).await?.wait().await?;
    if ask {
        for kind in [QuestionKind::Approval, QuestionKind::Retry] {
            let Outcome::Interrupted(asks) = &result.outcome else {
                panic!("expected {kind:?}")
            };
            assert_eq!(asks[0].kind, kind);
            result = rt
                .answer(&thread, [Answer::approve(&asks[0].id)], &owner())
                .await?
                .wait()
                .await?;
        }
    }
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(
        log.attempts()
            .iter()
            .map(|a| (a.admission.retries, a.prior_unknown))
            .collect::<Vec<_>>(),
        [(0, false), (1, false)]
    );
    {
        let calls = log.0.lock().unwrap();
        assert_eq!(calls[0].0.tool_call_id(), calls[1].0.tool_call_id());
        assert_eq!(calls[0].0.run_id() != calls[1].0.run_id(), ask);
        assert!(
            calls
                .iter()
                .all(|(_, a)| (a.admission.allowed_by == AllowedBy::Approval) == ask)
        );
    }
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn inspection_does_not_renew_a_grant_or_outlive_a_cancelled_dispatch() -> anyhow::Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let tool = Tool::builder(NAME)
        .function(move |cx, _| {
            tx.send(cx.clone()).unwrap();
            async move {
                cx.cancelled().await;
                Err::<String, _>(ToolError::stopped("cancelled"))
            }
        })
        .gate(|_, _| PermissionDecision::approval("Reserve?").remember("locker"));
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(Agent::builder("desk").tool_only().tool(tool).build()?)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let grant = rt
        .grant(
            NewGrant::new("desk", "locker")
                .requested_by(owner())
                .granted_by(owner())
                .every_thread(),
        )
        .await?;
    let input = ToolInvocation::new("locker-7", "desk", owner(), NAME, json!({}))?;
    let run = rt.invoke_tool(input).await?;
    let cx = tokio::time::timeout(Duration::from_secs(8), rx.recv())
        .await?
        .unwrap();
    cx.recheck_grant().await.unwrap();
    rt.revoke_grant(grant.id, &owner()).await?;
    let info = cx.inspect_attempt(NAME, &json!({})).await.unwrap();
    assert_eq!(
        (info.admission.allowed_by, info.admission.grant_id),
        (AllowedBy::Grant, Some(grant.id))
    );
    assert!(cx.recheck_grant().await.is_err());
    run.cancel().await?;
    tokio::time::timeout(Duration::from_secs(8), cx.cancelled()).await?;
    assert!(
        cx.inspect_attempt(NAME, &json!({}))
            .await
            .unwrap_err()
            .is_stopped()
    );
    run.wait().await?;
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn approval_after_restart_and_a_grant_identify_different_starts() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    Box::pin(check_restart(store.clone(), store)).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql_attempt_and_grant_survive_an_independent_runtime() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_dispatch_proof").await else {
        return Ok(());
    };
    Box::pin(check_restart(db.store(), db.second_store().await)).await
}

async fn check_restart(store: impl IntoStore, reopened: impl IntoStore) -> anyhow::Result<()> {
    let log = Trace::default();
    let model = ScriptedProvider::new()
        .then_call(NAME, input())
        .then_call(NAME, input())
        .then_text("Done");
    let agent = Agent::builder("desk")
        .model("scripted")
        .tool(
            log.tool()
                .gate(|_, _| PermissionDecision::approval("Reserve?").remember("locker")),
        )
        .build()?;
    let thread = ThreadId::generate();
    let first = runtime(store, &model, agent.clone()).build().await?;
    let started = first.run(request(&thread)).await?;
    let Outcome::Interrupted(asks) = started.wait().await?.outcome else {
        panic!("expected an approval")
    };
    assert_eq!(log.attempts().len(), 0);
    first.shutdown().await;
    let second = runtime(reopened, &model, agent).build().await?;
    let next = second
        .answer(
            &thread,
            [Answer::approve(&asks[0].id).remember(Remember::Thread)],
            &owner(),
        )
        .await?;
    assert_ne!(next.run_id, started.run_id);
    assert_eq!(next.wait().await?.outcome, Outcome::Succeeded);
    let grant = second
        .grants(GrantQuery::new().thread(&thread))
        .await?
        .remove(0);
    let actual = log
        .attempts()
        .into_iter()
        .map(|a| {
            (
                a.admission.allowed_by,
                a.admission.grant_id,
                a.prior_unknown,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            (AllowedBy::Approval, None, false),
            (AllowedBy::Grant, Some(grant.id), true)
        ]
    );
    second.revoke_grant(grant.id, &owner()).await?;
    second.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_team_event_sees_the_prior_turn_but_a_new_task_on_the_instance_does_not()
-> anyhow::Result<()> {
    check_turns(MemoryStore::new()).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql_reusing_an_instance_starts_a_new_task_history() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_dispatch_tasks").await else {
        return Ok(());
    };
    check_turns(db.store()).await
}

async fn check_turns(store: impl IntoStore) -> anyhow::Result<()> {
    let log = Trace::default();
    let pause = Pause::new();
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
        )
    };
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"desk","task":"Reserve a locker."}),
                ),
                wait(),
            ],
        )
        .script(
            "desk",
            [
                Reply::call(NAME, input()),
                Reply::text("Checking").pause_after(0, pause.clone()),
                Reply::call(NAME, input()),
                Reply::text("Waiting for confirmation"),
                Reply::call(NAME, input()),
                Reply::text("New assignment"),
            ],
        );
    let lead = Agent::builder("lead")
        .model("scripted:lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("desk").description("Manage bookings."))
        .build()?;
    let desk = Agent::builder("desk")
        .model("scripted:desk")
        .tool(log.tool().open())
        .build()?;
    let rt = runtime(store, &model, lead).agent(desk).build().await?;
    let thread = ThreadId::generate();
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "lead",
            &owner(),
            "station",
            "Open",
        ))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    let child = rt
        .tasks(&thread)
        .await?
        .into_iter()
        .find(|t| t.agent == "desk")
        .unwrap();
    let original = rt.task_handle(&thread, &child.id).await?;
    original
        .deliver_event(&owner(), TaskEvent::new("locker", "e1", "audit")?)
        .await?;
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":child.instance_id,"task":"Another booking."}),
        ),
    );
    model.queue_for("lead", wait());
    model.queue_for("lead", Reply::text("Ready"));
    pause.release();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(15), task.wait())
            .await??
            .status,
        TaskStatus::Completed
    );
    let turns = log.attempts();
    assert_eq!(
        turns.iter().map(|a| a.prior_unknown).collect::<Vec<_>>(),
        [false, true, false]
    );
    let tasks = rt.tasks(&thread).await?;
    assert_eq!(
        tasks
            .iter()
            .filter(|t| t.instance_id == child.instance_id)
            .count(),
        2
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_late_nonblocking_reply_continues_only_the_turn_that_asked() -> anyhow::Result<()> {
    late_reply(MemoryStore::new()).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql_inspects_the_reader_after_its_dispatch_finishes() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_late_reader").await else {
        return Ok(());
    };
    late_reply(db.store()).await
}

async fn late_reply(store: impl IntoStore) -> anyhow::Result<()> {
    let log = Trace::default();
    let model = ScriptedProvider::new()
        .then_call(NAME, input())
        .then_call(
            "ask_user",
            json!({"question":"Which entrance?", "wait":false}),
        )
        .then_text("Question posted")
        .then_call(NAME, input())
        .then_text("Separate request")
        .then_call(NAME, input())
        .then_text("Check the first request");
    let agent = Agent::builder("desk")
        .model("scripted")
        .tool(log.tool().open())
        .tool(stonetread::tools::ask_user())
        .build()?;
    let rt = runtime(store, &model, agent).build().await?;
    let thread = ThreadId::generate();
    let who = owner();
    for id in ["one", "two"] {
        let dispatch = rt
            .dispatch(
                &thread,
                Message::user("Lookup").id(id).author(&who),
                DispatchPlan::start("desk"),
            )
            .await?;
        assert_eq!(dispatch.wait().await?.status, DispatchStatus::Succeeded);
    }
    let questions = agui::snapshot(&rt, &thread).await?.pending_questions;
    assert_eq!(questions.len(), 1);
    assert!(!questions[0].blocking);
    let reader = rt
        .answer(
            &thread,
            [Answer::reply(&questions[0].id, json!("North"))],
            &who,
        )
        .await?;
    assert_eq!(reader.wait().await?.outcome, Outcome::Succeeded);
    rt.shutdown().await;
    model.assert_done();
    assert_eq!(
        log.attempts()
            .iter()
            .map(|a| a.prior_unknown)
            .collect::<Vec<_>>(),
        [false, false, true]
    );
    Ok(())
}
