use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered};
use stonetread::{
    ContextAddition, ContextError, FinishedRun, Instruction, ObserverError, Outcome, ResolveError,
    RunStart,
    callbacks::{agent_resolver_fn, context_source_fn, run_observer_fn},
};

async fn instructions(start: &RunStart) -> Result<ContextAddition, ContextError> {
    let text = format!("{}의 회의록에 담당자를 명시한다.", start.agent());
    Ok(ContextAddition::new().instructions([Instruction::new("project", text)]))
}

async fn writer(start: &RunStart) -> Result<Agent, ResolveError> {
    if start.agent().as_str() != "writer" {
        return Err(ResolveError::not_found(start.agent()));
    }
    Ok(Agent::builder(start.agent().clone())
        .model("scripted")
        .context_source(context_source_fn(instructions))
        .build()?)
}

async fn show(_rt: &Runtime, run: &FinishedRun) -> Result<(), ObserverError> {
    println!("{} → {}", run.agent, run.text());
    Ok(())
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new().then_text("금요일 배포 담당자는 지영입니다.");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(agent_resolver_fn(writer))
        .observer("minutes", run_observer_fn(show))
        .build()
        .await?;
    let request = RunRequest::new("meeting", "writer")
        .message(Message::user("지영이 금요일 배포를 맡기로 했어."));
    let result = rt.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(
        model.requests()[0]
            .instructions()
            .contains("담당자를 명시한다")
    );
    observers_delivered(&rt).await?;
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
