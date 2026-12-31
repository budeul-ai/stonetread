//! Offline exercise. The CLI argument stands in for an authenticated person's answer.
use std::sync::{Arc, Mutex};

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{GrantQuery, Outcome, Remember};

type Notes = Arc<Mutex<Vec<(String, String)>>>;

/// Append a note to a notebook.
#[tool(approval(remember = "note.append.v1:{notebook}", upto = "thread"))]
async fn append_note(
    saved_notes: Data<Notes>,
    notebook: String,
    text: String,
) -> ToolResult<String> {
    saved_notes
        .lock()
        .expect("notes lock")
        .push((notebook, text));
    Ok("Saved".into())
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let choice = std::env::args().nth(1);
    let approve = match choice.as_deref() {
        Some("approve") => true,
        Some("reject") => false,
        _ => panic!("Pass approve or reject"),
    };
    let model = ScriptedProvider::new()
        .then_call(
            "append_note",
            json!({"notebook": "garden", "text": "Water basil"}),
        )
        .then_text("Done");
    let agent = Agent::builder("writer")
        .model("scripted")
        .tool(append_note)
        .build()?;
    let notes = Notes::default();
    let runtime = Runtime::builder()
        .data(notes.clone())
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .require_declared_permissions()
        .build()
        .await?;

    let actor = Author::user("sam");
    let request = RunRequest::new("room", "writer")
        .requested_by(&actor)
        .message(Message::user("Save a reminder").author(&actor));
    let run = runtime.run(request).await?;
    let Outcome::Interrupted(questions) = run.wait().await?.outcome else {
        panic!("Expected an approval");
    };
    let [question] = questions.as_slice() else {
        panic!("Expected one question");
    };
    assert!(notes.lock().expect("notes lock").is_empty());
    let answer = if approve {
        Answer::approve(&question.id).remember(Remember::Thread)
    } else {
        Answer::reject(&question.id)
    };
    let resumed = run.answer([answer], &actor).await?;
    assert!(matches!(resumed.wait().await?.outcome, Outcome::Succeeded));
    let grants = runtime.grants(GrantQuery::new()).await?;
    let saved = notes.lock().expect("notes lock").clone();
    assert_eq!(saved.len(), usize::from(approve));
    assert_eq!(grants.len(), saved.len());
    if approve {
        assert_eq!(saved[0], ("garden".into(), "Water basil".into()));
        assert_eq!(grants[0].key, "note.append.v1:garden");
    }
    println!("writes={} grants={}", saved.len(), grants.len());
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
