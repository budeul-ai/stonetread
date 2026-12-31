use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{AgentResolver, ErrorCode, Outcome, ResolveError, RunStart, callbacks::BoxFuture};

struct Writers;

impl AgentResolver for Writers {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(async move {
            if start.agent().as_str() != "writer" {
                return Err(ResolveError::not_found(start.agent()));
            }
            Ok(Agent::builder(start.agent().clone())
                .model("scripted")
                .instructions("결정 사항마다 담당자를 함께 적는다.")
                .build()?)
        })
    }
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new().then_text("배포 담당자는 지영입니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(Writers)
        .build()
        .await?;
    let request =
        RunRequest::new("meeting-42", "writer").message(Message::user("배포 담당자는 지영이야."));
    let result = runtime.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(
        model.requests()[0]
            .instructions()
            .contains("결정 사항마다 담당자를 함께 적는다.")
    );
    println!("{}", result.text());

    let unknown = RunRequest::new("meeting-42", "unknown").message(Message::user("누구지?"));
    let result = runtime.run(unknown).await?.wait().await?;
    assert!(
        matches!(result.outcome, Outcome::Failed(ref e) if e.code() == ErrorCode::AgentNotFound)
    );
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
