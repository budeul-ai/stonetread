//! Compiled in a fresh Cargo project that renames the packaged SDK to `st`.
use serde_json::json;
use st::agui;
use st::prelude::*;
use st::testing::{ScriptedProvider, tool_context};
use st::{GrantQuery, Outcome, Remember, TaskStatus};
use std::sync::atomic::{AtomicUsize, Ordering};

static WRITES: AtomicUsize = AtomicUsize::new(0);

/// Save a note.
#[tool(approval(remember = "note:{team}", upto = "thread"))]
async fn save(team: String) -> ToolResult<String> {
    WRITES.fetch_add(1, Ordering::SeqCst);
    Ok(team)
}

struct Notes;

#[toolset(name = "notes", description = "Notes", stateless, approval(remember))]
impl Notes {
    /// Delete a note.
    #[tool]
    async fn delete(&self, id: u32) -> ToolResult<String> {
        Ok(id.to_string())
    }
}

#[tokio::main]
async fn main() -> st::Result<()> {
    let tools = Notes.into_tools();
    let cx = tool_context("writer").build();
    let PermissionDecision::Approval(ask) = tools[0].check(&json!({"id": 7}), &cx) else {
        panic!("expected group approval");
    };
    assert_eq!(ask.offer().unwrap().key, "notes__delete");

    let input = json!({"team": "spring"});
    let model = ScriptedProvider::new()
        .then_call("save", input.clone())
        .then_text("saved")
        .then_call("save", input.clone())
        .then_text("reused")
        .then_call("save", input)
        .then_text("declined")
        .then_call("save", json!({"team": "summer"}))
        .then_text("saved by task");
    let agent = Agent::builder("writer")
        .model("scripted")
        .collaboration(Collaboration::new())
        .tool(save)
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .require_declared_permissions()
        .delegated_approvals(true)
        .build()
        .await?;
    let who = Author::user("reader");
    let thread = ThreadId::from("room");
    let request = || RunRequest::new("room", "writer").requested_by(&who);
    let run = runtime.run(request()).await?;
    let Outcome::Interrupted(questions) = run.wait().await?.outcome else {
        panic!("expected approval");
    };
    assert_eq!(WRITES.load(Ordering::SeqCst), 0);
    let answer = Answer::approve(&questions[0].id).remember(Remember::Thread);
    let resumed = run.answer([answer], &who).await?;
    assert_eq!(resumed.wait().await?.text(), "saved");
    // Reattach to the approved run through the installed transport module.
    let mut events =
        agui::subscribe_run_text(&runtime, &thread, &resumed.run_id, &who, None).await?;
    let mut text = String::new();
    while let Some(event) = events.next().await {
        if let agui::RunTextEvent::Delta { delta, .. } = event? {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "saved");
    assert_eq!(WRITES.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.run(request()).await?.wait().await?.text(), "reused");
    let grants = runtime.grants(GrantQuery::new()).await?;
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].key, "note:spring");
    runtime.revoke_grant(grants[0].id, &who).await?;
    let run = runtime.run(request()).await?;
    let Outcome::Interrupted(questions) = run.wait().await?.outcome else {
        panic!("revocation must require a new approval");
    };
    let answer = Answer::reject(&questions[0].id);
    let declined = run.answer([answer], &who).await?;
    assert_eq!(declined.wait().await?.text(), "declined");
    assert_eq!(WRITES.load(Ordering::SeqCst), 2);
    // Exercise the public task API from the actual archives and the registry.
    let task = runtime
        .start_task(TaskRequest::new(
            &thread,
            "writer",
            &who,
            "audit",
            "Save a note",
        ))
        .await?;
    let questions = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        task.wait_for_questions(&who),
    )
    .await
    .expect("approval deadline")?
    .expect("expected a task question");
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].origin.task.as_deref(), Some(task.id()));
    runtime
        .answer(&thread, [Answer::approve(&questions[0].id)], &who)
        .await?;
    let done = tokio::time::timeout(std::time::Duration::from_secs(30), task.wait())
        .await
        .expect("task deadline")?;
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(
        task.tool_outcomes(&who).await?[0].status,
        st::ToolCallStatus::Succeeded
    );
    assert_eq!(WRITES.load(Ordering::SeqCst), 3);
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
