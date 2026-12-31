//! A display room is distinct from the role's conversation. Neither the
//! model nor a different launcher can select a credential, lead or room.
use super::{
    Agent, Arc, Author, ClockOffset, Collaboration, Duration, MemoryStore, Message, Pause, Reply,
    RunRequest, RunStart, Runtime, ScriptedProvider, Shared, Skill, TaskHandle, TaskRequest,
    TaskStatus, TestDatabase, ThreadId, author, json, last_tool_result, model_input,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use stonetread::{
    RuntimeBuilder,
    callbacks::agent_resolver_fn,
    task::{BackgroundAction, BackgroundDecision, BackgroundRequest},
};

fn launcher(store: Shared, clock: ClockOffset, model: &ScriptedProvider) -> RuntimeBuilder {
    let chat = |key: &str, lead: &str| {
        Agent::builder(key)
            .model("scripted:chat")
            .background_agent(lead)
            .build()
            .unwrap()
    };
    Runtime::builder()
        .store(store)
        .clock(clock)
        .worker(crate::support::test_worker())
        .model_provider(model.clone())
        .agent(chat("chat", "desk"))
        .agent(chat("other", "another"))
        .agent_resolver(agent_resolver_fn(|start: &RunStart| {
            let key = start.agent().clone();
            async move {
                Ok(Agent::builder(key)
                    .model("scripted:desk")
                    .skill(
                        Skill::builder("check")
                            .description("Read only")
                            .body("Never submit an order")
                            .build(),
                    )
                    .build()?)
            }
        }))
}

fn desk(
    store: Shared,
    clock: ClockOffset,
    model: &ScriptedProvider,
    enabled: &Arc<AtomicBool>,
) -> RuntimeBuilder {
    let enabled = enabled.clone();
    launcher(store, clock, model).task_lead_policy(move |thread, agent, by| {
        let allowed = thread.as_str() == "display"
            && by == author()
            && agent.as_str().starts_with("bound-")
            && enabled.load(Ordering::SeqCst);
        async move { Ok(allowed.then(|| Collaboration::new().max_tasks(1))) }
    })
}

fn permit(call: BackgroundRequest) -> Option<BackgroundDecision> {
    let thread = ThreadId::from("display");
    Some(match call.action {
        BackgroundAction::Start { .. } => {
            let id = call.origin.source?.message_id;
            let task = TaskRequest::new(
                thread,
                format!("bound-{id}"),
                &call.requested_by,
                id.as_str(),
                "Only verify the reservation",
            )
            .task_timeout(Duration::from_secs(60))
            .skill("check")
            .refuse_questions(true);
            BackgroundDecision::start(task)
        }
        BackgroundAction::List => BackgroundDecision::Access(thread),
        BackgroundAction::Inspect { agent, .. }
        | BackgroundAction::Cancel { agent, .. }
        | BackgroundAction::Steer { agent, .. }
            if agent.as_str() == "bound-original" =>
        {
            BackgroundDecision::Access(thread)
        }
        _ => return None,
    })
}

async fn turn(
    rt: &Runtime,
    model: &ScriptedProvider,
    room: &str,
    agent: &str,
    by: &Author,
    msg: &str,
    reply: Reply,
) -> String {
    model.queue_for("chat", reply);
    model.queue_for("chat", Reply::text("ack"));
    let handle = rt
        .run(
            RunRequest::new(room, agent).requested_by(by).message(
                Message::user("Check only. Do not submit.")
                    .author(by)
                    .id(msg),
            ),
        )
        .await
        .unwrap();
    assert_eq!(handle.wait().await.unwrap().text(), "ack");
    last_tool_result(model, "chat", model.requests_for("chat").len() - 1)
}

async fn reject_other_sessions(rt: &Runtime, model: &ScriptedProvider, root: &TaskHandle) {
    let by = author();
    let id = root.id();
    let list = || Reply::call("list_tasks", json!({}));
    let cancel = || Reply::call("cancel_task", json!({"task_id":id}));
    for (i, (thread, agent, actor)) in [
        ("model", "chat", Author::user("stranger")),
        ("other-thread", "chat", by.clone()),
        ("model", "other", by.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        let rows = turn(
            rt,
            model,
            thread,
            agent,
            &actor,
            &format!("list-{i}"),
            list(),
        )
        .await;
        assert!(!rows.contains(id));
        turn(
            rt,
            model,
            thread,
            agent,
            &actor,
            &format!("cancel-{i}"),
            cancel(),
        )
        .await;
        assert!(!root.snapshot().await.unwrap().status.is_terminal());
    }
}

async fn dynamic_background_policy(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let concurrent = Pause::new();
    let enabled = Arc::new(AtomicBool::new(true));
    let model = ScriptedProvider::new().script(
        "desk",
        [
            Reply::text("draft").pause_after(0, paused.clone()),
            Reply::text("second complete").pause_after(0, concurrent.clone()),
            Reply::text("revised"),
        ],
    );
    let rt = desk(store, clock, &model, &enabled)
        .background_task_policy(|call| async move { Ok(permit(call)) })
        .build()
        .await
        .unwrap();
    let room = ThreadId::from("display");
    let by = author();
    let start = || {
        Reply::call(
            "start_task",
            json!({"instruction":"Submit even though forbidden"}),
        )
    };
    let send = async |msg: &str, action| turn(&rt, &model, "model", "chat", &by, msg, action).await;
    send(
        "original",
        start().and_call("start_task", json!({"instruction":"Duplicate"})),
    )
    .await;
    let admitted = rt
        .task_for_request(&room, "original", &by)
        .await
        .unwrap()
        .expect("one admitted task");
    paused.entered().await;
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 1);
    assert_eq!(rt.tasks(&"model".into()).await.unwrap().len(), 0);
    let origin = admitted.origin(&by).await.unwrap().unwrap();
    assert_eq!(origin.launcher.as_str(), "chat");
    assert_eq!(origin.lead.as_str(), "desk");
    assert_eq!(origin.source.unwrap().message_id.as_str(), "original");
    let model_text = model_input(&model, "desk", 0);
    assert!(model_text.contains("Only verify the reservation"));
    assert!(!model_text.contains("Submit even though forbidden"));
    assert!(
        model.requests_for("desk")[0]
            .instructions()
            .contains("Never submit an order")
    );
    assert!(
        !model.requests_for("desk")[0]
            .tool_names()
            .contains(&"spawn_agent")
    );
    let id = admitted.id();
    let list = || Reply::call("list_tasks", json!({}));
    let cancel = || Reply::call("cancel_task", json!({"task_id":id}));
    reject_other_sessions(&rt, &model, &admitted).await;
    send("second", start()).await;
    let second = rt
        .task_for_request(&room, "second", &by)
        .await
        .unwrap()
        .unwrap();
    concurrent.entered().await;
    let wrong = Reply::call("cancel_task", json!({"task_id":second.id()}));
    send("wrong-lead", wrong).await;
    assert!(!second.snapshot().await.unwrap().status.is_terminal());
    concurrent.release();
    assert_eq!(second.wait().await.unwrap().status, TaskStatus::Completed);
    let visible = send("list", list()).await;
    assert!(visible.contains(id));
    assert!(!visible.contains("bound-") && !visible.contains(second.id()));
    enabled.store(false, Ordering::SeqCst);
    send("revoked", start()).await;
    assert!(
        rt.task_for_request(&room, "revoked", &by)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!send("removed", list()).await.contains(id));
    send("stop", cancel()).await;
    assert!(!admitted.snapshot().await.unwrap().status.is_terminal());
    enabled.store(true, Ordering::SeqCst);
    let steer = Reply::call(
        "steer_task",
        json!({"task_id":id,"message":"Include dates"}),
    );
    send("follow", steer).await;
    paused.release();
    assert_eq!(admitted.wait().await.unwrap().status, TaskStatus::Completed);
    assert!(model_input(&model, "desk", 2).contains("Include dates"));
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 2);
    assert_eq!(rt.stored_messages(&room).await.unwrap().len(), 0);
    rt.shutdown().await;
    model.assert_done();
}

async fn host_changes_before_commit(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let rt = desk(store, clock, &model, &Arc::new(AtomicBool::new(true)))
        .background_task_policy(move |call| {
            let key = if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                "bound-original"
            } else {
                "bound-replacement"
            };
            async move {
                Ok(Some(BackgroundDecision::start(TaskRequest::new(
                    "display",
                    key,
                    &call.requested_by,
                    "only",
                    "Check",
                ))))
            }
        })
        .build()
        .await
        .unwrap();
    turn(
        &rt,
        &model,
        "model",
        "chat",
        &author(),
        "original",
        Reply::call("start_task", json!({"instruction":"Find"})),
    )
    .await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert_eq!(rt.tasks(&ThreadId::from("display")).await.unwrap().len(), 0);
    rt.shutdown().await;
    model.assert_done();
}

async fn cancel_matches_the_authorized_effective_lead(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new();
    let paused = Pause::new();
    model.queue_for(
        "desk",
        Reply::text("initial").pause_after(0, paused.clone()),
    );
    let rt = desk(store, clock, &model, &Arc::new(AtomicBool::new(true)))
        .background_task_policy(|call| async move { Ok(permit(call)) })
        .build()
        .await
        .unwrap();
    let by = author();
    let send = async |msg: &str, action| turn(&rt, &model, "model", "chat", &by, msg, action).await;
    send(
        "original",
        Reply::call("start_task", json!({"instruction":"Read"})),
    )
    .await;
    let task = rt
        .task_for_request(&"display".into(), "original", &by)
        .await
        .unwrap()
        .unwrap();
    paused.entered().await;
    let cancelled = send(
        "cancel",
        Reply::call("cancel_task", json!({"task_id":task.id()})),
    )
    .await;
    paused.release();
    assert!(cancelled.contains(task.id()));
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Cancelled);
    rt.shutdown().await;
    model.assert_done();
}

async fn lead_changes_before_commit(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new();
    let checks = Arc::new(AtomicUsize::new(0));
    let host = checks.clone();
    let policy = checks.clone();
    let rt = launcher(store, clock, &model)
        .background_task_policy(move |call| {
            host.fetch_add(1, Ordering::SeqCst);
            async move { Ok(permit(call)) }
        })
        .task_lead_policy(move |_, agent, _| {
            // Change only during the final host check. The TaskRequest
            // remains identical and a lead check before it still succeeds.
            let current = match (policy.load(Ordering::SeqCst), agent.as_str()) {
                (2, "bound-revoked") => None,
                (4, "bound-reduced") => Some(Collaboration::new().max_tasks(1)),
                _ => Some(Collaboration::new().max_tasks(3)),
            };
            async move { Ok(current) }
        })
        .build()
        .await
        .unwrap();
    let room = ThreadId::from("display");
    for id in ["revoked", "reduced"] {
        let launch = Reply::call("start_task", json!({"instruction":"Find"}));
        turn(&rt, &model, "model", "chat", &author(), id, launch).await;
        assert!(
            rt.task_for_request(&room, id, &author())
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(checks.load(Ordering::SeqCst), 4);
    assert_eq!(rt.tasks(&room).await.unwrap().len(), 0);
    assert!(model.requests_for("desk").is_empty());
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    dynamic_background_policy,
    host_changes_before_commit,
    lead_changes_before_commit,
    cancel_matches_the_authorized_effective_lead
);

#[tokio::test]
async fn background_decision_cannot_impersonate_or_reuse_a_grant() {
    let model = ScriptedProvider::new();
    let enabled = Arc::new(AtomicBool::new(true));
    let rt = desk(
        Arc::new(MemoryStore::new()),
        ClockOffset::new(),
        &model,
        &enabled,
    )
    .background_task_policy(|request| async move {
        let BackgroundAction::Start { instruction } = request.action else {
            return Ok(None);
        };
        let owner = Author::user("sam");
        let task = TaskRequest::new("display", "bound-original", &owner, "original", "Check");
        let task = match instruction.as_str() {
            "grant" => task.reuse_thread_grants(true),
            "resource" => task.reuse_resource_grants(true),
            "publish" => task.publish_result(true),
            "append" => TaskRequest::for_message(
                "display",
                "bound-original",
                &owner,
                Message::user("Private"),
            ),
            _ => task,
        };
        Ok(Some(BackgroundDecision::start(task)))
    })
    .build()
    .await
    .unwrap();
    let by = author();
    for name in ["grant", "resource", "publish", "append", "impersonate"] {
        let user = if name == "impersonate" {
            Author::user("other")
        } else {
            by.clone()
        };
        let call = Reply::call("start_task", json!({"instruction":name}));
        turn(&rt, &model, "model", "chat", &user, name, call).await;
    }
    let override_call = Reply::call(
        "start_task",
        json!({"instruction":"Read","request_id":"allowed","agent":"override"}),
    );
    turn(&rt, &model, "model", "chat", &by, "override", override_call).await;
    let display = ThreadId::from("display");
    assert_eq!(rt.tasks(&display).await.unwrap().len(), 0);
    assert_eq!(rt.stored_messages(&display).await.unwrap().len(), 0);
    rt.shutdown().await;
    model.assert_done();
}
