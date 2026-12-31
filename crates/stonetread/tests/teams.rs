//! Team tasks through the public Runtime, including the same scenarios on another MySQL pool.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use stonetread::model::ChatMessage;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, Store, TaskHandle, TaskStatus};
use stonetread::{
    ContextAddition, ExecutionScope, Question, RunStart, RunStatus, SubagentContext,
    callbacks::context_source_fn,
    task::{TaskEvent, TaskInputKey, TaskInputStatus},
};
use stonetread_store::testing::TestDatabase;

type Shared = Arc<dyn Store>;

fn author() -> Author {
    Author::user("sam")
}

async fn host(
    store: Shared,
    clock: &ClockOffset,
    model: &ScriptedProvider,
    policy: Collaboration,
) -> Runtime {
    let agent = |key: &str| Agent::builder(key).model(format!("scripted:{key}"));
    Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .worker(crate::support::test_worker())
        .model_provider(model.clone())
        .agent(
            agent("lead")
                .collaboration(policy)
                .subagent(Subagent::new("mail").description("Read mail."))
                .subagent(Subagent::new("chat").description("Review chat."))
                .build()
                .unwrap(),
        )
        .agent(agent("mail").build().unwrap())
        .agent(agent("chat").build().unwrap())
        .agent(
            agent("quick")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

async fn start(rt: &Runtime, thread: &ThreadId) -> TaskHandle {
    rt.start_task(TaskRequest::new(
        thread,
        "lead",
        &author(),
        "request-1",
        "Weekly digest",
    ))
    .await
    .unwrap()
}

fn spawn(agent: &str) -> Reply {
    Reply::call(
        "spawn_agent",
        json!({"agent":agent, "task":"Collect evidence."}),
    )
}

fn wait(mode: &str) -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":mode,"timeout_ms":90_000}),
    )
}

async fn waiting(task: &TaskHandle) {
    support::wait_until("the parent task to wait", || async {
        task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
}

fn model_input(model: &ScriptedProvider, agent: &str, index: usize) -> String {
    model.requests_for(agent)[index]
        .messages()
        .iter()
        .map(ChatMessage::text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn last_tool_result(model: &ScriptedProvider, agent: &str, index: usize) -> String {
    model.requests_for(agent)[index]
        .messages()
        .iter()
        .rev()
        .find_map(|message| {
            if let ChatMessage::Tool { content, .. } = message {
                Some(content.clone())
            } else {
                None
            }
        })
        .expect("the model should have seen a tool result")
}

/// A worker stays blocked through two parent turns and a separate user request.
async fn progress_and_targeted_steering(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                Reply::call("list_agents", json!({})),
                wait("all"),
                wait("all"),
                Reply::text("Digest complete."),
            ],
        )
        .script(
            "mail",
            [Reply::text("Mail evidence.").pause_after(0, paused.clone())],
        )
        .script("quick", [Reply::text("Calendar result.")]);
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let task = start(&rt, &thread).await;
    paused.entered().await;
    waiting(&task).await;
    assert_eq!(model.requests_for("lead").len(), 3);
    let child = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "mail")
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), Some(task.id()));
    assert!(last_tool_result(&model, "lead", 1).contains(&child.id));
    assert!(last_tool_result(&model, "lead", 2).contains(&child.id));

    // The same user's other request runs now, independently of the waiting digest.
    let other = rt
        .start_task(TaskRequest::new(
            &thread,
            "quick",
            &author(),
            "calendar",
            "Tomorrow's agenda",
        ))
        .await
        .unwrap();
    assert_eq!(
        other.wait().await.unwrap().result.as_deref(),
        Some("Calendar result.")
    );
    assert!(!model_input(&model, "quick", 0).contains("Weekly digest"));
    assert_eq!(start(&rt, &thread).await.id(), task.id());
    assert!(
        rt.start_task(TaskRequest::new(
            &thread,
            "lead",
            &author(),
            "request-1",
            "Different"
        ))
        .await
        .is_err()
    );
    assert!(
        rt.task_handle(&ThreadId::generate(), task.id())
            .await
            .is_err()
    );
    assert!(
        task.steer(&Author::user("other"), "note", "Wrong user")
            .await
            .is_err()
    );
    task.steer(&author(), "note", "Only ACME.").await.unwrap();
    task.steer(&author(), "note", "Only ACME.").await.unwrap();
    assert!(
        task.steer(&author(), "note", "Different note")
            .await
            .is_err()
    );
    support::wait_until("the lead to process the instruction", || async {
        model.requests_for("lead").len() == 4
    })
    .await;
    waiting(&task).await;
    let revised = model_input(&model, "lead", 3);
    assert_eq!(revised.matches("Only ACME.").count(), 1);
    assert!(!revised.contains("Calendar result."));
    assert!(!revised.contains("Mail evidence."));
    paused.release();
    assert_eq!(
        task.wait().await.unwrap().result.as_deref(),
        Some("Digest complete.")
    );
    assert!(model_input(&model, "lead", 4).contains("Mail evidence."));
    rt.shutdown().await;
    model.assert_done();
}

/// A message wakes an any-wait even though the child is still working.
async fn intermediate_report_before_completion(store: Shared, clock: ClockOffset) {
    let report = Pause::new();
    let answer = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                wait("any"),
                wait("all"),
                Reply::text("Finished."),
            ],
        )
        .script(
            "mail",
            [
                Reply::call(
                    "send_message",
                    json!({"target":"parent","message":"New date."}),
                )
                .pause_after(0, report.clone()),
                Reply::text("Full evidence.").pause_after(0, answer.clone()),
            ],
        );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let task = start(&rt, &thread).await;
    report.entered().await;
    waiting(&task).await;
    report.release();
    answer.entered().await;
    support::wait_until("the report to wake the lead", || async {
        model.requests_for("lead").len() == 3
    })
    .await;
    assert!(model_input(&model, "lead", 2).contains("New date."));
    assert!(!model_input(&model, "lead", 2).contains("Full evidence."));
    waiting(&task).await;
    answer.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    assert!(model_input(&model, "lead", 3).contains("Full evidence."));
    rt.shutdown().await;
    model.assert_done();
}

async fn cancellation_is_scoped_to_the_tree(store: Shared, clock: ClockOffset) {
    let pending = Pause::new();
    let other_pending = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [Reply::text("Too late.").pause_after(0, pending.clone())],
        )
        .script(
            "quick",
            [Reply::text("Independent.").pause_after(0, other_pending.clone())],
        );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let task = start(&rt, &thread).await;
    pending.entered().await;
    waiting(&task).await;
    let other = rt
        .start_task(TaskRequest::new(
            &thread,
            "quick",
            &author(),
            "other",
            "Calendar",
        ))
        .await
        .unwrap();
    other_pending.entered().await;
    task.cancel().await.unwrap();
    task.cancel().await.unwrap();
    pending.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Cancelled);
    let owned: Vec<_> = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.root_id == task.id())
        .collect();
    assert_eq!(owned.len(), 2);
    assert!(
        owned
            .iter()
            .all(|item| item.status == TaskStatus::Cancelled)
    );
    assert!(
        task.steer(&author(), "late", "Should not restart")
            .await
            .is_err()
    );
    assert!(!other.snapshot().await.unwrap().status.is_terminal());
    other_pending.release();
    assert_eq!(
        other.wait().await.unwrap().result.as_deref(),
        Some("Independent.")
    );
    rt.test_control().tick_sweep().await;
    rt.shutdown().await;
    assert_eq!(task.snapshot().await.unwrap().status, TaskStatus::Cancelled);
    model.assert_done();
}

async fn work_has_one_owner(store: Shared, clock: ClockOffset) {
    let mail = Pause::new();
    let chat = Pause::new();
    let worker = |pause: Pause| {
        [
            Reply::call("claim_work", json!({"id":"read"})),
            Reply::call("list_work", json!({})).pause_after(0, pause),
        ]
    };
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "create_work",
                    json!({"id":"read","description":"Read the source."}),
                ),
                spawn("mail"),
                spawn("chat"),
                wait("all"),
                Reply::call("list_work", json!({})),
                Reply::text("Reviewed."),
            ],
        )
        .script("mail", worker(mail.clone()))
        .script("chat", worker(chat.clone()));
    let rt = host(
        store,
        &clock,
        &model,
        Collaboration::new().shared_tasks(true),
    )
    .await;
    let task = start(&rt, &ThreadId::generate()).await;
    mail.entered().await;
    chat.entered().await;
    let mut owners = 0;
    for actor in ["mail", "chat"] {
        let reply = last_tool_result(&model, actor, 1);
        if let Some(token) = serde_json::from_str::<Value>(&reply)
            .ok()
            .and_then(|result| result["lease_token"].as_str().map(str::to_string))
        {
            owners += 1;
            model.queue_for(
                actor,
                Reply::call(
                    "complete_work",
                    json!({
                        "id":"read","lease_token":token,"result":"Evidence ready."
                    }),
                ),
            );
        } else {
            assert!(reply.contains("another task"), "{reply}");
        }
        model.queue_for(actor, Reply::text("Done."));
    }
    assert_eq!(owners, 1);
    mail.release();
    chat.release();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let list: Value = serde_json::from_str(&last_tool_result(&model, "lead", 5)).unwrap();
    assert_eq!(list["items"][0]["status"], "completed");
    assert_eq!(list["items"][0]["result"], "Evidence ready.");
    rt.shutdown().await;
    model.assert_done();
}

/// Read real task IDs while the two workers are paused. Even a team with peer messaging
/// enabled cannot send to another root in the same conversation or loop back to itself.
async fn peer_messages_stay_in_their_team(store: Shared, clock: ClockOffset) {
    for allow in [false, true] {
        let sender = Pause::new();
        let recipient = Pause::new();
        let outside = Pause::new();
        let list = || Reply::call("list_agents", json!({}));
        let model = ScriptedProvider::new()
            .script(
                "lead",
                [
                    spawn("mail"),
                    spawn("chat"),
                    wait("all"),
                    Reply::text("Done."),
                ],
            )
            .script("mail", [list().pause_after(0, sender.clone())])
            .script(
                "chat",
                [
                    list().pause_after(0, recipient.clone()),
                    Reply::text("Chat done."),
                ],
            )
            .script(
                "quick",
                [
                    list().pause_after(0, outside.clone()),
                    Reply::text("Outside."),
                ],
            );
        let rt = host(
            store.clone(),
            &clock,
            &model,
            Collaboration::new().peer_messaging(allow),
        )
        .await;
        let thread = ThreadId::generate();
        let task = start(&rt, &thread).await;
        let other = rt
            .start_task(TaskRequest::new(
                &thread,
                "quick",
                &author(),
                "other",
                "Another task.",
            ))
            .await
            .unwrap();
        sender.entered().await;
        recipient.entered().await;
        outside.entered().await;
        waiting(&task).await;
        let tasks = rt.tasks(&thread).await.unwrap();
        let agent = |name: &str| tasks.iter().find(|t| t.agent == name).unwrap();
        let mail = agent("mail");
        let chat = agent("chat");
        for (target, message) in [
            (chat.id.as_str(), "Peer evidence."),
            (other.id(), "Cross-team attempt."),
            (mail.id.as_str(), "Loopback attempt."),
        ] {
            model.queue_for(
                "mail",
                Reply::call("send_message", json!({"target":target,"message":message})),
            );
        }
        model.queue_for("mail", Reply::text("Mail done."));
        sender.release();
        let mail_handle = rt.task_handle(&thread, &mail.id).await.unwrap();
        assert_eq!(
            mail_handle.wait().await.unwrap().status,
            TaskStatus::Completed
        );
        let roster = last_tool_result(&model, "mail", 1);
        assert_eq!(roster.contains(&chat.id), allow);
        assert!(!roster.contains(other.id()));
        assert_eq!(
            last_tool_result(&model, "mail", 2).contains("\"sent\":true"),
            allow
        );
        assert!(last_tool_result(&model, "mail", 3).contains("unknown task"));
        assert!(last_tool_result(&model, "mail", 4).contains("not permitted"));
        recipient.release();
        outside.release();
        assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
        assert_eq!(other.wait().await.unwrap().status, TaskStatus::Completed);
        let inbox = model_input(&model, "chat", 1);
        assert_eq!(inbox.contains("Peer evidence."), allow);
        assert!(!model_input(&model, "quick", 1).contains("Cross-team attempt."));
        rt.shutdown().await;
        model.assert_done();
    }
}

async fn check_child_context(task: &TaskHandle) {
    assert_eq!(
        task.context_agents(&author()).await.unwrap(),
        vec![AgentKey::from("lead"), AgentKey::from("mail")]
    );
    assert!(task.context_agents(&Author::user("other")).await.is_err());
}

fn followup_replies(paused: &Pause, second: &Pause) -> ScriptedProvider {
    ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [
                Reply::text("Preliminary.").pause_after(0, paused.clone()),
                Reply::text("First finding."),
                Reply::text("Revising.").pause_after(0, second.clone()),
                Reply::text("Corrected finding."),
            ],
        )
}

/// A second assignment is a new task but reuses the child's private history.
async fn followup_reuses_only_the_child_instance(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let second = Pause::new();
    let model = followup_replies(&paused, &second);
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let root = rt
        .start_task(
            TaskRequest::new(&thread, "lead", &author(), "request-1", "Weekly digest")
                .agent_instance("chief")
                .delegate_instance("mail", "analyst"),
        )
        .await
        .unwrap();
    paused.entered().await;
    waiting(&root).await;
    let rows = rt.tasks(&thread).await.unwrap();
    let instance = rows
        .into_iter()
        .find(|t| t.agent == "mail")
        .unwrap()
        .instance_id;
    let original = rt.task_handle(&thread, &instance).await.unwrap();
    let by = author();
    let event = |reference: &str| TaskEvent::new("checks", "event", reference).unwrap();
    original.deliver_event(&by, event("rev_1")).await.unwrap();
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance,"task":"Check this again."}),
        ),
    );
    model.queue_for("lead", wait("all"));
    model.queue_for("lead", Reply::text("Final."));
    paused.release();
    second.entered().await;
    let next = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "mail" && t.id != original.id())
        .unwrap();
    assert_eq!(next.agent_instance.as_ref().unwrap(), "analyst");
    let recipient = root.snapshot().await.unwrap().agent_instance.unwrap();
    assert_eq!(recipient, "chief");
    let followup = rt.task_handle(&thread, &next.id).await.unwrap();
    check_child_context(&followup).await;
    let key = TaskInputKey::event("checks", "event");
    assert_eq!(
        followup.input_receipt(&by, key.clone()).await.unwrap(),
        None
    );
    let receipt = followup.deliver_event(&by, event("rev_2")).await.unwrap();
    assert_eq!(receipt.status, TaskInputStatus::Queued);
    let previous = original
        .input_observation(&by, key.clone())
        .await
        .unwrap()
        .unwrap();
    let pending = followup
        .input_observation(&by, key.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(previous.has_output);
    assert_eq!(pending.receipt, receipt);
    assert_eq!(pending.run_status, None);
    assert!(!pending.has_output);
    second.release();
    let done = root.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Completed, "{done:?}");
    let tasks = rt.tasks(&thread).await.unwrap();
    let mail: Vec<_> = tasks.iter().filter(|t| t.agent == "mail").collect();
    assert_eq!(mail.len(), 2);
    assert_ne!(mail[0].id, mail[1].id);
    assert!(
        mail.iter()
            .all(|t| t.instance_id == instance && t.status == TaskStatus::Completed)
    );
    let first = original
        .input_receipt(&by, key.clone())
        .await
        .unwrap()
        .unwrap();
    let next = followup.input_receipt(&by, key).await.unwrap().unwrap();
    assert_eq!(next.status, TaskInputStatus::Scheduled);
    assert_ne!(first.seq, next.seq);
    assert_ne!(first.run_id, next.run_id);
    assert_eq!(model_input(&model, "mail", 3).matches("rev_2").count(), 1);
    let previous = model_input(&model, "mail", 2);
    assert!(previous.contains("First finding."));
    assert!(previous.contains("Check this again."));
    assert!(!previous.contains("Weekly digest"));
    assert!(model_input(&model, "lead", 4).contains("Corrected finding."));
    rt.shutdown().await;
    model.assert_done();
}

/// Timing out a wait leaves the worker alive. The parent can interrupt that child
/// and still collect the explicit cancellation as the result of a targeted wait.
async fn wait_timeout_and_targeted_interrupt(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let inspect = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"any","timeout_ms":10_000}),
                ),
                Reply::call("list_agents", json!({})).pause_after(0, inspect.clone()),
            ],
        )
        .script(
            "mail",
            [Reply::text("Should not arrive.").pause_after(0, paused.clone())],
        );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let parent = start(&rt, &thread).await;
    paused.entered().await;
    waiting(&parent).await;
    clock.advance(Duration::from_secs(11));
    rt.test_control().tick_sweep().await;
    inspect.entered().await;
    let child = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.agent == "mail")
        .unwrap();
    assert!(!child.status.is_terminal());
    assert!(model_input(&model, "lead", 2).contains("\"timed_out\":true"));
    model.queue_for(
        "lead",
        Reply::call("interrupt_agent", json!({"target":child.id})),
    );
    model.queue_for(
        "lead",
        Reply::call(
            "wait_agent",
            json!({"tasks":[child.id],"mode":"all","timeout_ms":90_000}),
        ),
    );
    model.queue_for("lead", Reply::text("Collected cancellation."));
    inspect.release();
    assert_eq!(parent.wait().await.unwrap().status, TaskStatus::Completed);
    paused.release();
    assert_eq!(
        rt.task_handle(&thread, &child.id)
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap()
            .status,
        TaskStatus::Cancelled
    );
    let result: Value = serde_json::from_str(&last_tool_result(&model, "lead", 4)).unwrap();
    assert_eq!(result, json!({"cancelled":child.id}));
    let summary = model_input(&model, "lead", 5);
    assert!(summary.contains("\"status\":\"cancelled\""));
    assert!(!summary.contains("Should not arrive."));
    rt.shutdown().await;
    model.assert_done();
}

/// Thread cancellation is a storage operation. The runtime receiving the stop may
/// serve ordinary chat only and have no collaborating agents registered.
async fn cancel_from_a_runtime_without_a_team_lead(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [Reply::text("Late answer.").pause_after(0, paused.clone())],
        )
        .script("quick", [Reply::text("New request.")]);
    let owner = host(store.clone(), &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let root = start(&owner, &thread).await;
    paused.entered().await;
    waiting(&root).await;
    let admin = Runtime::builder()
        .store(store.clone())
        .clock(clock)
        .model_provider(model.clone())
        .agent(support::scripted_agent("regular", vec![]))
        .build()
        .await
        .unwrap();
    let before = admin.tasks(&thread).await.unwrap();
    assert_eq!(before.len(), 2);
    let child = before.iter().find(|task| task.agent == "mail").unwrap();
    let child_run = RunRef::threadless(child.instance_id.clone());
    admin.cancel_foreground(&thread).await.unwrap();
    assert_eq!(root.snapshot().await.unwrap().status, TaskStatus::Waiting);
    admin.cancel_thread(&thread).await.unwrap();
    admin.cancel_thread(&thread).await.unwrap();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Cancelled);
    let after = owner.tasks(&thread).await.unwrap();
    assert_eq!(after.len(), 2);
    assert!(
        after
            .iter()
            .all(|task| task.status == TaskStatus::Cancelled)
    );
    support::wait_until("the owner to stop its running child", || async {
        store.run(&child_run).await.unwrap().unwrap().status == RunStatus::Cancelled
    })
    .await;
    paused.release();
    assert!(root.steer(&author(), "late", "Retry.").await.is_err());
    assert_eq!(
        start(&owner, &thread).await.wait().await.unwrap().status,
        TaskStatus::Cancelled
    );
    let next = owner
        .start_task(TaskRequest::new(
            &thread,
            "quick",
            &author(),
            "new",
            "Independent.",
        ))
        .await
        .unwrap();
    assert_eq!(
        next.wait().await.unwrap().result.as_deref(),
        Some("New request.")
    );
    admin.shutdown().await;
    owner.shutdown().await;
    model.assert_done();
}

/// The lead spends two steps, the worker spends the third. A new run resuming
/// the lead is still in the original tree, so it cannot take a fourth step.
async fn model_step_budget_covers_workers_and_continuations(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [Reply::text("Last allowed step.").pause_after(0, paused.clone())],
        );
    let rt = host(store, &clock, &model, Collaboration::new().max_steps(3)).await;
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    paused.entered().await;
    waiting(&root).await;
    paused.release();
    let done = root.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Failed);
    assert!(
        done.error
            .as_deref()
            .unwrap()
            .contains("team model step budget"),
        "{done:?}"
    );
    assert_eq!(model.requests().len(), 3);
    let tasks = rt.tasks(&thread).await.unwrap();
    let worker = tasks.iter().find(|task| task.agent == "mail").unwrap();
    assert_eq!(worker.status, TaskStatus::Completed);
    assert_eq!(worker.result.as_deref(), Some("Last allowed step."));
    rt.shutdown().await;
    model.assert_done();
}

async fn message_budget_rejects_extra_mail_and_steering(store: Shared, clock: ClockOffset) {
    let before = Pause::new();
    let after = Pause::new();
    let report =
        |message: &str| Reply::call("send_message", json!({"target":"parent","message":message}));
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                wait("all"),
                Reply::text("Read the single report."),
            ],
        )
        .script(
            "mail",
            [
                report("One report.").pause_after(0, before.clone()),
                report("Over quota."),
                Reply::text("Final result.").pause_after(0, after.clone()),
            ],
        );
    let rt = host(store, &clock, &model, Collaboration::new().max_messages(1)).await;
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    before.entered().await;
    waiting(&root).await;
    before.release();
    after.entered().await;
    assert!(last_tool_result(&model, "mail", 2).contains("message budget exceeded"));
    let denied = root
        .steer(&author(), "extra", "Steer over quota.")
        .await
        .unwrap_err();
    assert!(denied.message().contains("message budget exceeded"));
    let tasks = rt.tasks(&thread).await.unwrap();
    let worker = tasks.iter().find(|task| task.agent == "mail").unwrap();
    assert_eq!(worker.progress, ["One report."]);
    after.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let received = model_input(&model, "lead", 2);
    assert_eq!(received.matches("One report.").count(), 1);
    assert!(!received.contains("Over quota.") && !received.contains("Steer over quota."));
    assert!(received.contains("Final result."));
    rt.shutdown().await;
    model.assert_done();
}

/// The first completion happens after registering the wait. The other child
/// finishes before the second wait is registered. Neither needs a timeout.
async fn any_collects_each_child_once_on_either_side_of_the_wait(
    store: Shared,
    clock: ClockOffset,
) {
    let mail = Pause::new();
    let chat = Pause::new();
    let second_wait = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                spawn("chat"),
                wait("any"),
                wait("any").pause_after(0, second_wait.clone()),
                Reply::text("Both received."),
            ],
        )
        .script(
            "mail",
            [Reply::text("Mail result.").pause_after(0, mail.clone())],
        )
        .script(
            "chat",
            [Reply::text("Chat result.").pause_after(0, chat.clone())],
        );
    let rt = host(store, &clock, &model, Collaboration::new()).await;
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    mail.entered().await;
    chat.entered().await;
    waiting(&root).await;
    chat.release();
    support::within("the first completion to wake any", second_wait.entered()).await;
    let first = model_input(&model, "lead", 3);
    assert_eq!(first.matches("Chat result.").count(), 1);
    assert!(!first.contains("Mail result."));
    let tasks = rt.tasks(&thread).await.unwrap();
    let pending = tasks.iter().find(|task| task.agent == "mail").unwrap();
    assert!(!pending.status.is_terminal());
    let worker = rt.task_handle(&thread, &pending.id).await.unwrap();
    mail.release();
    assert_eq!(worker.wait().await.unwrap().status, TaskStatus::Completed);
    second_wait.release();
    let done = support::within(
        "the completed child to satisfy any immediately",
        root.wait(),
    )
    .await
    .unwrap();
    assert_eq!(done.status, TaskStatus::Completed);
    let final_input = model_input(&model, "lead", 4);
    for answer in ["Chat result.", "Mail result."] {
        assert_eq!(final_input.matches(answer).count(), 1);
    }
    assert!(!final_input.contains("\"timed_out\":true"));
    assert_eq!(model.requests_for("lead").len(), 5);
    rt.shutdown().await;
    model.assert_done();
}

/// A child cannot use the built-in question tool, request approval through a
/// server tool, or open a question indirectly via its tool context.
async fn worker_cannot_prompt_a_human(store: Shared, clock: ClockOffset) {
    let post = Tool::builder("post")
        .description("Try to leave a question.")
        .input_schema(json!({"type":"object"}))
        .function(|cx, _| async move {
            let error = cx
                .post_question(Question::new("Which year?"))
                .await
                .unwrap_err();
            Ok::<_, ToolError>(error.message().to_owned())
        });
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("mail"),
                wait("all"),
                Reply::text("No approval requested."),
            ],
        )
        .script(
            "mail",
            [
                Reply::call("publish", json!({})).and_call("post", json!({})),
                Reply::text("Awaiting instructions from the lead."),
            ],
        );
    let rt = Runtime::builder()
        .store(store.clone())
        .clock(clock)
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("mail").description("Read mail."))
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("mail")
                .model("scripted:mail")
                .tool(stonetread::tools::ask_user())
                .tool(support::approval_tool("publish"))
                .tool(post)
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let requests = model.requests_for("mail");
    assert!(!requests[0].tool_names().contains(&"ask_user"));
    let replies = model_input(&model, "mail", 1);
    assert!(replies.contains("cannot ask for one"), "{replies}");
    assert!(replies.contains("no question can be posted"), "{replies}");
    let tasks = rt.tasks(&thread).await.unwrap();
    let child = tasks.iter().find(|t| t.agent == "mail").unwrap();
    assert_eq!(child.status, TaskStatus::Completed);
    let scope = ExecutionScope::standalone(&RunId::from(child.instance_id.clone()));
    for observed in [scope.clone(), ExecutionScope::from(&thread)] {
        let questions = store
            .questions(&stonetread::store::QuestionQuery::new(observed))
            .await
            .unwrap();
        assert_eq!(questions.len(), 0);
    }
    let calls = store
        .tool_calls(&stonetread::store::ToolCallQuery::new(scope))
        .await
        .unwrap();
    let publish = calls.iter().find(|call| call.name == "publish").unwrap();
    assert_eq!(publish.status, stonetread::ToolCallStatus::Denied);
    assert!(publish.started_at.is_none());
    rt.shutdown().await;
    model.assert_done();
}

async fn recover_tree(first: Shared, second: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [spawn("mail"), wait("all"), Reply::text("Recovered digest.")],
        )
        .script(
            "mail",
            [
                Reply::text("Discarded.").pause_after(0, paused.clone()),
                Reply::text("Recovered evidence."),
            ],
        );
    let thread = ThreadId::generate();
    let old = host(first, &clock, &model, Collaboration::new()).await;
    let task = start(&old, &thread).await;
    paused.entered().await;
    waiting(&task).await;
    let id = task.id().to_owned();
    let previous = old.tasks(&thread).await.unwrap();
    assert_eq!(previous.len(), 2);
    let event = TaskEvent::new("checks", "id", "waiting_report").unwrap();
    let queued = task.deliver_event(&author(), event.clone()).await.unwrap();
    assert_eq!(queued.status, TaskInputStatus::Queued);
    old.test_control().kill().await;
    paused.release();
    drop(task);
    drop(old);
    // Advance past the 15s run lease plus takeover grace, within the parent's wait.
    clock.advance(Duration::from_secs(17));
    let restarted = host(second, &clock, &model, Collaboration::new()).await;
    let handle = restarted.task_handle(&thread, &id).await.unwrap();
    restarted.test_control().tick_sweep().await;
    let done = handle.wait().await.unwrap();
    assert_eq!(done.status, TaskStatus::Completed, "{done:?}");
    assert_eq!(done.result.as_deref(), Some("Recovered digest."));
    let tasks = restarted.tasks(&thread).await.unwrap();
    assert_eq!(tasks.len(), 2);
    for before in previous {
        let after = tasks.iter().find(|t| t.id == before.id).unwrap();
        assert_eq!(after.instance_id, before.instance_id);
        assert_eq!(after.status, TaskStatus::Completed);
    }
    let final_input = model_input(&model, "lead", 2);
    assert_eq!(final_input.matches("Recovered evidence.").count(), 1);
    assert_eq!(final_input.matches("waiting_report").count(), 1);
    let receipt = handle.deliver_event(&author(), event).await.unwrap();
    assert_eq!(receipt.status, TaskInputStatus::Scheduled);
    assert_eq!(receipt.seq, queued.seq);
    assert!(!final_input.contains("Discarded."));
    restarted.shutdown().await;
    model.assert_done();
}

macro_rules! on_both_stores {
    ($($name:ident),* $(,)?) => {
        $(
            mod $name {
                use super::*;
                #[tokio::test]
                async fn memory(){
                    let clock=ClockOffset::new();
                    let store=Arc::new(MemoryStore::with_clock(clock.clone()));
                    tokio::time::timeout(Duration::from_secs(30),Box::pin(super::$name(store,clock)))
                        .await.unwrap();
                }

                #[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
                #[tokio::test]
                async fn mysql(){
                    let clock=ClockOffset::new();
                    let Some(db)=TestDatabase::create_with_clock("st_teams",clock.clone()).await else{return;};
                    tokio::time::timeout(Duration::from_secs(60),Box::pin(super::$name(Arc::new(db.store()),clock)))
                        .await.unwrap();
                }
            }
        )*
    };
}

/// Only opted-in public messages cross instance boundaries. Retiring an
/// instance prevents another assignment without removing completed results.
async fn conversation_and_retirement(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [spawn("mail"), wait("all")])
        .script(
            "mail",
            [Reply::text("Checked.").pause_after(0, paused.clone())],
        );
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .worker(crate::support::test_worker())
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(
                    Subagent::new("mail")
                        .description("Read mail.")
                        .context(SubagentContext::Conversation),
                )
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("mail")
                .model("scripted:mail")
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let root = start(&rt, &thread).await;
    paused.entered().await;
    waiting(&root).await;
    let instance = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.agent == "mail")
        .unwrap()
        .instance_id;
    assert!(model_input(&model, "mail", 0).contains("Weekly digest"));
    model.queue_for(
        "lead",
        Reply::call("close_agent", json!({"instance_id":instance})),
    );
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance,"task":"More"}),
        ),
    );
    model.queue_for("lead", Reply::text("Done."));
    paused.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    assert!(last_tool_result(&model, "lead", 4).contains("instance is closed"));
    assert_eq!(rt.tasks(&thread).await.unwrap().len(), 2);
    rt.shutdown().await;
    model.assert_done();
}

async fn chat(rt: &Runtime, thread: &ThreadId, by: Author, prompt: &str) -> String {
    let request = RunRequest::new(thread, "chat")
        .message(Message::user(prompt).author(by.clone()))
        .requested_by(by);
    rt.run(request).await.unwrap().wait().await.unwrap().text()
}

async fn chat_host(store: Shared, clock: ClockOffset, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .clock(clock)
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(
            Agent::builder("chat")
                .model("scripted:chat")
                .subagent(Subagent::new("fast").description("Calendar"))
                .background_agent("research")
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("research")
                .model("scripted:research")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("fast")
                .model("scripted:fast")
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

async fn ordinary_conversation_can_launch_and_steer(store: Shared, clock: ClockOffset) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "chat",
            [
                Reply::call("start_task", json!({"instruction":"Check prices."})),
                Reply::text("Research started."),
                Reply::call(
                    "delegate_task",
                    json!({"agent":"fast","task":"Check the calendar."}),
                ),
                Reply::text("Monday."),
            ],
        )
        .script("fast", [Reply::text("Monday.")])
        .script(
            "research",
            [
                Reply::text("initial").pause_after(0, pause.clone()),
                Reply::text("private result"),
            ],
        );
    let rt = chat_host(store, clock, &model).await;
    let thread = ThreadId::generate();
    assert_eq!(
        chat(&rt, &thread, author(), "Start research").await,
        "Research started."
    );
    pause.entered().await;
    let tools = model.requests_for("chat")[0]
        .tool_names()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    for tool in [
        "delegate_task",
        "start_task",
        "list_tasks",
        "cancel_task",
        "steer_task",
    ] {
        assert!(tools.iter().any(|t| t == tool));
    }
    let jobs = rt.tasks(&thread).await.unwrap();
    assert_eq!(jobs.len(), 1);
    let id = jobs[0].id.clone();
    assert_eq!(chat(&rt, &thread, author(), "Meeting?").await, "Monday.");
    assert!(
        !model.requests_for("fast")[0]
            .tool_names()
            .contains(&"start_task")
    );
    assert!(
        !model.requests_for("research")[0]
            .tool_names()
            .contains(&"start_task")
    );
    model.queue_for("chat", Reply::call("cancel_task", json!({"task_id":id})));
    model.queue_for("chat", Reply::text("Denied."));
    assert_eq!(
        chat(&rt, &thread, Author::user("other"), "Cancel").await,
        "Denied."
    );
    let task = rt.task_handle(&thread, &id).await.unwrap();
    assert!(!task.snapshot().await.unwrap().status.is_terminal());
    model.queue_for("chat", Reply::call("list_tasks", json!({})));
    model.queue_for(
        "chat",
        Reply::call("steer_task", json!({"task_id":id,"message":"Review 2026."})),
    );
    model.queue_for("chat", Reply::text("Updated."));
    assert_eq!(
        chat(&rt, &thread, author(), "Change scope").await,
        "Updated."
    );
    pause.release();
    assert_eq!(
        task.wait().await.unwrap().result.as_deref(),
        Some("private result")
    );
    assert_eq!(
        model_input(&model, "research", 1)
            .matches("Review 2026.")
            .count(),
        1
    );
    assert!(
        !rt.stored_messages(&thread)
            .await
            .unwrap()
            .iter()
            .any(|m| m.message.content.contains("private result"))
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn late_control_preserves_expiry(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [Reply::text("late").pause_after(0, paused.clone())]);
    let rt = Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            subagent_timeout: Duration::from_secs(5),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .model_provider(model.clone())
        .build()
        .await
        .unwrap();
    let task = start(&rt, &ThreadId::generate()).await;
    paused.entered().await;
    task.steer(&author(), "on-time", "one").await.unwrap();
    let event = TaskEvent::new("build", "job", "result").unwrap();
    let receipt = task.deliver_event(&author(), event.clone()).await.unwrap();
    assert_eq!(receipt.status, TaskInputStatus::Queued);
    clock.advance(Duration::from_secs(6));
    assert!(task.steer(&author(), "too-late", "two").await.is_err());
    let unused = task.deliver_event(&author(), event).await.unwrap();
    assert_eq!(unused.status, TaskInputStatus::ClosedUnused);
    assert_eq!((unused.seq, unused.run_id), (receipt.seq, None));
    task.steer(&author(), "on-time", "one").await.unwrap();
    task.cancel().await.unwrap();
    assert_eq!(task.snapshot().await.unwrap().status, TaskStatus::Expired);
    paused.release();
    rt.shutdown().await;
}

/// A command arrives after the child's deadline, before a sweep has marked it expired.
async fn late_team_commands_preserve_expiry(store: Shared, clock: ClockOffset) {
    for command in ["send_message", "interrupt_agent", "close_agent"] {
        let launch = Pause::new();
        let send = Pause::new();
        let inspect = Pause::new();
        let model = ScriptedProvider::new()
            .script("lead", [spawn("mail").pause_after(0, launch.clone())])
            .script("mail", [wait("any")]);
        let rt = Runtime::builder()
            .store(store.clone())
            .clock(clock.clone())
            .manual_ticks()
            .worker(stonetread::WorkerSettings {
                lease_duration: Duration::from_secs(120),
                ..stonetread::WorkerSettings::default()
            })
            .model_provider(model.clone())
            .agent(
                Agent::builder("lead")
                    .model("scripted:lead")
                    .collaboration(Collaboration::new().max_messages(1))
                    .subagent(
                        Subagent::new("mail")
                            .description("Read mail.")
                            .timeout(Duration::from_secs(30)),
                    )
                    .build()
                    .unwrap(),
            )
            .agent(
                Agent::builder("mail")
                    .model("scripted:mail")
                    .build()
                    .unwrap(),
            )
            .build()
            .await
            .unwrap();
        let thread = ThreadId::generate();
        let lead = start(&rt, &thread).await;
        launch.entered().await;
        let child = format!("{}.1", lead.id());
        let args = match command {
            "send_message" => json!({"target":child,"message":"Too late."}),
            "interrupt_agent" => json!({"target":child}),
            _ => json!({"instance_id":child}),
        };
        model.queue_for(
            "lead",
            Reply::call(command, args).pause_after(0, send.clone()),
        );
        model.queue_for("lead", wait("all").pause_after(0, inspect.clone()));
        model.queue_for("lead", Reply::text("Done."));
        launch.release();
        send.entered().await;
        let worker = rt.task_handle(&thread, &child).await.unwrap();
        // The lead's next step can change the team revision before the child is
        // admitted. With manual ticks, drive that retry while the lead is paused
        // and the deadline is still in the future.
        if worker.snapshot().await.unwrap().status == TaskStatus::Queued {
            rt.test_control().tick_sweep().await;
        }
        waiting(&worker).await;
        clock.advance(Duration::from_secs(31));
        send.release();
        inspect.entered().await;
        if command == "send_message" {
            let result = last_tool_result(&model, "lead", 2);
            assert!(result.contains("target is finished"), "{result}");
            // A refused delivery leaves the only message available for a real instruction.
            lead.steer(&author(), "note", "Recheck.").await.unwrap();
            lead.steer(&author(), "note", "Recheck.").await.unwrap();
        } else if command == "interrupt_agent" {
            let result: Value = serde_json::from_str(&last_tool_result(&model, "lead", 2)).unwrap();
            assert_eq!(result, json!({"task_id":child,"status":"expired"}));
        }
        assert_eq!(
            worker.snapshot().await.unwrap().status,
            TaskStatus::Expired,
            "{command}"
        );
        inspect.release();
        assert_eq!(lead.wait().await.unwrap().status, TaskStatus::Completed);
        let summary = model_input(&model, "lead", 3);
        assert!(summary.contains("\"status\":\"expired\""), "{summary}");
        if command == "send_message" {
            assert_eq!(summary.matches("Recheck.").count(), 1);
        }
        rt.shutdown().await;
        model.assert_done();
    }
}

/// The task writer checks lease expiry even before the next renewal or takeover.
/// A stop requested by a different worker must still win over a new model step.
async fn stalled_task_resumes_or_stops(store: Shared, clock: ClockOffset) {
    use tokio::sync::{Semaphore, mpsc};

    let (entered, mut runs) = mpsc::unbounded_channel();
    let resume = Arc::new(Semaphore::new(0));
    let block = resume.clone();
    let model = ScriptedProvider::new().then_text("Recovered.");
    let agent = Agent::builder("lead")
        .model("scripted")
        .collaboration(Collaboration::new())
        .context_source(context_source_fn(move |start: &RunStart| {
            let wait = block.clone();
            entered
                .send(RunRef::new(start.scope(), start.run_id()))
                .unwrap();
            async move {
                wait.acquire().await.unwrap().forget();
                Ok(ContextAddition::new())
            }
        }))
        .build()
        .unwrap();
    let worker = Runtime::builder()
        .store(store.clone())
        .clock(clock.clone())
        .manual_ticks()
        .model_provider(model.clone())
        .agent(agent)
        .build()
        .await
        .unwrap();
    for expected in [TaskStatus::Completed, TaskStatus::Cancelled] {
        let task = start(&worker, &ThreadId::generate()).await;
        let run = runs.recv().await.unwrap();
        if expected == TaskStatus::Cancelled {
            let other = Runtime::builder()
                .store(store.clone())
                .clock(clock.clone())
                .manual_ticks()
                .model_provider(model.clone())
                .agent(support::scripted_agent("lead", vec![]))
                .build()
                .await
                .unwrap();
            other.run_handle(&run).cancel().await.unwrap();
            other.shutdown().await;
        } else {
            clock.advance(Duration::from_secs(61));
        }
        resume.add_permits(1);
        support::wait_until("worker recovery", || async {
            worker.test_control().tick_sweep().await;
            task.snapshot().await.unwrap().status.is_terminal()
        })
        .await;
        let done = task.snapshot().await.unwrap();
        assert_eq!(done.status, expected, "{done:?}");
    }
    worker.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    stalled_task_resumes_or_stops,
    late_control_preserves_expiry,
    late_team_commands_preserve_expiry,
    ordinary_conversation_can_launch_and_steer,
    conversation_and_retirement,
    progress_and_targeted_steering,
    intermediate_report_before_completion,
    cancellation_is_scoped_to_the_tree,
    work_has_one_owner,
    peer_messages_stay_in_their_team,
    followup_reuses_only_the_child_instance,
    wait_timeout_and_targeted_interrupt,
    cancel_from_a_runtime_without_a_team_lead,
    model_step_budget_covers_workers_and_continuations,
    message_budget_rejects_extra_mail_and_steering,
    any_collects_each_child_once_on_either_side_of_the_wait,
    worker_cannot_prompt_a_human,
);

#[tokio::test]
async fn recover_on_another_worker() {
    let clock = ClockOffset::new();
    let store = Arc::new(MemoryStore::with_clock(clock.clone()));
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(recover_tree(store.clone(), store, clock)),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn recover_on_another_mysql_pool() {
    let clock = ClockOffset::new();
    let Some(db) = TestDatabase::create_with_clock("st_teams", clock.clone()).await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(recover_tree(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            clock,
        )),
    )
    .await
    .unwrap();
}

#[path = "teams/retention.rs"]
mod retention;

#[path = "teams/conversation.rs"]
mod conversation;

#[path = "teams/attachments.rs"]
mod attachments;

#[path = "teams/leads.rs"]
mod leads;

#[path = "teams/inputs.rs"]
mod inputs;
#[path = "teams/lookup.rs"]
mod lookup;
#[path = "teams/subtree_limits.rs"]
mod subtree_limits;

#[path = "teams/background.rs"]
mod background;

#[path = "teams/instances.rs"]
mod instances;
