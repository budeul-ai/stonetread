//! A museum library puts one of two requested folios under conservation.
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use stonetread::ToolEffect;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

#[derive(Default)]
struct Records {
    held: HashSet<String>,
    issued: Vec<String>,
}

#[derive(Clone, Default)]
struct Library {
    records: Arc<Mutex<Records>>,
}

impl Library {
    fn tool(&self) -> Tool {
        let policy = self.clone();
        let desk = self.clone();
        Tool::builder("release")
            .description("Release one folio to the reading room")
            .input_schema(json!({
                "type":"object",
                "properties":{"folio":{"type":"string"}},
                "required":["folio"]
            }))
            .effect(ToolEffect::ExternalChange)
            .function(move |_, args| {
                let desk = desk.clone();
                async move {
                    let folio = args["folio"].as_str().expect("validated folio");
                    let mut records = desk.records.lock().expect("library records");
                    // Check live authority in the same transaction as the effect,
                    // even if a person approved before the withdrawal arrived.
                    if records.held.contains(folio) {
                        return Err(ToolError::new("folio under conservation"));
                    }
                    records.issued.push(folio.to_owned());
                    Ok("Issued")
                }
            })
            .gate(move |args, _| {
                let folio = args["folio"].as_str().expect("validated folio");
                if policy
                    .records
                    .lock()
                    .expect("library policy")
                    .held
                    .contains(folio)
                {
                    PermissionDecision::deny("under conservation")
                } else {
                    PermissionDecision::approval("Allow this folio to leave storage?")
                }
            })
    }
}

async fn open(
    store: MemoryStore,
    library: &Library,
    model: &ScriptedProvider,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(
            Agent::builder("library")
                .model("scripted")
                .tool(library.tool())
                .build()?,
        )
        .build()
        .await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> stonetread::Result<()> {
    let librarian = Author::user("librarian");
    let library = Library::default();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("release", json!({"folio":"A"})).and_call("release", json!({"folio":"B"})),
        )
        .then_text("Only folio B was issued.");
    let store = MemoryStore::new();
    let thread = ThreadId::generate();
    let first = open(store.clone(), &library, &model).await?;
    let batch = first
        .run(
            RunRequest::new(&thread, "library")
                .requested_by(librarian.clone())
                .message(Message::user("Issue A and B").author(librarian.clone())),
        )
        .await?;
    let questions = batch.wait().await?.pending_questions;
    assert_eq!(questions.len(), 2);
    let held = questions
        .iter()
        .find(|q| {
            q.arguments
                .as_deref()
                .and_then(|args| serde_json::from_str::<serde_json::Value>(args).ok())
                .is_some_and(|args| args["folio"] == "A")
        })
        .expect("the original approval for A");
    library
        .records
        .lock()
        .expect("new restriction")
        .held
        .insert("A".into());
    assert!(batch.withdraw_approval(held).await?);
    let original = batch.run_ref();
    drop(batch);
    first.shutdown().await;

    // Replaying the same policy update after a restart is harmless.
    let next = open(store, &library, &model).await?;
    let batch = next.run_handle(&original).await?;
    assert!(batch.withdraw_approval(held).await?);
    let remaining = next.questions_for(&thread, &librarian).await?;
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0].id, held.id);
    let done = batch
        .answer([Answer::approve(&remaining[0].id)], &librarian)
        .await?
        .wait()
        .await?;
    assert_eq!(library.records.lock().expect("issued items").issued, ["B"]);
    println!("{}", done.text());
    next.shutdown().await;
    model.assert_done();
    Ok(())
}
