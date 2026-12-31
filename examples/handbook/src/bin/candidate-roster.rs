//! A trail information desk reads the approved roster with one parent lookup.
use anyhow::{Result, ensure};
use serde_json::json;
use std::sync::{Arc, Mutex};
use stonetread::{
    RunStart, TaskStatus,
    definition::{
        AgentRead, AgentSource, CandidateRef, RunDefinition, RunDefinitionRead, StoredAgent,
    },
};
use stonetread::{
    prelude::*,
    testing::{Reply, ScriptedProvider},
};

#[derive(Default)]
struct Roster(Mutex<Vec<AgentKey>>);

impl AgentSource for Roster {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        Box::pin(async move {
            self.0.lock().expect("visits").push(key.clone());
            let children = match key.as_str() {
                "desk" => json!([{"key":"tides"},{"key":"shuttle"}]),
                "tides" | "shuttle" => json!([]),
                _ => return Ok(None),
            };
            let spec = AgentSpec::from_value(json!({
                "key":key,"instructions":"Plan a coastal walk.",
                "model":{"provider":"scripted","name":key}, "subagents":children
            }))?;
            Ok(Some(StoredAgent {
                spec,
                revision: "summer".into(),
            }))
        })
    }

    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            let Some(agent) = self.get(start.agent()).await? else {
                return Ok(None);
            };
            // The desk's roster contains descriptions, not the other agents' prompts.
            let candidates = (start.agent() == "desk").then(|| {
                [
                    ("shuttle", "Bus timetable"),
                    ("tides", "Tidal crossing times"),
                ]
                .map(|(name, text)| CandidateRef {
                    key: name.into(),
                    revision: "summer".into(),
                    description: Some(text.into()),
                })
                .to_vec()
            });
            Ok(Some(RunDefinition { agent, candidates }))
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let roster = Arc::new(Roster::default());
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"tides","task":"Check the crossing."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":30000}),
                ),
                Reply::text("The trail opens at noon."),
            ],
        )
        .script("tides", [Reply::text("Low tide at noon.")]);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent_source(roster.clone())
        .task_lead("desk", Collaboration::new())
        .model_provider(model.clone())
        .build()
        .await?;
    let root = rt
        .start_task(TaskRequest::new(
            &"cove".into(),
            "desk",
            &Author::user("hiker"),
            "walk",
            "When can I cross?",
        ))
        .await?;
    let answer = root.wait().await?;
    ensure!(answer.status == TaskStatus::Completed);
    let visits = roster.0.lock().expect("visits").clone();
    ensure!(visits.iter().any(|key| key == "tides"));
    ensure!(visits.iter().all(|key| key != "shuttle"));
    model.assert_done();
    rt.shutdown().await;
    println!("{}", answer.result.expect("answer"));
    Ok(())
}
