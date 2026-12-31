use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use stonetread::Store;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered};
use stonetread::{FinishedRun, ObserverError, Outcome, RunObserver, callbacks::BoxFuture};

#[derive(Clone, Default)]
struct Feed {
    cancelled: Arc<Mutex<Option<RunRef>>>,
    entries: Arc<Mutex<HashMap<RunRef, (Author, String)>>>,
    delivered: Arc<Mutex<Option<FinishedRun>>>,
}

impl RunObserver for Feed {
    fn observe_stops(&self) -> bool {
        true
    }

    fn run_finished<'a>(
        &'a self,
        _rt: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if run.outcome == Outcome::Cancelled {
                *self.cancelled.lock().unwrap() = Some(RunRef::new(&run.scope, &run.run_id));
            }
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
    let store = MemoryStore::new();
    let runtime = Runtime::builder()
        .store(store.clone())
        .manual_ticks()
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
    // A queue producer and the cancelling client share the durable store.
    let queued = RunRef::new("t-b", "queued");
    store
        .request_run(
            stonetread::store::NewRun {
                scope: queued.scope.clone(),
                run_id: queued.run_id.clone(),
                run_id_given: true,
                agent: "aa".into(),
                requested_by: Some(Author::new("user:minsu")),
                messages: vec![],
                request: stonetread::StoredRunRequest::default(),
                starts_after: None,
            },
            &|_| vec![],
        )
        .await?;
    runtime.run_handle(&queued).await?.cancel().await?;
    runtime.test_control().tick_sweep().await;
    assert_eq!(feed.cancelled.lock().unwrap().as_ref(), Some(&queued));
    provider.assert_done();
    runtime.shutdown().await;
    Ok(())
}
