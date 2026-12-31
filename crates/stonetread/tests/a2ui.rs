#![cfg(feature = "a2ui")]
use serde_json::{Value, json};
use stonetread::agui;
use stonetread::definition::AgentStore;
use stonetread::{ContextPolicy, agui::Subscribe};
use stonetread::{
    a2ui::{self, A2uiVersion, UiCatalog},
    agui::Event,
    prelude::*,
    testing::{Reply, ScriptedProvider},
};

fn args(value: u32) -> Value {
    json!({"surfaceId":"cart","components":[{"id":"root","component":"Text","text":"Cart"}],"data":{"total":value}})
}
fn ui() -> stonetread::Result<Tool> {
    a2ui::render_tool(UiCatalog::basic(A2uiVersion::V1_0)?.keeping(["Text"]))
}
async fn total(rt: &Runtime, thread: &ThreadId) -> anyhow::Result<u64> {
    let mut stream = agui::subscribe(rt, thread, Subscribe::join().until_idle()).await?;
    while let Some(frame) = stream.next().await {
        if let Some(Event::MessagesSnapshot(m)) = frame?.event()? {
            let history = a2ui::surfaces_in(&m.messages)?;
            let cart = history.get("cart").expect("cart");
            return Ok(cart.data_model.to_json()?["total"].as_u64().expect("total"));
        }
    }
    anyhow::bail!("missing join")
}

#[tokio::test]
async fn retry_two_renders_then_update_and_join() -> anyhow::Result<()> {
    let mut bad = args(0);
    bad["components"][0]["component"] = json!("Absent");
    let model = ScriptedProvider::new()
        .then_call("render_a2ui", bad)
        .then(Reply::call("render_a2ui", args(1)).and_call("render_a2ui", args(2)))
        .then_text("painted")
        .then_call("render_a2ui", args(3))
        .then_text("updated");
    let store = MemoryStore::new();
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .require_declared_permissions()
        .catalog(AgentCatalog::builder().tool(ui()?).build()?)
        .agent_source(store.agents())
        .build()
        .await?;
    let s = AgentSpec::from_yaml(
        "key: shop\nmodel: {provider: scripted, name: local}\ninstructions: paint\ntools: [render_a2ui]",
    )?;
    store
        .agents()
        .create(rt.validator()?.check(s).await?, &Author::user("me"))
        .await?;
    let t = ThreadId::from("cart");
    let mut last_position = 0;
    for (answer, expected) in [("painted", 2), ("updated", 3)] {
        let r = rt
            .run(RunRequest::new(&t, "shop").message(Message::user("render")))
            .await?
            .wait()
            .await?;
        assert_eq!(r.text(), answer, "{r:?}");
        assert_eq!(total(&rt, &t).await?, expected);
        let history = agui::snapshot(&rt, &t).await?.messages;
        let positions = a2ui::surface_positions(&history);
        let expected_seq = history
            .iter()
            .rfind(|m| m.tool_call_id.is_some())
            .expect("result")
            .seq;
        assert_eq!(positions["cart"], expected_seq);
        assert!(expected_seq > last_position);
        last_position = expected_seq;
    }
    assert_eq!(
        agui::snapshot(&rt, &t)
            .await?
            .messages
            .iter()
            .filter(|m| m.message.activity.is_some())
            .count(),
        3
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn oversized_results_do_not_publish_a_partial_surface() -> anyhow::Result<()> {
    let mut large = args(1);
    large["data"]["blob"] = json!("x".repeat(2000));
    let model = ScriptedProvider::new()
        .then_call("render_a2ui", large)
        .then_text("rejected");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(
            Agent::builder("a")
                .model("scripted")
                .tool(ui()?)
                .context_policy(ContextPolicy::new().tool_result_limit(1024))
                .build()?,
        )
        .build()
        .await?;
    let t = ThreadId::from("limit");
    rt.run(RunRequest::new(&t, "a").message(Message::user("draw")))
        .await?
        .wait()
        .await?;
    let view = agui::snapshot(&rt, &t).await?;
    assert!(!view.messages.iter().any(|m| m.message.activity.is_some()));
    assert!(
        view.messages
            .iter()
            .any(|m| m.message.content.contains("exceeds the configured limits"))
    );
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn takeover_replays_committed_activity_before_updating() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{ClockOffset, testing::Pause};
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .then_call("render_a2ui", args(1))
        .then(Reply::text("partial").pause_after(1, paused.clone()))
        .then_call("render_a2ui", args(2))
        .then_text("updated");
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let agent = Agent::builder("shop")
        .model("scripted")
        .tool(ui()?)
        .build()?;
    let builder = || {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .clock(clock.clone())
            .manual_ticks()
            .agent(agent.clone())
    };
    let a = builder().build().await?;
    let b = builder().build().await?;
    let t = ThreadId::from("takeover");
    let run = a
        .run(RunRequest::new(&t, "shop").message(Message::user("draw")))
        .await?;
    tokio::time::timeout(Duration::from_secs(8), paused.entered()).await?;
    a.test_control().tick_flush().await;
    a.test_control().kill().await;
    paused.release();
    clock.advance(Duration::from_secs(17));
    b.test_control().tick_sweep().await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), run.wait())
            .await??
            .text(),
        "updated"
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(8), total(&b, &t)).await??,
        2
    );
    model.assert_done();
    b.shutdown().await;
    Ok(())
}
