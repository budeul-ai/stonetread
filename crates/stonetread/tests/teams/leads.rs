//! Application-authorized task leads discovered after the worker started.
use super::{Arc, ClockOffset, Duration, Shared, TestDatabase, author};
use std::sync::atomic::{AtomicBool, Ordering};
use stonetread::{ErrorCode, ResolveError, RunStart, TaskStatus, callbacks::agent_resolver_fn};
use stonetread::{RuntimeBuilder, prelude::*, testing::ScriptedProvider};

fn builder(store: Shared, model: &ScriptedProvider) -> RuntimeBuilder {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent_resolver(agent_resolver_fn(|start: &RunStart| {
            let key = start.agent().clone();
            async move { Ok(Agent::builder(key).model("scripted").build()?) }
        }))
}

async fn admission_is_per_request(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new().then_text("One answer");
    let allow = Arc::new(AtomicBool::new(false));
    let enabled = allow.clone();
    let rt = builder(store, &model)
        .clock(clock)
        .task_lead_policy(move |thread, agent, by| {
            let enabled = enabled.clone();
            async move {
                tokio::task::yield_now().await;
                let allowed = enabled.load(Ordering::SeqCst)
                    && thread.as_str() == "room"
                    && agent.as_str() == "reader"
                    && by == author();
                Ok(allowed.then(|| Collaboration::new().max_tasks(1)))
            }
        })
        .build()
        .await
        .unwrap();
    let room = ThreadId::from("room");
    let by = author();
    let submit = || {
        rt.start_task(
            stonetread::TaskRequest::for_message(
                &room,
                "reader",
                &by,
                Message::user("Read").id("question"),
            )
            .options(TaskOptions::new()),
        )
    };
    assert!(submit().await.is_err());
    assert_eq!(rt.stored_messages(&room).await.unwrap().len(), 0);
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 0);

    allow.store(true, Ordering::SeqCst);
    let (first, retry) = tokio::join!(submit(), submit());
    let task = first.unwrap();
    assert_eq!(task.id(), retry.unwrap().id());
    let done = task.wait().await.unwrap();
    assert_eq!(done.result.as_deref(), Some("One answer"));
    assert_eq!(done.requested_by.as_deref(), Some(by.id()));
    assert_eq!(rt.stored_messages(&room).await.unwrap().len(), 1);
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 1);
    assert!(
        rt.start_task(stonetread::TaskRequest::new(
            &room, "reader", &by, "question", "Other"
        ))
        .await
        .is_err()
    );
    for (thread, key, who) in [
        (room.clone(), "reader", Author::user("lee")),
        (ThreadId::from("elsewhere"), "reader", by.clone()),
        (room.clone(), "writer", by.clone()),
    ] {
        assert!(
            rt.start_task(stonetread::TaskRequest::new(
                &thread, key, &who, "next", "Read"
            ))
            .await
            .is_err()
        );
    }
    allow.store(false, Ordering::SeqCst);
    assert!(submit().await.is_err());
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 1);
    rt.shutdown().await;
    model.assert_done();
}

// Kill the current-thread worker after the reservation commits, before its
// spawned scheduler can admit a run. Only a team sweep can find this work.
async fn recover_only_dynamic_leads(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new().then_text("Recovered");
    let rt = builder(store.clone(), &model)
        .clock(clock.clone())
        .task_lead_policy(|_, _, _| async { Ok(Some(Collaboration::new().max_tasks(1))) })
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "reader",
            &author(),
            "one",
            "Read",
        ))
        .await
        .unwrap();
    rt.test_control().kill().await;
    assert_eq!(task.snapshot().await.unwrap().status, TaskStatus::Queued);
    drop(rt);

    let rt = builder(store, &model)
        .clock(clock)
        .task_lead_policy(|_, _, _| async { Ok(None) })
        .build()
        .await
        .unwrap();
    rt.test_control().tick_sweep().await;
    let saved = rt.task_handle(&thread, task.id()).await.unwrap();
    assert_eq!(
        saved.wait().await.unwrap().result.as_deref(),
        Some("Recovered")
    );
    assert!(
        rt.start_task(stonetread::TaskRequest::new(
            &thread,
            "reader",
            &author(),
            "two",
            "Read"
        ))
        .await
        .is_err()
    );
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(admission_is_per_request, recover_only_dynamic_leads);

#[tokio::test]
async fn a_resolver_alone_cannot_enable_tasks() -> stonetread::Result<()> {
    let model = ScriptedProvider::new();
    let with_resolver = || builder(Arc::new(MemoryStore::new()), &model);
    let rt = with_resolver().build().await?;
    assert!(
        rt.start_task(stonetread::TaskRequest::new(
            &ThreadId::generate(),
            "reader",
            &author(),
            "one",
            "Read"
        ))
        .await
        .is_err()
    );
    rt.shutdown().await;
    let policy = |_, _, _| async { Ok(Some(Collaboration::new())) };
    for builder in [
        Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(Agent::builder("chat").model("scripted").build()?)
            .task_lead_policy(policy),
        with_resolver()
            .task_lead_policy(policy)
            .task_lead_policy(policy),
        with_resolver()
            .agent(
                Agent::builder("chat")
                    .model("scripted")
                    .background_agent("reader")
                    .build()?,
            )
            .task_lead_policy(policy),
    ] {
        assert!(matches!(builder.build().await, Err(e) if e.code() == ErrorCode::InvalidArgument));
    }
    Ok(())
}

#[tokio::test]
async fn fixed_keys_and_explicit_leads_never_use_the_fallback() -> stonetread::Result<()> {
    let model = ScriptedProvider::new().then_text("A").then_text("B");
    let rt = builder(Arc::new(MemoryStore::new()), &model)
        .agent(Agent::builder("chat").model("scripted").build()?)
        .agent(
            Agent::builder("fixed")
                .model("scripted")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .task_lead("known", Collaboration::new())
        .task_lead_policy(|_, key, _| async move {
            Ok((key.as_str() == "chat").then(Collaboration::new))
        })
        .build()
        .await?;
    let t = ThreadId::generate();
    assert!(
        rt.start_task(stonetread::TaskRequest::new(
            &t,
            "chat",
            &author(),
            "id",
            "Read"
        ))
        .await
        .is_err()
    );
    for key in ["fixed", "known"] {
        let task = rt
            .start_task(stonetread::TaskRequest::new(
                &t,
                key,
                &author(),
                key,
                "Read",
            ))
            .await?;
        assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    }
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn policy_errors_admit_neither_message_nor_task() -> stonetread::Result<()> {
    let rt = builder(Arc::new(MemoryStore::new()), &ScriptedProvider::new())
        .limits(stonetread::ExecutionLimits {
            hook_timeout: Some(Duration::from_millis(50)),
            ..stonetread::ExecutionLimits::default()
        })
        .task_lead_policy(|_, key, _| async move {
            match key.as_str() {
                "invalid" => Ok(Some(Collaboration::new().max_tasks(0))),
                "timeout" => std::future::pending().await,
                "panic" => panic!("policy failed"),
                _ => Err(ResolveError::new("policy unavailable")),
            }
        })
        .build()
        .await?;
    let t = ThreadId::generate();
    for (key, code) in [
        ("invalid", ErrorCode::InvalidArgument),
        ("timeout", ErrorCode::AgentSetupFailed),
        ("panic", ErrorCode::AgentSetupFailed),
        ("error", ErrorCode::AgentSetupFailed),
    ] {
        let result = rt
            .start_task(
                stonetread::TaskRequest::for_message(
                    &t,
                    key,
                    &author(),
                    Message::user("Read").id(key),
                )
                .options(TaskOptions::new()),
            )
            .await;
        assert!(matches!(result, Err(e) if e.code() == code));
    }
    assert_eq!(rt.stored_messages(&t).await?.len(), 0);
    assert_eq!(rt.tasks(&t).await?.len(), 0);
    rt.shutdown().await;
    Ok(())
}
