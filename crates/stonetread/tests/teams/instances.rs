//! The host's assignee outlives work, but each root has its own private journal.
use super::{
    Arc, ClockOffset, Duration, MemoryStore, Pause, Reply, ScriptedProvider, Shared, TestDatabase,
    author, host, json, model_input,
};
use stonetread::{GrantQuery, NewGrant, Remember, prelude::*};

async fn assignment_survives_restart_without_reusing_history(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "quick",
        [
            Reply::text("A done").pause_after(0, pause.clone()),
            Reply::text("B done"),
            Reply::text("A2 done"),
        ],
    );
    let first = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let t = ThreadId::generate();
    let submit = |id: &str, text: &str, who: &str| {
        TaskRequest::new(&t, "quick", &author(), id, text).agent_instance(who)
    };
    let a = first
        .start_task(submit("a", "Only A", "alice"))
        .await
        .unwrap();
    pause.entered().await;
    let b = first
        .start_task(submit("b", "Only B", "bob"))
        .await
        .unwrap();
    assert_eq!(
        b.wait().await.unwrap().agent_instance.as_ref().unwrap(),
        "bob"
    );
    assert!(!model_input(&model, "quick", 1).contains("Only A"));
    assert!(
        first
            .start_task(submit("a", "Only A", "bob"))
            .await
            .is_err()
    );
    assert!(
        first
            .start_task(submit("a", "different", "alice"))
            .await
            .is_err()
    );
    pause.release();
    let original = a.wait().await.unwrap();
    first.shutdown().await;

    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let same = rt.start_task(submit("a", "Only A", "alice")).await.unwrap();
    assert_eq!(same.snapshot().await.unwrap(), original);
    let next = rt
        .start_task(submit("a2", "New assignment", "alice"))
        .await
        .unwrap();
    let next = next.wait().await.unwrap();
    assert_ne!(original.id, next.id);
    assert_ne!(original.instance_id, next.instance_id);
    assert_eq!(original.agent_instance, next.agent_instance);
    assert_eq!(next.agent_instance.unwrap(), "alice");
    assert!(!model_input(&model, "quick", 2).contains("Only A"));
    assert!(!model_input(&model, "quick", 2).contains("Only B"));
    model.assert_done();
    rt.shutdown().await;
}

async fn role_binding_rejects_retargeting(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new().script(
        "quick",
        [
            Reply::text("first").pause_after(0, pause.clone()),
            Reply::text("second"),
        ],
    );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let make = |id: &str, text: &str| {
        RunRequest::new("home", "quick")
            .requested_by(author())
            .run_id(id)
            .message(text)
    };
    let ask = || make("a", "Private question").agent_instance("a");
    let a = rt.run(ask()).await.unwrap();
    pause.entered().await;
    let changed_input = rt.run(make("a", "Changed").agent_instance("a")).await;
    assert!(!changed_input.unwrap_err().is_instance_binding_conflict());
    for req in [make("b", "Other").agent_instance("b"), make("b", "Other")] {
        let err = rt.run(req).await.unwrap_err();
        assert_eq!(err.code(), stonetread::ErrorCode::InvalidArgument);
        assert!(err.is_instance_binding_conflict());
    }
    let dispatch = stonetread::dispatch::DispatchPlan::start("quick");
    assert!(
        rt.dispatch(
            &"home".into(),
            Message::user("Other").id("dispatch").author(author()),
            dispatch
        )
        .await
        .unwrap_err()
        .is_instance_binding_conflict()
    );
    let same = rt.run(ask()).await.unwrap();
    pause.release();
    assert_eq!(a.wait().await.unwrap().text(), "first");
    assert_eq!(same.wait().await.unwrap().text(), "first");
    let old = RunRequest::new("legacy", "quick").message("Anonymous");
    rt.run(old.clone()).await.unwrap().wait().await.unwrap();
    let err = rt.run(old.agent_instance("a")).await.unwrap_err();
    assert!(err.is_instance_binding_conflict());
    model.assert_done();
    rt.shutdown().await;
}

/// Host-approved sample read.
#[tool]
async fn read_sample() -> ToolResult<String> {
    Ok("test".into())
}

async fn all_thread_grants_stay_with_one_assignee(store: Shared, clock: ClockOffset) {
    let model = ScriptedProvider::new()
        .then_call("read_sample", json!({}))
        .then_text("approved")
        .then_call("read_sample", json!({}))
        .then_text("remembered")
        .then_call("read_sample", json!({}));
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .model_provider(model.clone())
        .agent(
            Agent::builder("review")
                .model("scripted:test")
                .tool(
                    read_sample()
                        .approval_with(Approval::new().remember("read").upto(Remember::Always)),
                )
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let by = author();
    let ask = |id: &str| {
        RunRequest::new(ThreadId::generate(), "review")
            .agent_instance(id)
            .message("read")
            .requested_by(&by)
    };
    rt.grant(
        NewGrant::new("review", "read")
            .any_requester()
            .every_thread()
            .granted_by(&by),
    )
    .await
    .unwrap();
    let first = rt.run(ask("alice")).await.unwrap();
    let q = first.wait().await.unwrap().pending_questions.remove(0);
    assert_eq!(q.agent_instance.unwrap(), "alice");
    let decision = Answer::approve(q.id).remember(Remember::Always);
    let resumed = first.answer([decision], &by).await.unwrap();
    assert_eq!(resumed.wait().await.unwrap().text(), "approved");
    let grants = rt
        .grants(GrantQuery::new().agent_instance("alice"))
        .await
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].agent_instance.as_ref().unwrap(), "alice");
    assert_eq!(
        rt.run(ask("alice"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap()
            .text(),
        "remembered"
    );
    let b = rt.run(ask("bob")).await.unwrap();
    let q = b.wait().await.unwrap().pending_questions.remove(0);
    assert_eq!(q.agent_instance.unwrap(), "bob");
    b.cancel().await.unwrap();
    model.assert_done();
    rt.shutdown().await;
}

on_both_stores!(
    assignment_survives_restart_without_reusing_history,
    role_binding_rejects_retargeting,
    all_thread_grants_stay_with_one_assignee,
);
