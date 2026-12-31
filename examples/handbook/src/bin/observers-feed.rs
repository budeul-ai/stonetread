use std::collections::HashMap;
use std::sync::Arc;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::testing::observers_delivered;
use stonetread::{FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct Feed(Arc<Mutex<HashMap<RunRef, String>>>);

impl RunObserver for Feed {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if matches!(run.outcome, Outcome::Succeeded) {
                let key = RunRef::new(&run.scope, &run.run_id);
                self.0.lock().await.entry(key).or_insert_with(|| run.text());
            }
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let feed = Feed::default();
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new()
        .then_text("예산 확정")
        .then_text("일정 확정");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(writer)
        .observer("meeting-feed", feed.clone())
        .build()
        .await?;
    for thread in ["meeting-41", "meeting-42"] {
        let request = RunRequest::new(thread, "writer")
            .run_id("minutes-1")
            .message(Message::user("결정 사항은?"));
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    observers_delivered(&runtime).await?;
    {
        let entries = feed.0.lock().await;
        assert_eq!(entries.len(), 2);
        for (thread, expected) in [("meeting-41", "예산 확정"), ("meeting-42", "일정 확정")]
        {
            let entry = &entries[&RunRef::new(thread, "minutes-1")];
            assert_eq!(entry, expected);
            println!("{thread}/minutes-1 → {entry}");
        }
    }
    runtime.shutdown().await;
    Ok(())
}
