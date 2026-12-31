//! 두 조사 담당자가 같은 역할을 갖는다. 별도 업무에 연결할 수 있는
//! 조사 기록은 요청자의 권한과 담당자, 조사 지역을 모두 확인해 고른다.
use stonetread::{
    ContextAddition, callbacks::context_source_fn, prelude::*, testing::ScriptedProvider,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("moss")
        .then_text("pine")
        .then_text("moss");
    let ranger = Agent::builder("ranger")
        .model("scripted:test")
        .collaboration(Collaboration::new())
        .context_source(context_source_fn(|start: &RunStart| {
            let assigned = start.agent_instance().map(AgentInstanceId::as_str);
            let permitted = start.requested_by() == Some(&Author::user("park"))
                && start.team().is_some_and(|team| team.thread == "north");
            let note = match (permitted, assigned) {
                (true, Some("01")) => Ok("inspect moss"),
                (true, Some("02")) => Ok("inspect pine"),
                _ => Err(stonetread::ContextError::new("no assignment")),
            };
            async move { Ok(ContextAddition::new().messages([Message::developer(note?)])) }
        }))
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(ranger)
        .build()
        .await?;
    let user = Author::user("park");
    let mut roots = Vec::new();
    for (request, assignee) in [("a", "01"), ("b", "02"), ("c", "01")] {
        let task = TaskRequest::new("north", "ranger", &user, request, "What should I check?")
            .agent_instance(assignee);
        let result = rt.start_task(task).await?.wait().await?;
        assert_eq!(result.agent_instance, Some(assignee.into()));
        assert!(!roots.contains(&result.id));
        roots.push(result.id);
        println!("{assignee} {}", result.result.unwrap_or_default());
    }
    for (i, request) in model.requests().iter().enumerate() {
        let messages = format!("{:?}", request.messages());
        assert_eq!(messages.contains("inspect moss"), i != 1);
        assert_eq!(messages.contains("inspect pine"), i == 1);
    }
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
