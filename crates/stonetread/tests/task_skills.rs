//! App-selected skills on an independently scheduled task. All tools are local fixtures.
use serde_json::json;
use std::sync::Arc;
use stonetread::Store;
use stonetread::definition::AgentStore;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{TaskStatus, definition::MemoryAgents};
use stonetread_store::testing::TestDatabase;

fn guide(name: &str, text: &str) -> Skill {
    Skill::builder(name).description(name).body(text).build()
}

#[tokio::test]
async fn task_picks_are_ordered_deduplicated_and_scoped_to_the_root() -> anyhow::Result<()> {
    let lead = Agent::builder("lead")
        .model("scripted:lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("reader").description("Checks the notes"))
        .skills([guide("first", "ONE"), guide("second", "TWO")])
        .build()?;
    let child = Agent::builder("reader")
        .model("scripted:reader")
        .skill(guide("first", "CHILD BODY"))
        .build()?;
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("spawn_agent", json!({"agent":"reader", "task":"Inspect"})),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":20000}),
                ),
                Reply::text("done"),
                Reply::text("plain"),
            ],
        )
        .script("reader", [Reply::text("verified")]);
    let by = Author::user("sam");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(lead)
        .agent(child)
        .model_provider(model.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let start = |o| {
        rt.start_task(stonetread::TaskRequest::new(&thread, "lead", &by, "one", "Check").options(o))
    };
    let selected = TaskOptions::new()
        .skill("second")
        .skills(["first", "second"]);
    let (task, replay) = tokio::try_join!(
        start(selected),
        start(TaskOptions::new().skills(["second", "first"]))
    )?;
    assert_eq!(task.id(), replay.id());
    assert!(
        start(TaskOptions::new().skills(["first", "second"]))
            .await
            .is_err()
    );
    assert!(start(TaskOptions::new()).await.is_err());
    assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    let child = model.requests_for("reader");
    assert_eq!(child.len(), 1);
    assert!(!child[0].instructions().contains("CHILD BODY"));
    for r in model.requests_for("lead") {
        let text = r.instructions();
        assert_eq!(text.matches("ONE").count(), 1);
        assert_eq!(text.matches("TWO").count(), 1);
        assert!(text.find("TWO") < text.find("ONE"));
    }
    let plain = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &by, "two", "Brief",
        ))
        .await?;
    assert_eq!(plain.wait().await?.result.as_deref(), Some("plain"));
    let requests = model.requests_for("lead");
    let plain = requests.last().expect("plain input").instructions();
    assert!(!plain.contains("ONE") && !plain.contains("TWO"));
    let absent = rt
        .start_task(
            stonetread::TaskRequest::new(&thread, "lead", &by, "missing", "Read")
                .options(TaskOptions::new().skill("unknown")),
        )
        .await?;
    assert_eq!(absent.wait().await?.status, TaskStatus::Failed);
    assert_eq!(model.requests_for("lead").len(), requests.len());
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

fn reservation_runtime(
    db: Arc<dyn Store>,
    source: ScriptedToolset,
    body: &str,
    model: &ScriptedProvider,
    roles: &MemoryAgents,
) -> stonetread::RuntimeBuilder {
    let definitions = AgentCatalog::builder()
        .model("local", "scripted", "desk")
        .skill(
            Skill::builder("booking")
                .description("Book")
                .body(body)
                .tool_refs(["calendar__reserve"])
                .build(),
        )
        .toolset_provider("calendar", move |_| {
            let selected = source.clone();
            async move { Ok(Some(selected)) }
        })
        .build()
        .expect("valid catalog");
    Runtime::builder()
        .model_provider(model.clone())
        .store(db)
        .delegated_approvals(true)
        .agent_source(roles.clone())
        .catalog(definitions)
        .task_lead("desk", Collaboration::new())
}

async fn submission(
    store: Arc<dyn Store>,
    peer: Arc<dyn Store>,
    change: &str,
) -> anyhow::Result<()> {
    let model = ScriptedProvider::new().then_call("calendar__reserve", json!({}));
    let model = if change == "none" {
        model.then_text("reserved")
    } else {
        model
    };
    let roles = MemoryAgents::new();
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let question = Message::user("Book").id("stable-request");
    let agent =
        AgentSpec::from_yaml("key: desk\nmodel: local\ninstructions: reserve\nskills: [booking]")?;
    let service = ScriptedToolset::new("calendar")
        .account("calendar-A")
        .account_owner(owner.clone())
        .tool("reserve", "Reserve a slot")
        .tool("delete", "Cancel a slot");
    let rt = reservation_runtime(store, service.clone(), "RESERVE A ROOM", &model, &roles)
        .build()
        .await?;
    roles.create(rt.check_agent(agent).await?, &owner).await?;
    let selected = || TaskOptions::new().skill("booking");
    let task = rt
        .start_task(
            stonetread::TaskRequest::for_message(&thread, "desk", &owner, question.clone())
                .options(selected()),
        )
        .await?;
    let pending = task
        .wait_for_questions(&owner)
        .await?
        .expect("booking requires approval");
    assert_eq!(pending.len(), 1);
    assert_eq!(service.calls().len(), 0);
    let initial = model.requests();
    assert_eq!(initial.len(), 1);
    assert!(initial[0].instructions().contains("RESERVE A ROOM"));
    assert!(initial[0].tool_names().contains(&"calendar__reserve"));
    assert!(!initial[0].tool_names().contains(&"calendar__delete"));
    assert!(
        rt.start_task(
            stonetread::TaskRequest::for_message(&thread, "desk", &owner, question.clone())
                .options(TaskOptions::new())
        )
        .await
        .is_err()
    );
    rt.shutdown().await;

    let now = if change == "account" {
        service.clone().account("calendar-B")
    } else {
        service.clone()
    };
    let body = if change == "body" {
        "NEW INSTRUCTIONS"
    } else {
        "RESERVE A ROOM"
    };
    let rt = reservation_runtime(peer, now, body, &model, &roles)
        .build()
        .await?;
    let resumed = rt
        .start_task(
            stonetread::TaskRequest::for_message(&thread, "desk", &owner, question)
                .options(selected()),
        )
        .await?;
    assert_eq!(task.id(), resumed.id());
    let restored = resumed.wait_for_questions(&owner).await?.expect("restored");
    assert_eq!(pending[0].id, restored[0].id);
    rt.answer(&thread, [Answer::approve(&restored[0].id)], &owner)
        .await?;
    let result = resumed.wait().await?;
    if change == "none" {
        assert_eq!(result.result.as_deref(), Some("reserved"));
        assert_eq!(service.calls().len(), 1);
        assert!(
            model.requests()[1]
                .instructions()
                .contains("RESERVE A ROOM")
        );
    } else {
        assert_eq!(result.status, TaskStatus::Failed);
        assert_eq!(service.calls().len(), 0);
        assert_eq!(model.requests().len(), 1);
    }
    assert_eq!(rt.stored_messages(&thread).await?.len(), 1);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_message_keeps_the_same_skill_through_approval() -> anyhow::Result<()> {
    for change in ["none", "body", "account"] {
        let store: Arc<dyn Store> = Arc::new(MemoryStore::new());
        Box::pin(submission(store.clone(), store, change)).await?;
    }
    Ok(())
}
#[tokio::test]
async fn a_message_keeps_the_same_skill_across_mysql_workers() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("skillpick").await else {
        return Ok(());
    };
    for change in ["none", "body", "account"] {
        Box::pin(submission(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            change,
        ))
        .await?;
    }
    Ok(())
}
