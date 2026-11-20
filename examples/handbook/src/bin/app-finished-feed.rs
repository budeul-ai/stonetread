use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered};

#[derive(Clone, Default)]
struct Feed {
    entries: Arc<Mutex<HashMap<RunRef, (Author, String)>>>,
    delivered: Arc<Mutex<Option<FinishedRun>>>,
}

impl RunObserver for Feed {
    fn run_finished<'a>(
        &'a self,
        _rt: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if run.outcome == Outcome::Succeeded
                && run.scope.conversation_id().is_some()
                && let (Some(user), Some(summary)) = (&run.requested_by, &run.run_summary)
            {
                let key = RunRef::new(&run.scope, &run.run_id);
                self.entries
                    .lock()
                    .unwrap()
                    .entry(key)
                    .or_insert_with(|| (user.clone(), summary.response.clone()));
                *self.delivered.lock().unwrap() = Some(run.clone());
            }
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let feed = Feed::default();
    let provider = ScriptedProvider::new().then_text("예산표를 기록했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(Agent::builder("aa").model("scripted").build()?)
        .observer("feed", feed.clone())
        .build()
        .await?;
    let run = runtime
        .run(RunRequest::new("t-a", "aa").message(Message::user("예산 정리").author("user:minsu")))
        .await?;
    run.wait().await?;
    observers_delivered(&runtime).await?;
    let finished = feed.delivered.lock().unwrap().clone().unwrap();
    feed.run_finished(&runtime, &finished)
        .await
        .expect("두 번째 전달");
    {
        let entries = feed.entries.lock().unwrap();
        assert_eq!(entries.len(), 1);
        let (to, response) = &entries[&run.run_ref()];
        assert_eq!(to.id(), "user:minsu");
        println!("{}: {response}", to.id());
    }
    provider.assert_done();
    runtime.shutdown().await;
    Ok(())
}
