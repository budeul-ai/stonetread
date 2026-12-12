//! Local fixtures shared by both adapters.
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

pub fn script() -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"researcher","task":"Check the total."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":10000}),
                ),
                Reply::text("The report is ready. The total is 42."),
            ],
        )
        .script("researcher", [Reply::text("Verified a total of 42.")])
}

pub async fn runtime(model: ScriptedProvider) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(
            Agent::builder("team_lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("researcher").description("Check a fact."))
                .build()?,
        )
        .agent(
            Agent::builder("researcher")
                .model("scripted:researcher")
                .build()?,
        )
        .build()
        .await
}
