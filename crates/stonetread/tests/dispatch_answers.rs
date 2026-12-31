//! A non-blocking reply and an approval belong to a single dispatch carrier.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stonetread::agui;
use stonetread::dispatch::{DispatchPlan, DispatchStatus, StepStatus};
use stonetread::{
    Store,
    model::ModelError,
    prelude::*,
    store::RunQuery,
    testing::{Pause, Reply, ScriptedProvider},
};
use stonetread_store::testing::TestDatabase;

#[tokio::test]
async fn dispatch_answers_keep_the_approved_call_and_its_failure_together() -> stonetread::Result<()>
{
    tokio::time::timeout(Duration::from_secs(30), async {
        Box::pin(check(Arc::new(MemoryStore::new()))).await?;
        if let Some(db) = TestDatabase::create("st_dispatch_answers").await {
            Box::pin(check(Arc::new(db.store()))).await?;
        }
        Ok(())
    })
    .await
    .unwrap()
}

async fn check(store: Arc<dyn Store>) -> stonetread::Result<()> {
    let held = Pause::new();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let executions = observed.clone();
    let send = Tool::builder("send")
        .description("send")
        .input_schema(json!({"type":"object"}))
        .function(move |cx, _| {
            let executions = executions.clone();
            async move {
                executions.lock().unwrap().push(cx.run_id().clone());
                Ok::<_, ToolError>("sent")
            }
        })
        .approval();
    let model = ScriptedProvider::new()
        .script(
            "a",
            [
                Reply::call("ask_user", json!({"question":"subject?", "wait":false}))
                    .and_call("send", json!({})),
                Reply::fails(ModelError::Other("failed after sending".into())),
            ],
        )
        .script("o", [Reply::text("busy").pause_after(0, held.clone())]);
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(2),
            ..stonetread::WorkerSettings::default()
        })
        .agent(
            Agent::builder("assistant")
                .model("scripted:a")
                .tool(send)
                .tool(stonetread::tools::ask_user())
                .build()?,
        )
        .agent(Agent::builder("other").model("scripted:o").build()?)
        .agent(Agent::builder("summary").model("scripted:s").build()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");
    let job = rt
        .dispatch(
            &thread,
            Message::user("start").id("m").author(&me),
            DispatchPlan::start("assistant").then_on_success("summary"),
        )
        .await?;
    let paused = job.wait().await?;
    assert_eq!(paused.status, DispatchStatus::WaitingInput);
    let pending = agui::snapshot(&rt, &thread).await?.pending_questions;
    let ask = pending.iter().find(|q| !q.blocking).unwrap();
    let approval = pending.iter().find(|q| q.blocking).unwrap();
    // Keep both answers queued until the other agent releases the thread.
    let busy = rt
        .run(RunRequest::new(&thread, "other").message(Message::user("other").author(&me)))
        .await?;
    held.entered().await;
    let mut msg = Message::user("yes").author(&me);
    msg.question_id = Some(ask.id.clone());
    rt.append(&thread, [msg]).await?;
    let carrier = rt
        .answer(&thread, [Answer::approve(&approval.id)], &me)
        .await?;
    held.release();
    busy.wait().await?;
    let done = job.wait().await?;
    let runs = store.runs(&RunQuery::new(&thread)).await?;
    assert_eq!(observed.lock().unwrap().as_slice(), &[carrier.run_id]);
    assert_eq!(done.status, DispatchStatus::Failed);
    assert_eq!(done.steps[1].status, StepStatus::Skipped);
    assert_eq!(runs.iter().filter(|run| run.continues.is_some()).count(), 1);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
